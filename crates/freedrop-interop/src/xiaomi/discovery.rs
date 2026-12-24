// SPDX-License-Identifier: GPL-3.0-only
// Portions Copyright (c) 2026 anDrop contributors (TakeruF/androp 5c808fc).
//! How Xiaomi devices announce themselves on the LAN: mDNS service
//! `_lyra-mdns._udp`, with TXT entries `AppData` (base64) and `MediumType`.
//! `AppData` holds the device type, a 4-byte identifier (also the instance
//! name, in hex), whether sharing is on, the name and the KCP port. After
//! HyperClix's `discovery.rs` (MIT) and anDrop's `lyra_discovery.py` and
//! `lyra_listen.py` (GPL-3.0-only).

use data_encoding::{BASE64, BASE64_NOPAD};

pub const SERVICE: &str = "_lyra-mdns._udp.local.";
/// What we announce as our device type (anDrop's choice; phones list it as
/// a computer).
pub const OUR_TYPE: u8 = 21;

/// What a device's announcement says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Advert {
    /// `AppData` bytes 3..7, in lower-case hex; also the instance name.
    pub ident: String,
    pub device_type: u8,
    /// Empty when the device hides it.
    pub name: String,
    /// The UDP port its KCP link listens on.
    pub port: u16,
    /// 128 for Wi-Fi LAN, 256 for the other medium.
    pub medium: u64,
    /// Sharing is switched on (off means: forget the device).
    pub sharing: bool,
}

impl Advert {
    pub fn is_tablet(&self) -> bool {
        self.device_type == 2
    }
}

/// Parse a TXT record's `AppData` and `MediumType` values.
pub fn parse(app_data: &[u8], medium: &[u8]) -> Option<Advert> {
    let medium: u64 = match medium.strip_suffix(b"\0").unwrap_or(medium) {
        b"128" => 128,
        b"256" => 256,
        _ => return None,
    };
    let encoded = app_data.strip_suffix(b"\0").unwrap_or(app_data);
    if encoded.is_empty() || encoded.len() > 1024 {
        return None;
    }
    let data = BASE64
        .decode(encoded)
        .or_else(|_| BASE64_NOPAD.decode(encoded))
        .ok()?;
    if data.len() < 7 {
        return None;
    }
    let flags = u16::from_be_bytes([data[0], data[1]]);
    let mut pos = 7;
    for (bit, width) in [(0, 2), (1, 2), (2, 3)] {
        if flags & (1 << bit) != 0 {
            pos += width;
        }
    }
    let (mut sharing, mut port, mut label) = (None, None, None);
    while pos < data.len() {
        let kind = data[pos];
        let len = *data.get(pos + 1)? as usize;
        pos += 2;
        let value = data.get(pos..pos + len)?;
        pos += len;
        match kind {
            1 if (1..=4).contains(&len) && sharing.is_none() => {
                sharing = Some(value[len - 1] & 0x80 != 0)
            }
            2 if label.is_none() => label = Some(value),
            10 if len >= 3 && value[0] & 1 != 0 && port.is_none() => {
                port = Some(u16::from_be_bytes([value[1], value[2]]))
            }
            1 | 2 | 10 => return None,
            _ => {}
        }
    }
    let port = port.filter(|p| *p >= 1024)?;
    let name = match label {
        Some(label) if flags & 8 == 0 => String::from_utf8_lossy(label)
            .chars()
            .filter(|c| !c.is_control())
            .take(64)
            .collect::<String>()
            .trim()
            .to_owned(),
        _ => String::new(),
    };
    Some(Advert {
        ident: data[3..7].iter().map(|b| format!("{b:02x}")).collect(),
        device_type: data[2],
        name,
        port,
        medium,
        sharing: sharing?,
    })
}

/// Our TXT entries: sharing on, `name` (at most 15 bytes) and `port`.
pub fn announce(ident: [u8; 4], port: u16, name: &str) -> Vec<(&'static str, String)> {
    let mut name = name.as_bytes().to_vec();
    name.truncate(15);
    while std::str::from_utf8(&name).is_err() {
        name.pop();
    }
    let mut data = vec![0, 0, OUR_TYPE];
    data.extend_from_slice(&ident);
    data.extend_from_slice(&[1, 1, 0x80, 2, name.len() as u8]);
    data.extend_from_slice(&name);
    data.extend_from_slice(&[10, 3, 1]);
    data.extend_from_slice(&port.to_be_bytes());
    vec![
        ("AppData", BASE64.encode(&data)),
        ("MediumType", "128".into()),
        ("CH", "0".into()),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(flags: u16, extra: &[u8], share: u8) -> Vec<u8> {
        let mut raw = flags.to_be_bytes().to_vec();
        raw.extend_from_slice(&[1, 0xab, 0xcd, 0x01, 0x02]);
        raw.extend_from_slice(extra);
        raw.extend_from_slice(&[1, 1, share, 2, 9]);
        raw.extend_from_slice(b"Xiaomi 14");
        raw.extend_from_slice(&[10, 3, 1]);
        raw.extend_from_slice(&34886u16.to_be_bytes());
        BASE64.encode(&raw).into_bytes()
    }

    #[test]
    fn reads_a_phone() {
        let advert = parse(&sample(0, &[], 0x80), b"128").unwrap();
        assert_eq!(
            advert,
            Advert {
                ident: "abcd0102".into(),
                device_type: 1,
                name: "Xiaomi 14".into(),
                port: 34886,
                medium: 128,
                sharing: true,
            }
        );
        // Optional fields announced by the flags are skipped.
        assert_eq!(
            parse(&sample(0b101, &[9; 5], 0x80), b"128").unwrap().port,
            34886
        );
        // Bit 3 hides the name; sharing can be off.
        let hidden = parse(&sample(8, &[], 0), b"256").unwrap();
        assert_eq!(
            (hidden.name.as_str(), hidden.sharing, hidden.medium),
            ("", false, 256)
        );
    }

    #[test]
    fn rejects_damage() {
        assert!(parse(b"!!", b"128").is_none());
        assert!(parse(&sample(0, &[], 0x80), b"64").is_none());
        assert!(parse(BASE64.encode(&[0, 0, 3]).as_bytes(), b"128").is_none());
        let mut raw = sample(0, &[], 0x80);
        raw.truncate(raw.len() - 4);
        assert!(parse(&raw, b"128").is_none());
    }

    #[test]
    fn our_announcement_reads_back() {
        let txt = announce([0xde, 0xad, 0xbe, 0xef], 40000, "FreeDrop 的电脑很长的名字");
        let advert = parse(txt[0].1.as_bytes(), txt[1].1.as_bytes()).unwrap();
        assert_eq!(
            (advert.ident.as_str(), advert.port, advert.device_type),
            ("deadbeef", 40000, OUR_TYPE)
        );
        assert!(advert.name.len() <= 15 && advert.sharing);
    }
}
