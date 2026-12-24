//! How Quick Share devices name themselves on mDNS.
//!
//! Ported from adityatelange/quickshare-cli-py (MIT, `mdns.py`), which
//! documents the layout against Google's nearby sources:
//!
//! * service type `_` + hex(SHA-256("NearbySharing")[0..6]) + `._tcp`;
//! * instance name = URL-safe Base64 without padding of
//!   `[version<<5 | pcp] endpoint_id(4) service_hash(3) 0 0`;
//! * TXT `n` = the same Base64 of the "endpoint info":
//!   `[version<<5 | no_name<<4 | type<<1] salt(2) metadata_key(14) len name`.

use data_encoding::BASE64URL_NOPAD;
use sha2::{Digest, Sha256};

use crate::DeviceKind;

pub const SERVICE_TYPE: &str = "_FC9F5ED42C8A._tcp.local.";
pub const TXT_ENDPOINT_INFO: &str = "n";

const PCP_P2P_POINT_TO_POINT: u8 = 3;
const SERVICE_INFO_VERSION: u8 = 1;
const ENDPOINT_ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ1234567890";

fn service_hash() -> [u8; 3] {
    let d = Sha256::digest(b"NearbySharing");
    [d[0], d[1], d[2]]
}

/// A fresh random four-character endpoint ID.
pub fn random_endpoint_id() -> String {
    crate::random_bytes::<4>()
        .iter()
        .map(|b| ENDPOINT_ALPHABET[*b as usize % ENDPOINT_ALPHABET.len()] as char)
        .collect()
}

pub fn instance_name(endpoint_id: &str) -> String {
    let mut payload = vec![(SERVICE_INFO_VERSION << 5) | PCP_P2P_POINT_TO_POINT];
    payload.extend_from_slice(endpoint_id.as_bytes());
    payload.extend_from_slice(&service_hash());
    payload.extend_from_slice(&[0, 0]);
    BASE64URL_NOPAD.encode(&payload)
}

/// The endpoint ID inside a Quick Share instance name.
pub fn parse_instance_name(name: &str) -> Option<String> {
    let label = name.split('.').next()?;
    let bytes = BASE64URL_NOPAD
        .decode(label.trim_end_matches('=').as_bytes())
        .ok()?;
    if bytes.len() < 8 || bytes[5..8] != service_hash() {
        return None;
    }
    let id = std::str::from_utf8(&bytes[1..5]).ok()?;
    Some(id.to_owned())
}

/// Quick Share's device type numbers (1 phone, 2 tablet, 3 laptop).
fn type_code(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Android | DeviceKind::Ios | DeviceKind::Harmonyos => 1,
        DeviceKind::Ipados => 2,
        DeviceKind::Windows | DeviceKind::Linux | DeviceKind::MacOs => 3,
        _ => 0,
    }
}

/// Phones and tablets with Quick Share run Android; laptops with it run
/// Windows (Quick Share for Windows) or ChromeOS, shown as Windows.
fn kind_from_code(code: u8) -> DeviceKind {
    match code {
        1 | 2 | 5 => DeviceKind::Android,
        3 => DeviceKind::Windows,
        _ => DeviceKind::Unknown,
    }
}

/// Endpoint info for "visible to everyone": random salt and metadata key
/// (FreeDrop has no Google account certificates), name always present.
pub fn endpoint_info(name: &str, kind: DeviceKind) -> Vec<u8> {
    let mut out = vec![type_code(kind) << 1];
    out.extend_from_slice(&crate::random_bytes::<16>());
    let mut name_bytes = name.as_bytes();
    if name_bytes.len() > 255 {
        let mut cut = 255;
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        name_bytes = &name_bytes[..cut];
    }
    out.push(name_bytes.len() as u8);
    out.extend_from_slice(name_bytes);
    out
}

/// Device kind and name from endpoint info (the name is absent for
/// contacts-only advertisements).
pub fn parse_endpoint_info(info: &[u8]) -> Option<(DeviceKind, Option<String>)> {
    let first = *info.first()?;
    let kind = kind_from_code((first >> 1) & 0b111);
    let has_no_name = first & 0b1_0000 != 0;
    if has_no_name || info.len() < 18 {
        return Some((kind, None));
    }
    let len = info[17] as usize;
    let name = info.get(18..18 + len)?;
    Some((kind, Some(String::from_utf8_lossy(name).into_owned())))
}

pub fn encode_txt(info: &[u8]) -> String {
    BASE64URL_NOPAD.encode(info)
}

pub fn decode_txt(text: &str) -> Option<Vec<u8>> {
    BASE64URL_NOPAD
        .decode(text.trim_end_matches('=').as_bytes())
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_type_is_derived_from_the_service_id() {
        let d = Sha256::digest(b"NearbySharing");
        let ty = format!("_{}._tcp.local.", data_encoding::HEXUPPER.encode(&d[..6]));
        assert_eq!(ty, SERVICE_TYPE);
    }

    #[test]
    fn instance_name_round_trips() {
        let id = random_endpoint_id();
        let name = instance_name(&id);
        assert_eq!(name.len(), 14, "10 bytes as unpadded Base64");
        assert!(name.ends_with("AA"));
        assert_eq!(
            parse_instance_name(&format!("{name}.{SERVICE_TYPE}")),
            Some(id)
        );
        assert_eq!(parse_instance_name("garbage"), None);
    }

    #[test]
    fn endpoint_info_round_trips() {
        let info = endpoint_info("小明的电脑", DeviceKind::Windows);
        let txt = encode_txt(&info);
        let back = decode_txt(&txt).unwrap();
        assert_eq!(
            parse_endpoint_info(&back),
            Some((DeviceKind::Windows, Some("小明的电脑".into())))
        );
        let hidden = [0b0001_0010u8; 17];
        assert_eq!(
            parse_endpoint_info(&hidden),
            Some((DeviceKind::Android, None))
        );
    }
}
