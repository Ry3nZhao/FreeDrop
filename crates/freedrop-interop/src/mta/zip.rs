//! The ZIP stream MTA moves files in, read and written as it goes.
//!
//! Senders write one entry per file, named `<index>/<file name>`, the way
//! `java.util.zip.ZipOutputStream` does it: deflated, with the CRC and the
//! sizes in a data descriptor after the data, and ZIP64 records for large
//! files. A text shared by CatShare is the entry `0/sharedText.txt`.
//!
//! The reader takes stored and deflated entries, with or without data
//! descriptors, checks every CRC and size, and stops at the central
//! directory, which it does not need.

use std::io::Write;

use flate2::write::DeflateEncoder;
use flate2::{Compression, Decompress, FlushDecompress, Status};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{Error, Result};

const LOCAL_HEADER: u32 = 0x0403_4b50;
const DATA_DESCRIPTOR: u32 = 0x0807_4b50;
const CENTRAL_HEADER: u32 = 0x0201_4b50;
const END_OF_CENTRAL: u32 = 0x0605_4b50;
const ZIP64_END: u32 = 0x0606_4b50;
const ZIP64_LOCATOR: u32 = 0x0706_4b50;
const ZIP64_EXTRA: u16 = 0x0001;

const FLAG_DESCRIPTOR: u16 = 1 << 3;
const FLAG_UTF8: u16 = 1 << 11;
const STORED: u16 = 0;
const DEFLATED: u16 = 8;

/// Entries above this size get ZIP64 records (deflate may grow the data a
/// little, so stay clear of the 4 GiB limit).
const ZIP64_FROM: u64 = 0xF000_0000;
const CHUNK: usize = 256 * 1024;
/// Longest entry name accepted.
const MAX_NAME: usize = 4096;

fn bad(what: &str) -> Error {
    Error::Protocol(format!("ZIP stream: {what}"))
}

/// Whether a data descriptor holds 8-byte sizes (Java's rule).
fn needs_zip64(size: u64, compressed: u64) -> bool {
    size >= u64::from(u32::MAX) || compressed >= u64::from(u32::MAX)
}

// ---------------------------------------------------------------- writing

struct Written {
    name: Vec<u8>,
    offset: u64,
    crc: u32,
    compressed: u64,
    size: u64,
    zip64: bool,
}

/// Writes a ZIP to a stream that cannot seek.
pub struct ZipWriter<W> {
    out: W,
    offset: u64,
    entries: Vec<Written>,
}

impl<W: AsyncWrite + Unpin> ZipWriter<W> {
    pub fn new(out: W) -> Self {
        Self {
            out,
            offset: 0,
            entries: Vec::new(),
        }
    }

    async fn put(&mut self, bytes: &[u8]) -> Result<()> {
        self.out.write_all(bytes).await?;
        self.offset += bytes.len() as u64;
        Ok(())
    }

    /// Add an entry of about `size` bytes (decides ZIP64) read from `data`.
    /// `progress` is told the bytes read so far.
    pub async fn entry(
        &mut self,
        name: &str,
        size: u64,
        data: &mut (dyn AsyncRead + Unpin + Send),
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<()> {
        let zip64 = size >= ZIP64_FROM;
        let name = name.as_bytes().to_vec();
        let offset = self.offset;
        let mut header = Vec::with_capacity(30 + name.len() + 20);
        header.extend_from_slice(&LOCAL_HEADER.to_le_bytes());
        header.extend_from_slice(&(if zip64 { 45u16 } else { 20 }).to_le_bytes());
        header.extend_from_slice(&(FLAG_DESCRIPTOR | FLAG_UTF8).to_le_bytes());
        header.extend_from_slice(&DEFLATED.to_le_bytes());
        header.extend_from_slice(&[0, 0, 0x21, 0]); // 1980-01-01 00:00
        header.extend_from_slice(&0u32.to_le_bytes()); // CRC in the descriptor
        let unknown = if zip64 { u32::MAX } else { 0 };
        header.extend_from_slice(&unknown.to_le_bytes());
        header.extend_from_slice(&unknown.to_le_bytes());
        header.extend_from_slice(&(name.len() as u16).to_le_bytes());
        header.extend_from_slice(&(if zip64 { 20u16 } else { 0 }).to_le_bytes());
        header.extend_from_slice(&name);
        if zip64 {
            header.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
            header.extend_from_slice(&16u16.to_le_bytes());
            header.extend_from_slice(&[0; 16]);
        }
        self.put(&header).await?;

        let mut crc = crc32fast::Hasher::new();
        let mut deflate = DeflateEncoder::new(Vec::new(), Compression::fast());
        let mut compressed = 0u64;
        let mut read = 0u64;
        let mut buf = vec![0u8; CHUNK];
        loop {
            let n = data.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            crc.update(&buf[..n]);
            deflate.write_all(&buf[..n])?;
            read += n as u64;
            progress(read);
            let out = std::mem::take(deflate.get_mut());
            compressed += out.len() as u64;
            self.put(&out).await?;
        }
        let out = deflate.finish()?;
        compressed += out.len() as u64;
        self.put(&out).await?;
        let crc = crc.finalize();

        // Java's ZipOutputStream writes 8-byte sizes exactly when one of them
        // reaches 4 GiB, and ZipInputStream expects them under the same rule.
        let large = needs_zip64(read, compressed);
        let mut descriptor = Vec::with_capacity(24);
        descriptor.extend_from_slice(&DATA_DESCRIPTOR.to_le_bytes());
        descriptor.extend_from_slice(&crc.to_le_bytes());
        if large {
            descriptor.extend_from_slice(&compressed.to_le_bytes());
            descriptor.extend_from_slice(&read.to_le_bytes());
        } else {
            descriptor.extend_from_slice(&(compressed as u32).to_le_bytes());
            descriptor.extend_from_slice(&(read as u32).to_le_bytes());
        }
        self.put(&descriptor).await?;
        self.entries.push(Written {
            name,
            offset,
            crc,
            compressed,
            size: read,
            zip64: zip64 || large,
        });
        Ok(())
    }

    /// Write the central directory and flush.
    pub async fn finish(mut self) -> Result<W> {
        let start = self.offset;
        let entries = std::mem::take(&mut self.entries);
        let mut any64 = start >= u32::MAX as u64 || entries.len() >= 0xFFFF;
        for e in &entries {
            let far = e.offset >= u32::MAX as u64;
            let zip64 = e.zip64 || far;
            any64 |= zip64;
            let mut extra = Vec::new();
            if zip64 {
                extra.extend_from_slice(&ZIP64_EXTRA.to_le_bytes());
                extra.extend_from_slice(&24u16.to_le_bytes());
                extra.extend_from_slice(&e.size.to_le_bytes());
                extra.extend_from_slice(&e.compressed.to_le_bytes());
                extra.extend_from_slice(&e.offset.to_le_bytes());
            }
            let small = |v: u64| if zip64 { u32::MAX } else { v as u32 };
            let mut h = Vec::with_capacity(46 + e.name.len() + extra.len());
            h.extend_from_slice(&CENTRAL_HEADER.to_le_bytes());
            h.extend_from_slice(&(if zip64 { 45u16 } else { 20 }).to_le_bytes());
            h.extend_from_slice(&(if zip64 { 45u16 } else { 20 }).to_le_bytes());
            h.extend_from_slice(&(FLAG_DESCRIPTOR | FLAG_UTF8).to_le_bytes());
            h.extend_from_slice(&DEFLATED.to_le_bytes());
            h.extend_from_slice(&[0, 0, 0x21, 0]);
            h.extend_from_slice(&e.crc.to_le_bytes());
            h.extend_from_slice(&small(e.compressed).to_le_bytes());
            h.extend_from_slice(&small(e.size).to_le_bytes());
            h.extend_from_slice(&(e.name.len() as u16).to_le_bytes());
            h.extend_from_slice(&(extra.len() as u16).to_le_bytes());
            h.extend_from_slice(&[0; 6]); // comment length, disk, internal attributes
            h.extend_from_slice(&0u32.to_le_bytes()); // external attributes
            h.extend_from_slice(&small(e.offset).to_le_bytes());
            h.extend_from_slice(&e.name);
            h.extend_from_slice(&extra);
            self.put(&h).await?;
        }
        let size = self.offset - start;
        let count = entries.len() as u64;
        if any64 {
            let end64 = self.offset;
            let mut z = Vec::with_capacity(76);
            z.extend_from_slice(&ZIP64_END.to_le_bytes());
            z.extend_from_slice(&44u64.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&[0; 8]); // disk numbers
            z.extend_from_slice(&count.to_le_bytes());
            z.extend_from_slice(&count.to_le_bytes());
            z.extend_from_slice(&size.to_le_bytes());
            z.extend_from_slice(&start.to_le_bytes());
            z.extend_from_slice(&ZIP64_LOCATOR.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&end64.to_le_bytes());
            z.extend_from_slice(&1u32.to_le_bytes());
            self.put(&z).await?;
        }
        let clamp16 = |v: u64| if any64 { 0xFFFF } else { v as u16 };
        let clamp32 = |v: u64| if any64 { u32::MAX } else { v as u32 };
        let mut end = Vec::with_capacity(22);
        end.extend_from_slice(&END_OF_CENTRAL.to_le_bytes());
        end.extend_from_slice(&[0; 4]);
        end.extend_from_slice(&clamp16(count).to_le_bytes());
        end.extend_from_slice(&clamp16(count).to_le_bytes());
        end.extend_from_slice(&clamp32(size).to_le_bytes());
        end.extend_from_slice(&clamp32(start).to_le_bytes());
        end.extend_from_slice(&0u16.to_le_bytes());
        self.put(&end).await?;
        self.out.flush().await?;
        Ok(self.out)
    }
}

// ---------------------------------------------------------------- reading

/// An entry about to be read.
#[derive(Debug)]
pub struct Entry {
    /// The name as stored, `/`-separated.
    pub name: String,
    pub is_dir: bool,
}

struct Pending {
    method: u16,
    descriptor: bool,
    crc: u32,
    compressed: u64,
    size: u64,
}

/// Reads a ZIP from a stream, entry by entry.
pub struct ZipReader<R> {
    input: R,
    buf: Vec<u8>,
    pos: usize,
    pending: Option<Pending>,
    done: bool,
}

impl<R: AsyncRead + Unpin> ZipReader<R> {
    pub fn new(input: R) -> Self {
        Self {
            input,
            buf: Vec::new(),
            pos: 0,
            pending: None,
            done: false,
        }
    }

    /// Bytes buffered but not used yet.
    fn available(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    /// Read more input; `false` at the end of the stream.
    async fn fill(&mut self) -> Result<bool> {
        if self.pos > 0 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
        let len = self.buf.len();
        self.buf.resize(len + CHUNK, 0);
        let n = self.input.read(&mut self.buf[len..]).await?;
        self.buf.truncate(len + n);
        Ok(n > 0)
    }

    async fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        while self.available().len() < n {
            if !self.fill().await? {
                return Err(bad("ends in the middle of a record"));
            }
        }
        let out = self.available()[..n].to_vec();
        self.pos += n;
        Ok(out)
    }

    async fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4).await?.try_into().unwrap()))
    }

    /// The next entry, or `None` once the central directory starts. The
    /// previous entry's data must have been read with [`Self::read_entry`].
    pub async fn next_entry(&mut self) -> Result<Option<Entry>> {
        if self.done {
            return Ok(None);
        }
        if self.pending.is_some() {
            return Err(bad("entry data was not read"));
        }
        let signature = self.u32().await?;
        if signature == CENTRAL_HEADER || signature == END_OF_CENTRAL || signature == ZIP64_END {
            self.done = true;
            return Ok(None);
        }
        if signature != LOCAL_HEADER {
            return Err(bad("unexpected record"));
        }
        let h = self.take(26).await?;
        let u16_at = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
        let u32_at = |i: usize| u32::from_le_bytes(h[i..i + 4].try_into().unwrap());
        let flags = u16_at(2);
        let method = u16_at(4);
        let mut crc = u32_at(10);
        let mut compressed = u64::from(u32_at(14));
        let mut size = u64::from(u32_at(18));
        let name_len = usize::from(u16_at(22));
        let extra_len = usize::from(u16_at(24));
        if name_len > MAX_NAME {
            return Err(bad("entry name too long"));
        }
        if flags & 1 != 0 {
            return Err(bad("encrypted entries are not supported"));
        }
        if method != STORED && method != DEFLATED {
            return Err(bad("unsupported compression method"));
        }
        let raw_name = self.take(name_len).await?;
        let extra = self.take(extra_len).await?;
        let mut rest = &extra[..];
        while rest.len() >= 4 {
            let tag = u16::from_le_bytes([rest[0], rest[1]]);
            let len = usize::from(u16::from_le_bytes([rest[2], rest[3]]));
            let body = rest.get(4..4 + len).ok_or_else(|| bad("bad extra field"))?;
            if tag == ZIP64_EXTRA {
                let mut fields = body
                    .as_chunks::<8>()
                    .0
                    .iter()
                    .map(|c| u64::from_le_bytes(*c));
                if size == u64::from(u32::MAX) {
                    size = fields.next().unwrap_or(0);
                }
                if compressed == u64::from(u32::MAX) {
                    compressed = fields.next().unwrap_or(0);
                }
            }
            rest = &rest[4 + len..];
        }
        let descriptor = flags & FLAG_DESCRIPTOR != 0;
        if descriptor {
            crc = 0;
            if method == STORED {
                // Java refuses these too: the end of the data cannot be found.
                return Err(bad("stored entry without sizes"));
            }
        }
        let name = if flags & FLAG_UTF8 != 0 {
            String::from_utf8(raw_name).map_err(|_| bad("entry name is not UTF-8"))?
        } else {
            // Without the flag the name is CP437; every phone we know of sets
            // it, so read what is ASCII and replace the rest.
            String::from_utf8_lossy(&raw_name).into_owned()
        };
        self.pending = Some(Pending {
            method,
            descriptor,
            crc,
            compressed,
            size,
        });
        Ok(Some(Entry {
            is_dir: name.ends_with('/'),
            name,
        }))
    }

    /// Stream the current entry's data to `out`, at most `limit` bytes;
    /// returns its size after checking the CRC.
    pub async fn read_entry(
        &mut self,
        out: &mut (dyn AsyncWrite + Unpin + Send),
        limit: u64,
        progress: &mut (dyn FnMut(u64) + Send),
    ) -> Result<u64> {
        let p = self.pending.take().ok_or_else(|| bad("no entry to read"))?;
        let mut crc = crc32fast::Hasher::new();
        let mut written = 0u64;
        let used: u64;
        if p.method == STORED {
            let mut left = p.size;
            while left > 0 {
                if self.available().is_empty() && !self.fill().await? {
                    return Err(bad("ends inside an entry"));
                }
                let n = (self.available().len() as u64).min(left) as usize;
                let chunk = self.available()[..n].to_vec();
                self.pos += n;
                left -= n as u64;
                written += n as u64;
                if written > limit {
                    return Err(bad("more data than announced"));
                }
                crc.update(&chunk);
                out.write_all(&chunk).await?;
                progress(written);
            }
            used = p.size;
        } else {
            let mut inflate = Decompress::new(false);
            let mut chunk = vec![0u8; CHUNK];
            loop {
                if self.available().is_empty() && !self.fill().await? {
                    return Err(bad("ends inside an entry"));
                }
                let before_in = inflate.total_in();
                let before_out = inflate.total_out();
                let status = inflate
                    .decompress(self.available(), &mut chunk, FlushDecompress::None)
                    .map_err(|_| bad("corrupt deflate data"))?;
                let consumed = (inflate.total_in() - before_in) as usize;
                let produced = (inflate.total_out() - before_out) as usize;
                self.pos += consumed;
                if produced > 0 {
                    written += produced as u64;
                    if written > limit {
                        return Err(bad("more data than announced"));
                    }
                    crc.update(&chunk[..produced]);
                    out.write_all(&chunk[..produced]).await?;
                    progress(written);
                }
                if status == Status::StreamEnd {
                    used = inflate.total_in();
                    break;
                }
                if consumed == 0 && produced == 0 && !self.fill().await? {
                    return Err(bad("ends inside an entry"));
                }
            }
        }
        let (want_crc, want_size, want_compressed) = if p.descriptor {
            let mut first = self.u32().await?;
            if first == DATA_DESCRIPTOR {
                first = self.u32().await?;
            }
            let (c, s) = if needs_zip64(written, used) {
                let b = self.take(16).await?;
                (
                    u64::from_le_bytes(b[..8].try_into().unwrap()),
                    u64::from_le_bytes(b[8..].try_into().unwrap()),
                )
            } else {
                (u64::from(self.u32().await?), u64::from(self.u32().await?))
            };
            (first, s, c)
        } else {
            (p.crc, p.size, p.compressed)
        };
        if crc.finalize() != want_crc || written != want_size || used != want_compressed {
            return Err(bad("CRC or size does not match"));
        }
        out.flush().await?;
        Ok(written)
    }

    /// Skip the current entry's data (a folder, or something unwanted).
    pub async fn skip_entry(&mut self) -> Result<()> {
        let mut sink = tokio::io::sink();
        self.read_entry(&mut sink, u64::MAX, &mut |_| {})
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn zip(files: &[(&str, Vec<u8>)]) -> Vec<u8> {
        let mut writer = ZipWriter::new(Vec::new());
        for (name, data) in files {
            let mut src = &data[..];
            writer
                .entry(name, data.len() as u64, &mut src, &mut |_| {})
                .await
                .unwrap();
        }
        writer.finish().await.unwrap()
    }

    async fn unzip(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>> {
        let mut reader = ZipReader::new(bytes);
        let mut out = Vec::new();
        while let Some(entry) = reader.next_entry().await? {
            let mut data = Vec::new();
            reader.read_entry(&mut data, u64::MAX, &mut |_| {}).await?;
            out.push((entry.name, data));
        }
        Ok(out)
    }

    #[tokio::test]
    async fn round_trip() {
        let big: Vec<u8> = (0..700_000u32).map(|i| (i * 7 % 251) as u8).collect();
        let files = vec![
            ("0/a.txt", b"hello".to_vec()),
            ("1/empty", Vec::new()),
            ("2/图片.jpg", big.clone()),
        ];
        let bytes = zip(&files).await;
        let back = unzip(&bytes).await.unwrap();
        assert_eq!(back.len(), 3);
        assert_eq!(back[0], ("0/a.txt".into(), b"hello".to_vec()));
        assert_eq!(back[2].0, "2/图片.jpg");
        assert_eq!(back[2].1, big);
    }

    #[tokio::test]
    async fn corruption_and_limits_are_caught() {
        let bytes = zip(&[("0/a.txt", vec![5u8; 10_000])]).await;
        // Flip a byte in the deflate data: CRC or the stream itself breaks.
        let mut broken = bytes.clone();
        broken[40] ^= 0xff;
        assert!(unzip(&broken).await.is_err());
        // Cut off inside the data.
        assert!(unzip(&bytes[..35]).await.is_err());
        // More than the receiver allows.
        let mut reader = ZipReader::new(&bytes[..]);
        reader.next_entry().await.unwrap().unwrap();
        let mut sink = Vec::new();
        assert!(
            reader
                .read_entry(&mut sink, 100, &mut |_| {})
                .await
                .is_err()
        );
    }

    /// Written by Python's `zipfile` to a pipe (deflated, with data
    /// descriptors, like Java's `ZipOutputStream`) and to a file (sizes in
    /// the headers, one entry stored). Made by a throwaway script; the
    /// expected contents are below.
    #[tokio::test]
    async fn reads_what_other_writers_produce() {
        let back = unzip(include_bytes!("testdata/python-stream.zip"))
            .await
            .unwrap();
        assert_eq!(
            back[0],
            ("0/hello.txt".into(), b"hello from python\n".to_vec())
        );
        assert_eq!(back[1].0, "1/data.bin");
        assert_eq!(back[1].1.len(), 20_000);
        let back = unzip(include_bytes!("testdata/python-file.zip"))
            .await
            .unwrap();
        assert_eq!(back[0], ("0/stored.txt".into(), b"stored".to_vec()));
        assert_eq!(back[1], ("1/deflated.txt".into(), b"deflated ".repeat(50)));
    }
}
