// SPDX-License-Identifier: GPL-3.0-only
// Portions Copyright (c) 2026 anDrop contributors (TakeruF/androp 5c808fc).
//! Lyra's small encodings, after anDrop's `lyra_control.py` and
//! `lyra_express.py` (TakeruF/androp, GPL-3.0-only), rewritten in Rust:
//!
//! * protobuf fields read into a map (the control messages);
//! * the mesh frames around them (`kind, 4, length` and a body);
//! * Express "nodes": `kind u16, tag u16, length u32, data`, nested in
//!   "choices";
//! * AES-GCM with the IV in front and the tag behind.

use std::collections::HashMap;

use ring::aead::{AES_128_GCM, AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};

use crate::{Error, Result, random_bytes};

/// A refusal with a short fixed code, never text the other side sent.
pub fn fail(code: &str) -> Error {
    Error::Protocol(format!("Xiaomi share: {code}"))
}

pub fn require(ok: bool, code: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(fail(code)) }
}

// ---- protobuf ----

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(0x80 | (n as u8 & 0x7f));
        n >>= 7;
    }
    out.push(n as u8);
}

/// A protobuf message written field by field.
#[derive(Clone, Default)]
pub struct Msg(Vec<u8>);

impl Msg {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn int(mut self, tag: u32, value: u64) -> Self {
        varint(&mut self.0, (tag as u64) << 3);
        varint(&mut self.0, value);
        self
    }

    pub fn bytes(mut self, tag: u32, value: &[u8]) -> Self {
        varint(&mut self.0, (tag as u64) << 3 | 2);
        varint(&mut self.0, value.len() as u64);
        self.0.extend_from_slice(value);
        self
    }

    pub fn build(self) -> Vec<u8> {
        self.0
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Field {
    Int(u64),
    Bytes(Vec<u8>),
}

/// A protobuf message read into its fields.
#[derive(Clone, Debug, Default)]
pub struct Fields(HashMap<u32, Vec<Field>>);

pub const MAX_MESSAGE: usize = 65_535;

impl Fields {
    /// Read `data`; a tag may repeat only if listed in `repeated`.
    pub fn parse_with(data: &[u8], limit: usize, repeated: &[u32]) -> Result<Self> {
        require(data.len() <= limit, "message_size")?;
        let mut pos = 0;
        let integer = |pos: &mut usize| -> Result<u64> {
            let mut value = 0u64;
            for shift in (0..64).step_by(7) {
                let octet = *data.get(*pos).ok_or_else(|| fail("bad_varint"))?;
                *pos += 1;
                value |= ((octet & 0x7f) as u64) << shift;
                if octet < 0x80 {
                    return Ok(value);
                }
            }
            Err(fail("bad_varint"))
        };
        let mut fields: HashMap<u32, Vec<Field>> = HashMap::new();
        let mut count = 0;
        while pos < data.len() {
            let key = integer(&mut pos)?;
            let (tag, wire) = (key >> 3, key & 7);
            require(tag > 0 && tag < 1 << 29 && count < 512, "bad_tag")?;
            let tag = tag as u32;
            require(
                !fields.contains_key(&tag) || repeated.contains(&tag),
                "bad_tag",
            )?;
            let field = match wire {
                0 => Field::Int(integer(&mut pos)?),
                1 | 2 | 5 => {
                    let size = match wire {
                        2 => integer(&mut pos)? as usize,
                        1 => 8,
                        _ => 4,
                    };
                    require(size <= data.len() - pos, "field_size")?;
                    pos += size;
                    Field::Bytes(data[pos - size..pos].to_vec())
                }
                _ => return Err(fail("wire_type")),
            };
            fields.entry(tag).or_default().push(field);
            count += 1;
        }
        Ok(Self(fields))
    }

    pub fn parse(data: &[u8]) -> Result<Self> {
        Self::parse_with(data, MAX_MESSAGE, &[])
    }

    pub fn has(&self, tag: u32) -> bool {
        self.0.contains_key(&tag)
    }

    pub fn int(&self, tag: u32) -> Option<u64> {
        match self.0.get(&tag)?.first()? {
            Field::Int(v) => Some(*v),
            Field::Bytes(_) => None,
        }
    }

    pub fn bytes(&self, tag: u32) -> Option<&[u8]> {
        match self.0.get(&tag)?.first()? {
            Field::Bytes(v) => Some(v),
            Field::Int(_) => None,
        }
    }

    /// Every value of a repeated bytes field.
    pub fn all(&self, tag: u32) -> Vec<&[u8]> {
        self.0
            .get(&tag)
            .map(|v| {
                v.iter()
                    .filter_map(|f| match f {
                        Field::Bytes(b) => Some(b.as_slice()),
                        Field::Int(_) => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A nested message (missing reads as empty).
    pub fn sub(&self, tag: u32) -> Result<Fields> {
        match self.0.get(&tag).and_then(|v| v.first()) {
            None => Ok(Fields::default()),
            Some(Field::Bytes(b)) => Fields::parse(b),
            Some(Field::Int(_)) => Err(fail("field_type")),
        }
    }
}

// ---- mesh frames ----

pub const PHYSICAL: u8 = 9;
pub const LOGICAL: u8 = 17;
pub const PROXY: u8 = 33;
pub const PORT: u8 = 41;

/// A physical (9) or logical (17) frame around a control message.
pub fn envelope(kind: u8, payload: &[u8]) -> Vec<u8> {
    let inner = Msg::new()
        .bytes(if kind == PHYSICAL { 2 } else { 1 }, payload)
        .build();
    let body = Msg::new().bytes(2, &inner).build();
    let mut out = vec![kind, 4];
    out.extend_from_slice(&((body.len() + 4) as u16).to_be_bytes());
    out.extend_from_slice(&body);
    out
}

/// Open a physical or logical frame: its kind and control message.
pub fn unpack(frame: &[u8]) -> Result<(u8, Fields)> {
    require(frame.len() >= 4, "short_frame")?;
    let size = u16::from_be_bytes([frame[2], frame[3]]) as usize;
    require(
        frame[1] == 4 && size == frame.len() && matches!(frame[0], PHYSICAL | LOGICAL),
        "frame_header",
    )?;
    let body = Fields::parse(&frame[4..])?.sub(2)?;
    let kind = frame[0];
    Ok((kind, body.sub(if kind == PHYSICAL { 2 } else { 1 })?))
}

// ---- Express nodes ----

pub fn node(kind: u16, tag: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(8 + data.len());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&tag.to_be_bytes());
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(data);
    out
}

pub fn number(tag: u16, value: u32) -> Vec<u8> {
    node(3, tag, &value.to_be_bytes())
}

pub fn offset(tag: u16, value: u64) -> Vec<u8> {
    node(4, tag, &value.to_be_bytes())
}

pub fn flag(tag: u16, value: bool) -> Vec<u8> {
    node(1, tag, &[value as u8])
}

pub fn data(tag: u16, value: &[u8]) -> Vec<u8> {
    node(5, tag, value)
}

pub fn choice(branch: u16, values: &[Vec<u8>]) -> Vec<u8> {
    let inside = node(256, branch, &values.concat());
    let mut body = branch.to_be_bytes().to_vec();
    body.extend_from_slice(&inside);
    node(257, 65535, &body)
}

/// The nodes of a choice, by tag.
#[derive(Clone, Debug)]
pub struct Row(HashMap<u16, (u16, Vec<u8>)>);

impl Row {
    pub fn parse(data: &[u8], expected: u16) -> Result<Self> {
        require(data.len() >= 18, "short_express")?;
        let u16_at = |i: usize| u16::from_be_bytes([data[i], data[i + 1]]);
        let u32_at = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize;
        require(
            (
                u16_at(0),
                u16_at(2),
                u32_at(4),
                u16_at(8),
                u16_at(10),
                u16_at(12),
                u32_at(14),
            ) == (
                257,
                65535,
                data.len() - 8,
                expected,
                256,
                expected,
                data.len() - 18,
            ),
            "express_phase",
        )?;
        let mut nodes = HashMap::new();
        let mut pos = 18;
        while pos < data.len() {
            require(data.len() - pos >= 8, "short_node")?;
            let (kind, tag, size) = (u16_at(pos), u16_at(pos + 2), u32_at(pos + 4));
            pos += 8;
            require(
                size <= data.len() - pos && !nodes.contains_key(&tag) && nodes.len() < 64,
                "invalid_node",
            )?;
            nodes.insert(tag, (kind, data[pos..pos + size].to_vec()));
            pos += size;
        }
        Ok(Self(nodes))
    }

    pub fn has(&self, tag: u16) -> bool {
        self.0.contains_key(&tag)
    }

    pub fn value(&self, tag: u16, kind: u16) -> Result<&[u8]> {
        match self.0.get(&tag) {
            Some((k, v)) if *k == kind => Ok(v),
            _ => Err(fail("field_type")),
        }
    }

    pub fn number(&self, tag: u16) -> Result<u32> {
        let v = self.value(tag, 3)?;
        require(v.len() == 4, "integer_size")?;
        Ok(u32::from_be_bytes(v.try_into().unwrap()))
    }

    pub fn offset(&self, tag: u16) -> Result<u64> {
        let v = self.value(tag, 4)?;
        require(v.len() == 8, "integer_size")?;
        Ok(u64::from_be_bytes(v.try_into().unwrap()))
    }
}

// ---- AES-GCM ----

fn key(raw: &[u8]) -> LessSafeKey {
    let algorithm = if raw.len() == 16 {
        &AES_128_GCM
    } else {
        &AES_256_GCM
    };
    LessSafeKey::new(UnboundKey::new(algorithm, raw).expect("16 or 32 byte key"))
}

/// `iv ‖ ciphertext ‖ tag`.
pub fn seal(raw: &[u8], plain: &[u8]) -> Vec<u8> {
    let iv = random_bytes::<12>();
    let mut out = plain.to_vec();
    let tag = key(raw)
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut out)
        .expect("AES-GCM seals any length used here");
    [&iv[..], &out, tag.as_ref()].concat()
}

pub fn open(raw: &[u8], sealed: &[u8]) -> Result<Vec<u8>> {
    require(sealed.len() >= 28, "short_ciphertext")?;
    let nonce = Nonce::try_assume_unique_for_key(&sealed[..12]).expect("12 bytes");
    let mut buf = sealed[12..].to_vec();
    let plain = key(raw)
        .open_in_place(nonce, Aad::empty(), &mut buf)
        .map_err(|_| fail("decrypt"))?;
    Ok(plain.to_vec())
}

/// One block of file data on a TCP lane: a 10-byte header with the length,
/// then `iv ‖ tag ‖ ciphertext` of `data ‖ metadata ‖ metadata length`.
pub fn chunk(raw: &[u8], position: u64, data: &[u8], stream: u32) -> Vec<u8> {
    let metadata = choice(
        256,
        &[
            node(5, 0, b""),
            number(1, stream),
            offset(2, position),
            number(3, data.len() as u32),
        ],
    );
    let mut plain = data.to_vec();
    plain.extend_from_slice(&metadata);
    plain.extend_from_slice(&(metadata.len() as u16).to_be_bytes());
    let sealed = seal(raw, &plain);
    let (iv, rest) = sealed.split_at(12);
    let (ct, tag) = rest.split_at(rest.len() - 16);
    let mut out = vec![0u8; 6];
    out.extend_from_slice(&((sealed.len()) as u32).to_be_bytes());
    out.extend_from_slice(iv);
    out.extend_from_slice(tag);
    out.extend_from_slice(ct);
    out
}

/// Open what follows a chunk's header; checks stream, position and size.
pub fn open_chunk(
    raw: &[u8],
    packet: &[u8],
    stream: u32,
    position: u64,
    remaining: u64,
) -> Result<Vec<u8>> {
    require(packet.len() >= 28, "block_length")?;
    let sealed = [&packet[..12], &packet[28..], &packet[12..28]].concat();
    let plain = open(raw, &sealed)?;
    require(plain.len() >= 2, "block_size")?;
    let end = plain.len() - 2;
    let meta = u16::from_be_bytes([plain[end], plain[end + 1]]) as usize;
    require(meta <= end, "block_size")?;
    let n = end - meta;
    require(
        (n as u64) <= remaining && (n > 0 || remaining == 0),
        "block_size",
    )?;
    let row = Row::parse(&plain[n..end], 256)?;
    require(
        row.number(1)? == stream && row.offset(2)? == position && row.number(3)? as usize == n,
        "block_metadata",
    )?;
    Ok(plain[..n].to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protobuf_round_trip() {
        let inner = Msg::new().int(1, 300).bytes(2, b"xy").build();
        let outer = Msg::new().bytes(5, &inner).int(7, 1).bytes(5, b"z").build();
        assert!(Fields::parse(&outer).is_err());
        let f = Fields::parse_with(&outer, MAX_MESSAGE, &[5]).unwrap();
        assert_eq!(f.all(5).len(), 2);
        let sub = f.sub(5).unwrap();
        assert_eq!((sub.int(1), sub.bytes(2)), (Some(300), Some(&b"xy"[..])));
        assert_eq!(f.int(7), Some(1));
        assert!(Fields::parse(&[0x0a, 5, 1]).is_err());
    }

    #[test]
    fn frames_round_trip() {
        let payload = Msg::new().int(2, 1).build();
        for kind in [PHYSICAL, LOGICAL] {
            let (k, f) = unpack(&envelope(kind, &payload)).unwrap();
            assert_eq!((k, f.int(2)), (kind, Some(1)));
        }
        let mut bad = envelope(LOGICAL, &payload);
        bad[3] += 1;
        assert!(unpack(&bad).is_err());
    }

    #[test]
    fn express_nodes() {
        let c = choice(4, &[number(0, 7), offset(2, 1 << 40), data(5, b"id")]);
        let row = Row::parse(&c, 4).unwrap();
        assert_eq!(row.number(0).unwrap(), 7);
        assert_eq!(row.offset(2).unwrap(), 1 << 40);
        assert_eq!(row.value(5, 5).unwrap(), b"id");
        assert!(row.number(5).is_err());
        assert!(Row::parse(&c, 3).is_err());
    }

    #[test]
    fn chunks_round_trip() {
        let k = [9u8; 16];
        let c = chunk(&k, 4096, b"hello", 2);
        let length = u32::from_be_bytes(c[6..10].try_into().unwrap()) as usize;
        assert_eq!(length, c.len() - 10);
        assert_eq!(open_chunk(&k, &c[10..], 2, 4096, 10).unwrap(), b"hello");
        assert!(open_chunk(&k, &c[10..], 1, 4096, 10).is_err());
        assert!(open_chunk(&k, &c[10..], 2, 0, 10).is_err());
        assert!(open_chunk(&k, &c[10..], 2, 4096, 3).is_err());
        let end = chunk(&k, 5, b"", 2);
        assert_eq!(open_chunk(&k, &end[10..], 2, 5, 0).unwrap(), b"");
    }
}
