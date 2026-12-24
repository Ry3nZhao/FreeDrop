//! How Xiaomi phones announce themselves on the LAN: mDNS service
//! `_lyra-mdns._udp`, with a base64 `AppData` TXT entry that holds the device
//! type, the name and the KCP port (after HyperClix's `discovery.rs`, MIT).

use data_encoding::{BASE64, BASE64_NOPAD};

pub const SERVICE: &str = "_lyra-mdns._udp.local.";

/// What a phone's `AppData` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppData {
    pub name: String,
    /// The UDP port its KCP link listens on.
    pub port: u16,
    pub device_type: u32,
}

/// Parse the `AppData` TXT value: two flag bytes, the device type, four
/// more bytes, optional fields the flags announce, then type-length-value
/// entries (2 = name, 10 = flags byte and big-endian port).
pub fn parse_app_data(encoded: &[u8]) -> Option<AppData> {
    let data = BASE64
        .decode(encoded)
        .or_else(|_| BASE64_NOPAD.decode(encoded))
        .ok()?;
    if data.len() < 7 {
        return None;
    }
    let flags = u16::from_be_bytes([data[0], data[1]]);
    let mut offset = 7;
    for (bit, width) in [(0, 2), (1, 2), (2, 3)] {
        if flags & (1 << bit) != 0 {
            offset += width;
        }
    }
    let mut name = String::new();
    let mut port = 0u16;
    while offset + 2 <= data.len() {
        let kind = data[offset];
        let len = data[offset + 1] as usize;
        offset += 2;
        let value = data.get(offset..offset + len)?;
        if kind == 2 {
            name = String::from_utf8_lossy(value).into_owned();
        }
        if kind == 10 && len >= 3 && value[0] & 1 != 0 {
            port = u16::from_be_bytes([value[1], value[2]]);
        }
        offset += len;
    }
    (port != 0).then(|| AppData {
        name,
        port,
        device_type: data[2] as u32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(flags: u16, extra: &[u8]) -> Vec<u8> {
        let mut raw = flags.to_be_bytes().to_vec();
        raw.extend_from_slice(&[3, 0, 0, 0, 0]);
        raw.extend_from_slice(extra);
        raw.extend_from_slice(&[2, 9]);
        raw.extend_from_slice(b"Xiaomi 14");
        raw.extend_from_slice(&[10, 3, 1]);
        raw.extend_from_slice(&34886u16.to_be_bytes());
        BASE64.encode(&raw).into_bytes()
    }

    #[test]
    fn reads_name_port_and_type() {
        let parsed = parse_app_data(&sample(0, &[])).unwrap();
        assert_eq!(
            parsed,
            AppData {
                name: "Xiaomi 14".into(),
                port: 34886,
                device_type: 3
            }
        );
        // Optional fields announced by the flags are skipped.
        let parsed = parse_app_data(&sample(0b101, &[9, 9, 9, 9, 9])).unwrap();
        assert_eq!(parsed.port, 34886);
    }

    #[test]
    fn rejects_damage() {
        assert!(parse_app_data(b"!!").is_none());
        assert!(parse_app_data(BASE64.encode(&[0, 0, 3]).as_bytes()).is_none());
        let mut raw = sample(0, &[]);
        raw.truncate(raw.len() - 4);
        assert!(parse_app_data(&raw).is_none());
    }
}
