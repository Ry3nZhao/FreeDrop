//! The compiled dictionary: a compact, memory-mapped index from readings (syllable id sequences)
//! to words.
//!
//! Layout (all integers little-endian; see [`LexiconBuilder::build`]):
//!
//! ```text
//! header      64 bytes: magic, counts, section offsets, ln Z
//! syllables   n × (u8 len, bytes), then n × f32 frequency
//! chars       n_chars × u32 code point, sorted; a character's id is its index
//! blocks      n_blocks × (u32 reading offset, u32 entry offset)
//! readings    sorted; per block of BLOCK readings, front coded:
//!               u8 shared prefix length, u8 suffix length, suffix × u16 syllable id, u8 entry count
//! entries     per reading, by weight: u8 char count, count × u16 char id, u8 weight (ln w × 12)
//! predict     u32 n, n × (u32 char id, u32 start, u32 count), then u32 entry offsets
//! ```
//!
//! Readings sort as slices (a prefix before its extensions), so "all readings that start with P"
//! is a contiguous range of reading indices, and so is every narrowing of it by one more syllable.

use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::Path;

use crate::syllables::{SylId, Syllables};

const MAGIC: &[u8; 8] = b"FDLEX\0\0\x01";
const HEADER: usize = 64;
/// Readings per front-coded block.
pub const BLOCK: usize = 16;
/// Weight quantisation: stored byte = round(ln(weight) × Q_SCALE).
pub const Q_SCALE: f32 = 12.0;
/// Most entries kept for one reading.
const MAX_PER_READING: usize = 255;
/// Most continuations kept for one first character (prediction).
const PREDICT_PER_CHAR: usize = 24;

enum Bytes {
    Mapped(memmap2::Mmap),
    Owned(Vec<u8>),
}

impl std::ops::Deref for Bytes {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        match self {
            Bytes::Mapped(m) => m,
            Bytes::Owned(v) => v,
        }
    }
}

/// Where one reading's record and its entries are.
#[derive(Debug, Clone, Copy)]
pub struct ReadingRef {
    pub n_entries: usize,
    entry_off: usize,
}

pub struct Lexicon {
    bytes: Bytes,
    syllables: Syllables,
    n_chars: usize,
    n_readings: usize,
    n_entries: usize,
    n_blocks: usize,
    chars_off: usize,
    blocks_off: usize,
    readings_off: usize,
    entries_off: usize,
    predict_off: usize,
    lnz: f32,
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("dictionary: {msg}"))
}

impl Lexicon {
    /// Maps a compiled dictionary file. The file must not be modified while it is mapped; the
    /// keyboard only ever replaces it by renaming a new file over it.
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        // SAFETY: the mapping is read only and the file is private to the app; it is replaced only
        // by rename, which leaves this mapping's inode intact.
        #[allow(unsafe_code)]
        let map = unsafe { memmap2::Mmap::map(&file)? };
        Self::parse(Bytes::Mapped(map))
    }

    pub fn from_bytes(bytes: Vec<u8>) -> io::Result<Self> {
        Self::parse(Bytes::Owned(bytes))
    }

    fn parse(bytes: Bytes) -> io::Result<Self> {
        if bytes.len() < HEADER || &bytes[..8] != MAGIC {
            return Err(bad("not a FreeDrop dictionary"));
        }
        let u = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let n_syl = u(12);
        let n_chars = u(16);
        let n_readings = u(20);
        let n_entries = u(24);
        let syl_off = u(28);
        let chars_off = u(32);
        let blocks_off = u(36);
        let readings_off = u(40);
        let entries_off = u(44);
        let predict_off = u(48);
        let total = u(52);
        let n_blocks = u(56);
        let lnz = f32::from_bits(u(60) as u32);
        if total != bytes.len() || predict_off > total || n_blocks != n_readings.div_ceil(BLOCK) {
            return Err(bad("truncated or inconsistent"));
        }
        let mut pos = syl_off;
        let mut names = Vec::with_capacity(n_syl);
        for _ in 0..n_syl {
            let len = *bytes.get(pos).ok_or_else(|| bad("syllables"))? as usize;
            let name = bytes
                .get(pos + 1..pos + 1 + len)
                .and_then(|b| std::str::from_utf8(b).ok())
                .ok_or_else(|| bad("syllables"))?;
            names.push(name.to_string());
            pos += 1 + len;
        }
        let mut freq = Vec::with_capacity(n_syl);
        for i in 0..n_syl {
            freq.push(f32::from_bits(u(pos + 4 * i) as u32));
        }
        if names.windows(2).any(|w| w[0] >= w[1]) {
            return Err(bad("syllables not sorted"));
        }
        Ok(Lexicon {
            syllables: Syllables::new(names, freq),
            bytes,
            n_chars,
            n_readings,
            n_entries,
            n_blocks,
            chars_off,
            blocks_off,
            readings_off,
            entries_off,
            predict_off,
            lnz,
        })
    }

    pub fn syllables(&self) -> &Syllables {
        &self.syllables
    }

    pub fn n_readings(&self) -> usize {
        self.n_readings
    }

    pub fn n_entries(&self) -> usize {
        self.n_entries
    }

    pub fn byte_len(&self) -> usize {
        self.bytes.len()
    }

    /// ln of the total weight: a word of weight w costs `lnz - ln w` (its negative log probability).
    pub fn lnz(&self) -> f32 {
        self.lnz
    }

    fn u32_at(&self, at: usize) -> usize {
        u32::from_le_bytes(self.bytes[at..at + 4].try_into().unwrap()) as usize
    }

    fn u16_at(&self, at: usize) -> u16 {
        u16::from_le_bytes(self.bytes[at..at + 2].try_into().unwrap())
    }

    fn char_of(&self, id: u16) -> char {
        char::from_u32(self.u32_at(self.chars_off + 4 * id as usize) as u32).unwrap_or('\u{fffd}')
    }

    fn char_id(&self, c: char) -> Option<u16> {
        let (mut lo, mut hi) = (0usize, self.n_chars);
        let want = c as usize;
        while lo < hi {
            let mid = (lo + hi) / 2;
            let v = self.u32_at(self.chars_off + 4 * mid);
            if v < want {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        (lo < self.n_chars && self.u32_at(self.chars_off + 4 * lo) == want).then_some(lo as u16)
    }

    fn skip_entry(&self, off: usize) -> usize {
        off + 2 + 2 * self.bytes[off] as usize
    }

    /// Decodes reading `i` into `buf`.
    pub fn reading(&self, i: usize, buf: &mut Vec<SylId>) -> ReadingRef {
        let b = i / BLOCK;
        let k = i % BLOCK;
        let mut pos = self.readings_off + self.u32_at(self.blocks_off + 8 * b);
        let mut eoff = self.entries_off + self.u32_at(self.blocks_off + 8 * b + 4);
        buf.clear();
        for j in 0..=k {
            let shared = self.bytes[pos] as usize;
            let slen = self.bytes[pos + 1] as usize;
            buf.truncate(shared);
            for s in 0..slen {
                buf.push(self.u16_at(pos + 2 + 2 * s));
            }
            let n = self.bytes[pos + 2 + 2 * slen] as usize;
            pos += 3 + 2 * slen;
            if j == k {
                return ReadingRef {
                    n_entries: n,
                    entry_off: eoff,
                };
            }
            for _ in 0..n {
                eoff = self.skip_entry(eoff);
            }
        }
        unreachable!()
    }

    /// Decodes only the first reading of block `b` (no entry bookkeeping).
    fn block_head(&self, b: usize, buf: &mut Vec<SylId>) {
        let pos = self.readings_off + self.u32_at(self.blocks_off + 8 * b);
        let slen = self.bytes[pos + 1] as usize;
        buf.clear();
        for s in 0..slen {
            buf.push(self.u16_at(pos + 2 + 2 * s));
        }
    }

    /// Index of the first reading that is not less than `key`.
    pub fn lower_bound(&self, key: &[SylId], scratch: &mut Vec<SylId>) -> usize {
        if self.n_readings == 0 {
            return 0;
        }
        // Last block whose head is < key.
        let (mut lo, mut hi) = (0usize, self.n_blocks);
        while lo < hi {
            let mid = (lo + hi) / 2;
            self.block_head(mid, scratch);
            if scratch.as_slice() < key {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == 0 {
            return 0;
        }
        let b = lo - 1;
        let start = b * BLOCK;
        let end = (start + BLOCK).min(self.n_readings);
        // Walk the block once, decoding incrementally.
        let mut pos = self.readings_off + self.u32_at(self.blocks_off + 8 * b);
        scratch.clear();
        for i in start..end {
            let shared = self.bytes[pos] as usize;
            let slen = self.bytes[pos + 1] as usize;
            scratch.truncate(shared);
            for s in 0..slen {
                scratch.push(self.u16_at(pos + 2 + 2 * s));
            }
            if scratch.as_slice() >= key {
                return i;
            }
            pos += 3 + 2 * slen;
        }
        end
    }

    /// The readings that start with `prefix`.
    pub fn prefix_range(&self, prefix: &[SylId], scratch: &mut Vec<SylId>) -> Range<usize> {
        let lo = self.lower_bound(prefix, scratch);
        let hi = match prefix.split_last() {
            None => self.n_readings,
            Some((last, head)) => {
                let mut next: Vec<SylId> = head.to_vec();
                next.push(last + 1);
                self.lower_bound(&next, scratch)
            }
        };
        lo..hi.max(lo)
    }

    /// The best (first) weight byte of a reading's entries.
    pub fn best_q(&self, r: ReadingRef) -> u8 {
        if r.n_entries == 0 {
            return 0;
        }
        let n = self.bytes[r.entry_off] as usize;
        self.bytes[r.entry_off + 1 + 2 * n]
    }

    /// The entries of a reading, best first: (text, weight byte).
    pub fn entries(&self, r: ReadingRef, max: usize) -> Vec<(String, u8)> {
        let mut out = Vec::with_capacity(r.n_entries.min(max));
        let mut off = r.entry_off;
        for _ in 0..r.n_entries.min(max) {
            let (text, q) = self.entry_at(off);
            out.push((text, q));
            off = self.skip_entry(off);
        }
        out
    }

    fn entry_at(&self, off: usize) -> (String, u8) {
        let n = self.bytes[off] as usize;
        let text: String = (0..n)
            .map(|k| self.char_of(self.u16_at(off + 1 + 2 * k)))
            .collect();
        (text, self.bytes[off + 1 + 2 * n])
    }

    /// Common words (two characters or more) that start with `first`, best first.
    pub fn continuations(&self, first: char) -> Vec<(String, u8)> {
        let Some(id) = self.char_id(first) else {
            return Vec::new();
        };
        let n = self.u32_at(self.predict_off);
        let table = self.predict_off + 4;
        let flat = table + 12 * n;
        let (mut lo, mut hi) = (0usize, n);
        while lo < hi {
            let mid = (lo + hi) / 2;
            if self.u32_at(table + 12 * mid) < id as usize {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo == n || self.u32_at(table + 12 * lo) != id as usize {
            return Vec::new();
        }
        let start = self.u32_at(table + 12 * lo + 4);
        let count = self.u32_at(table + 12 * lo + 8);
        (start..start + count)
            .map(|k| self.entry_at(self.entries_off + self.u32_at(flat + 4 * k)))
            .collect()
    }
}

/// Collects words and writes the binary format.
#[derive(Default)]
pub struct LexiconBuilder {
    syllables: Vec<String>,
    syl_freq: Vec<f32>,
    /// (reading, text, ln weight)
    words: Vec<(Vec<SylId>, String, f32)>,
    /// ln Z to store instead of this file's own (layers of one dictionary share it).
    lnz: Option<f32>,
}

impl LexiconBuilder {
    /// `syllables` sorted and unique; `freq` per syllable.
    pub fn new(syllables: Vec<String>, freq: Vec<f32>) -> Self {
        LexiconBuilder {
            syllables,
            syl_freq: freq,
            words: Vec::new(),
            lnz: None,
        }
    }

    /// Stores `lnz` as the dictionary's ln Z, so that the costs of words in separately built
    /// layers compare (see [`crate::compile::Compiler::build_layers`]).
    pub fn set_lnz(&mut self, lnz: f32) {
        self.lnz = Some(lnz);
    }

    pub fn add(&mut self, reading: Vec<SylId>, text: String, ln_weight: f32) {
        self.words.push((reading, text, ln_weight));
    }

    pub fn build(mut self) -> io::Result<Vec<u8>> {
        // Characters, numbered in code point order.
        let mut chars: Vec<char> = self.words.iter().flat_map(|w| w.1.chars()).collect();
        chars.sort_unstable();
        chars.dedup();
        if chars.len() > u16::MAX as usize {
            return Err(bad("more than 65535 distinct characters"));
        }
        let char_id = |c: char| chars.binary_search(&c).unwrap() as u16;

        // Group by reading, best first; drop duplicate (reading, text) keeping the best weight.
        self.words
            .sort_by(|a, b| a.0.cmp(&b.0).then(b.2.total_cmp(&a.2)).then(a.1.cmp(&b.1)));
        self.words.dedup_by(|b, a| a.0 == b.0 && a.1 == b.1);
        let total: f64 = self.words.iter().map(|w| (w.2 as f64).exp()).sum();
        let lnz = self.lnz.unwrap_or(total.max(1.0).ln() as f32);

        let mut readings: Vec<(Vec<SylId>, Range<usize>)> = Vec::new();
        let mut i = 0;
        while i < self.words.len() {
            let mut j = i;
            while j < self.words.len() && self.words[j].0 == self.words[i].0 {
                j += 1;
            }
            readings.push((self.words[i].0.clone(), i..j.min(i + MAX_PER_READING)));
            i = j;
        }

        let mut blocks = Vec::new();
        let mut rbytes = Vec::new();
        let mut ebytes: Vec<u8> = Vec::new();
        let mut entry_offsets: Vec<(usize, u32)> = Vec::new(); // (word index, entry offset)
        let mut n_entries = 0usize;
        let mut prev: &[SylId] = &[];
        for (k, (reading, range)) in readings.iter().enumerate() {
            if reading.len() > u8::MAX as usize {
                return Err(bad("reading too long"));
            }
            if k % BLOCK == 0 {
                blocks.push((rbytes.len() as u32, ebytes.len() as u32));
                prev = &[];
            }
            let shared = prev
                .iter()
                .zip(reading.iter())
                .take_while(|(a, b)| a == b)
                .count();
            rbytes.push(shared as u8);
            rbytes.push((reading.len() - shared) as u8);
            for s in &reading[shared..] {
                rbytes.extend_from_slice(&s.to_le_bytes());
            }
            rbytes.push(range.len() as u8);
            for w in range.clone() {
                let (_, text, lnw) = &self.words[w];
                let n = text.chars().count();
                if n > u8::MAX as usize {
                    return Err(bad("word too long"));
                }
                entry_offsets.push((w, ebytes.len() as u32));
                ebytes.push(n as u8);
                for c in text.chars() {
                    ebytes.extend_from_slice(&char_id(c).to_le_bytes());
                }
                ebytes.push((lnw * Q_SCALE).round().clamp(0.0, 255.0) as u8);
                n_entries += 1;
            }
            prev = reading;
        }

        // Prediction lists: for each first character, the best longer words (distinct texts).
        let mut by_first: Vec<(u16, f32, usize, u32)> = entry_offsets
            .iter()
            .filter(|(w, _)| self.words[*w].1.chars().count() >= 2)
            .map(|&(w, off)| {
                let first = self.words[w].1.chars().next().unwrap();
                (char_id(first), self.words[w].2, w, off)
            })
            .collect();
        by_first.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
        let mut table: Vec<(u32, u32, u32)> = Vec::new();
        let mut flat: Vec<u32> = Vec::new();
        let mut i = 0;
        while i < by_first.len() {
            let c = by_first[i].0;
            let start = flat.len() as u32;
            let mut seen: Vec<&str> = Vec::new();
            while i < by_first.len() && by_first[i].0 == c {
                let text = self.words[by_first[i].2].1.as_str();
                if seen.len() < PREDICT_PER_CHAR && !seen.contains(&text) {
                    seen.push(text);
                    flat.push(by_first[i].3);
                }
                i += 1;
            }
            table.push((c as u32, start, flat.len() as u32 - start));
        }

        let mut out = vec![0u8; HEADER];
        let syl_off = out.len();
        for s in &self.syllables {
            out.push(s.len() as u8);
            out.extend_from_slice(s.as_bytes());
        }
        for f in &self.syl_freq {
            out.extend_from_slice(&f.to_bits().to_le_bytes());
        }
        let chars_off = out.len();
        for c in &chars {
            out.extend_from_slice(&(*c as u32).to_le_bytes());
        }
        let blocks_off = out.len();
        for (r, e) in &blocks {
            out.extend_from_slice(&r.to_le_bytes());
            out.extend_from_slice(&e.to_le_bytes());
        }
        let readings_off = out.len();
        out.extend_from_slice(&rbytes);
        let entries_off = out.len();
        out.extend_from_slice(&ebytes);
        let predict_off = out.len();
        out.extend_from_slice(&(table.len() as u32).to_le_bytes());
        for (c, s, n) in &table {
            out.extend_from_slice(&c.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&n.to_le_bytes());
        }
        for off in &flat {
            out.extend_from_slice(&off.to_le_bytes());
        }
        let total_len = out.len();
        let header: [u32; 14] = [
            1,
            self.syllables.len() as u32,
            chars.len() as u32,
            readings.len() as u32,
            n_entries as u32,
            syl_off as u32,
            chars_off as u32,
            blocks_off as u32,
            readings_off as u32,
            entries_off as u32,
            predict_off as u32,
            total_len as u32,
            blocks.len() as u32,
            lnz.to_bits(),
        ];
        out[..8].copy_from_slice(MAGIC);
        for (k, v) in header.iter().enumerate() {
            out[8 + 4 * k..12 + 4 * k].copy_from_slice(&v.to_le_bytes());
        }
        Ok(out)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A small dictionary for tests: (text, reading, weight).
    pub(crate) const SAMPLE: &[(&str, &str, f32)] = &[
        ("你", "ni", 1_400_000.0),
        ("泥", "ni", 60_000.0),
        ("好", "hao", 7_000_000.0),
        ("号", "hao", 900_000.0),
        ("你好", "ni hao", 330_000.0),
        ("中", "zhong", 7_600_000.0),
        ("种", "zhong", 1_500_000.0),
        ("国", "guo", 3_000_000.0),
        ("过", "guo", 2_500_000.0),
        ("中国", "zhong guo", 500_000.0),
        ("中国人", "zhong guo ren", 120_000.0),
        ("人", "ren", 5_000_000.0),
        ("北", "bei", 900_000.0),
        ("被", "bei", 1_800_000.0),
        ("京", "jing", 300_000.0),
        ("经", "jing", 1_900_000.0),
        ("北京", "bei jing", 1_100_000.0),
        ("大", "da", 6_000_000.0),
        ("学", "xue", 1_700_000.0),
        ("大学", "da xue", 500_000.0),
        ("北京大学", "bei jing da xue", 210_000.0),
        ("西", "xi", 900_000.0),
        ("安", "an", 800_000.0),
        ("先", "xian", 1_600_000.0),
        ("西安", "xi an", 55_000.0),
        ("方案", "fang an", 300_000.0),
        ("反感", "fan gan", 30_000.0),
        ("今天", "jin tian", 500_000.0),
        ("天气", "tian qi", 490_000.0),
        ("不错", "bu cuo", 500_000.0),
        ("今", "jin", 900_000.0),
        ("天", "tian", 2_000_000.0),
        ("气", "qi", 1_000_000.0),
        ("不", "bu", 20_000_000.0),
        ("错", "cuo", 600_000.0),
        ("是", "shi", 31_000_000.0),
        ("我", "wo", 29_000_000.0),
        ("们", "men", 4_000_000.0),
        ("我们", "wo men", 500_000.0),
    ];

    pub(crate) const SYLLABLES: &[&str] = &[
        "a", "ai", "an", "ang", "ba", "bei", "bu", "cuo", "da", "fan", "fang", "gan", "guo", "hao",
        "jin", "jing", "men", "ni", "qi", "ren", "shi", "tian", "wo", "xi", "xian", "xue", "zhong",
        "zhuo",
    ];

    pub(crate) fn sample() -> Lexicon {
        let names: Vec<String> = SYLLABLES.iter().map(|s| s.to_string()).collect();
        let n = names.len();
        let syl = Syllables::new(names.clone(), vec![1.0; n]);
        let mut b = LexiconBuilder::new(names, vec![1.0; n]);
        for (text, reading, w) in SAMPLE {
            b.add(
                syl.parse_reading(reading).unwrap(),
                text.to_string(),
                w.ln(),
            );
        }
        Lexicon::from_bytes(b.build().unwrap()).unwrap()
    }

    #[test]
    fn round_trip() {
        let lex = sample();
        let syl = lex.syllables().clone();
        let mut scratch = Vec::new();
        let key = syl.parse_reading("zhong guo").unwrap();
        let i = lex.lower_bound(&key, &mut scratch);
        let mut buf = Vec::new();
        let r = lex.reading(i, &mut buf);
        assert_eq!(buf, key);
        assert_eq!(lex.entries(r, 10)[0].0, "中国");

        let ni = syl.parse_reading("ni").unwrap();
        let r = lex.reading(lex.lower_bound(&ni, &mut scratch), &mut buf);
        let texts: Vec<String> = lex.entries(r, 10).into_iter().map(|e| e.0).collect();
        assert_eq!(texts, ["你", "泥"]);
    }

    #[test]
    fn prefix_ranges() {
        let lex = sample();
        let syl = lex.syllables().clone();
        let mut scratch = Vec::new();
        let mut buf = Vec::new();
        let zhong = syl.parse_reading("zhong").unwrap();
        let r = lex.prefix_range(&zhong, &mut scratch);
        let all: Vec<String> = r
            .map(|i| {
                lex.reading(i, &mut buf);
                syl.format_reading(&buf)
            })
            .collect();
        assert_eq!(all, ["zhong", "zhong guo", "zhong guo ren"]);
        // Every reading is found by its own lower bound.
        for i in 0..lex.n_readings() {
            lex.reading(i, &mut buf);
            let key = buf.clone();
            assert_eq!(lex.lower_bound(&key, &mut scratch), i);
        }
    }

    #[test]
    fn continuations() {
        let lex = sample();
        let c: Vec<String> = lex.continuations('中').into_iter().map(|e| e.0).collect();
        assert_eq!(c, ["中国", "中国人"]);
        assert!(lex.continuations('龘').is_empty());
    }

    #[test]
    fn rejects_garbage() {
        assert!(Lexicon::from_bytes(vec![0; 100]).is_err());
    }
}
