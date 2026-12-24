//! The parts of an MTA radio that do not touch the platform: how the
//! advertisement is laid out in Bluetooth data sections, how scan results
//! are merged into phones, how long GATT writes are put back together, and
//! where the group owner is. Shared by the platform radios and tested here.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use super::wire::{self, Advert};

/// Bluetooth data section types.
pub const AD_SERVICE_DATA_16: u8 = 0x16;
pub const AD_SERVICE_DATA_32: u8 = 0x20;
pub const AD_SERVICE_DATA_128: u8 = 0x21;
pub const AD_SERVICES_128: u8 = 0x07;
pub const AD_SERVICES_128_PARTIAL: u8 = 0x06;

const BASE_TAIL: &str = "-0000-1000-8000-00805f9b34fb";

/// A UUID string as a number.
pub fn uuid128(uuid: &str) -> Option<u128> {
    let hex: String = uuid.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok()
}

/// The 16-bit short form of a UUID on the Bluetooth base, if it is one.
pub fn uuid16(uuid: &str) -> Option<u16> {
    let uuid = uuid.to_ascii_lowercase();
    let tail = uuid.get(8..)?;
    if tail != BASE_TAIL || !uuid.starts_with("0000") {
        return None;
    }
    u16::from_str_radix(uuid.get(4..8)?, 16).ok()
}

fn uuid_string(value: u128) -> String {
    let hex = format!("{value:032x}");
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// The advertisement as data sections: the MTA service UUID and the flags
/// entry first (they fit the advertising packet, as on Android), the name
/// entry last (Android sends it in the scan response).
pub fn advert_sections(advert: &Advert) -> Vec<(u8, Vec<u8>)> {
    let mut sections = Vec::new();
    let service = uuid128(wire::ADV_SERVICE_UUID).expect("valid constant");
    sections.push((AD_SERVICES_128, service.to_le_bytes().to_vec()));
    for (uuid, data) in advert.service_data() {
        let short = uuid16(&uuid).expect("base UUIDs");
        let mut section = short.to_le_bytes().to_vec();
        section.extend_from_slice(&data);
        sections.push((AD_SERVICE_DATA_16, section));
    }
    sections
}

/// Bytes these sections take in a packet (each has a length and type byte).
pub fn packet_len(sections: &[(u8, Vec<u8>)]) -> usize {
    sections.iter().map(|(_, data)| data.len() + 2).sum()
}

/// What one received advertisement or scan response holds for MTA: whether
/// it lists the MTA service, and its service data entries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Heard {
    pub mta: bool,
    pub service_data: Vec<(String, Vec<u8>)>,
}

/// Read raw data sections (`(type, data)`).
pub fn read_sections(sections: &[(u8, Vec<u8>)]) -> Heard {
    let mta = uuid128(wire::ADV_SERVICE_UUID).expect("valid constant");
    let mut heard = Heard::default();
    for (kind, data) in sections {
        match *kind {
            AD_SERVICES_128 | AD_SERVICES_128_PARTIAL => {
                heard.mta |= data
                    .as_chunks::<16>()
                    .0
                    .iter()
                    .any(|c| u128::from_le_bytes(*c) == mta);
            }
            AD_SERVICE_DATA_16 if data.len() >= 2 => {
                let short = u16::from_le_bytes([data[0], data[1]]);
                let uuid = format!("0000{short:04x}{BASE_TAIL}");
                heard.service_data.push((uuid, data[2..].to_vec()));
            }
            AD_SERVICE_DATA_32 if data.len() >= 4 => {
                let short = u32::from_le_bytes(data[..4].try_into().unwrap());
                let uuid = format!("{short:08x}{BASE_TAIL}");
                heard.service_data.push((uuid, data[4..].to_vec()));
            }
            AD_SERVICE_DATA_128 if data.len() >= 16 => {
                let uuid = uuid_string(u128::from_le_bytes(data[..16].try_into().unwrap()));
                heard.service_data.push((uuid, data[16..].to_vec()));
            }
            _ => {}
        }
    }
    heard
}

struct Partial {
    mta: bool,
    entries: HashMap<String, Vec<u8>>,
    heard: Instant,
}

/// Puts a phone together from its advertisement and scan response, which
/// arrive as separate reports.
#[derive(Default)]
pub struct Sightings {
    partial: HashMap<u64, Partial>,
}

/// How long half of a phone's announcement is kept waiting for the rest.
const PARTIAL_MEMORY: Duration = Duration::from_secs(20);

impl Sightings {
    /// A report from `address`; the phone's advertisement once both halves
    /// are known.
    pub fn heard(&mut self, address: u64, heard: Heard, now: Instant) -> Option<Advert> {
        self.partial
            .retain(|_, p| now.duration_since(p.heard) < PARTIAL_MEMORY);
        if !heard.mta && heard.service_data.is_empty() {
            return None;
        }
        let partial = self.partial.entry(address).or_insert_with(|| Partial {
            mta: false,
            entries: HashMap::new(),
            heard: now,
        });
        partial.mta |= heard.mta;
        partial.heard = now;
        for (uuid, data) in heard.service_data {
            partial.entries.insert(uuid, data);
        }
        if !partial.mta {
            return None;
        }
        Advert::parse(
            partial
                .entries
                .iter()
                .map(|(u, d)| (u.as_str(), d.as_slice())),
        )
    }
}

/// Bluetooth addresses as handles: twelve hex digits.
pub fn handle_of(address: u64) -> String {
    format!("{address:012x}")
}

pub fn address_of(handle: &str) -> Option<u64> {
    (handle.len() == 12)
        .then(|| u64::from_str_radix(handle, 16).ok())
        .flatten()
}

/// Puts long writes to the P2P characteristic back together, per client.
/// A write is complete once the bytes so far are one JSON value.
#[derive(Default)]
pub struct Reassembly {
    buffers: HashMap<String, Vec<u8>>,
}

/// A write that cannot be part of one value (wrong offset, too long).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadWrite;

/// More than any P2P message needs.
const MAX_WRITE: usize = 4096;

impl Reassembly {
    /// Bytes written at `offset` by `client`; the whole value once complete,
    /// `Err` if the write cannot belong to one.
    pub fn write(
        &mut self,
        client: &str,
        offset: usize,
        bytes: &[u8],
    ) -> Result<Option<Vec<u8>>, BadWrite> {
        let buffer = self.buffers.entry(client.to_owned()).or_default();
        if offset == 0 {
            buffer.clear();
        }
        if offset != buffer.len() || buffer.len() + bytes.len() > MAX_WRITE {
            self.buffers.remove(client);
            return Err(BadWrite);
        }
        buffer.extend_from_slice(bytes);
        if serde_json::from_slice::<serde_json::Value>(buffer).is_ok() {
            return Ok(self.buffers.remove(client));
        }
        Ok(None)
    }

    pub fn gone(&mut self, client: &str) {
        self.buffers.remove(client);
    }
}

/// The group owner on the network where we got `address`: Android puts
/// itself at `.1` (normally `192.168.49.1`).
pub fn owner_for(address: Ipv4Addr) -> Ipv4Addr {
    let [a, b, c, _] = address.octets();
    Ipv4Addr::new(a, b, c, 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advert() -> Advert {
        Advert {
            sender_id: "1a2b".into(),
            name: "小米的电脑".into(),
            brand: None,
            supports_5ghz: false,
        }
    }

    #[test]
    fn uuids() {
        assert_eq!(uuid16(wire::FLAGS_DATA_UUID), Some(0x01ff));
        assert_eq!(uuid16(wire::NAME_DATA_UUID), Some(0xffff));
        assert_eq!(uuid16(wire::ADV_SERVICE_UUID), None);
        assert_eq!(
            uuid_string(uuid128(wire::ADV_SERVICE_UUID).unwrap()),
            wire::ADV_SERVICE_UUID
        );
    }

    #[test]
    fn sections_read_back_like_android_lays_them_out() {
        let sections = advert_sections(&advert());
        // Service UUID and flags fit the 31-byte packet with the 3-byte flags field.
        assert_eq!(packet_len(&sections[..2]) + 3, 31);
        assert_eq!(packet_len(&sections[2..]), 31);
        let mut sightings = Sightings::default();
        let now = Instant::now();
        // The advertisement alone is not enough, the scan response completes it.
        assert_eq!(sightings.heard(7, read_sections(&sections[..2]), now), None);
        let found = sightings
            .heard(7, read_sections(&sections[2..]), now)
            .unwrap();
        assert_eq!(found, advert());
        // Another device's scan response does not complete it.
        assert_eq!(sightings.heard(8, read_sections(&sections[2..]), now), None);
    }

    #[test]
    fn service_data_forms() {
        let heard = read_sections(&[
            (AD_SERVICE_DATA_32, vec![0x31, 0x33, 0, 0, 9]),
            (
                AD_SERVICE_DATA_128,
                [&0x1234u128.to_le_bytes()[..], &[1, 2]].concat(),
            ),
            (0xff, vec![1, 2, 3]),
        ]);
        assert!(!heard.mta);
        assert_eq!(
            heard.service_data[0].0,
            "00003331-0000-1000-8000-00805f9b34fb"
        );
        assert_eq!(
            heard.service_data[1],
            ("00000000-0000-0000-0000-000000001234".into(), vec![1, 2])
        );
    }

    #[test]
    fn long_writes() {
        let mut r = Reassembly::default();
        let json = br#"{"ssid":"DIRECT-ab","psk":"x","mac":"02:00:00:00:00:00","port":1}"#;
        assert_eq!(r.write("a", 0, &json[..20]), Ok(None));
        assert_eq!(r.write("b", 0, &json[..10]), Ok(None));
        assert_eq!(r.write("a", 20, &json[20..]), Ok(Some(json.to_vec())));
        assert_eq!(r.write("b", 3, b"x"), Err(BadWrite));
        assert_eq!(r.write("c", 0, json), Ok(Some(json.to_vec())));
    }

    #[test]
    fn handles_and_owner() {
        assert_eq!(address_of(&handle_of(0xa1b2c3d4e5f6)), Some(0xa1b2c3d4e5f6));
        assert_eq!(address_of("zz"), None);
        assert_eq!(
            owner_for(Ipv4Addr::new(192, 168, 49, 23)),
            Ipv4Addr::new(192, 168, 49, 1)
        );
    }
}
