//! The FreeDrop Bluetooth LE advertisement.
//!
//! A legacy advertisement holds 31 bytes. The system spends 3 on the flags
//! field and the manufacturer specific data field costs 4 (length, type,
//! company ID), which leaves [`MAX_LEN`] = 24 bytes for the payload:
//!
//! ```text
//! byte 0      magic 0xFD
//! byte 1      bits 7-5 format version (1)
//!             bits 4-3 identity: 0 anonymous, 1 public, 2 private
//!             bit  2   the device currently shows a pairing code
//!             bits 1-0 reserved, sent as 0, ignored on receipt
//! byte 2      highest protocol version spoken (saturated at 255)
//! public:     device ID (20 bytes), device kind (1 byte)        -> 24 bytes
//! private:    short beacon: nonce (8 bytes), tag[0..12]         -> 23 bytes
//! anonymous:  nothing                                           ->  3 bytes
//! ```
//!
//! The device name does not fit; a public advertisement is shown under the
//! name remembered from an earlier contact until a connection supplies it.
//! Bytes after the fields above are ignored so that later versions can append.

use freedrop_core::backend::{AdIdentity, Announcement};
use freedrop_core::beacon::{Beacon, SHORT_BEACON_LEN};
use freedrop_core::{DeviceId, DeviceKind};

/// Bluetooth company identifier the payload is published under. `0xFFFF` is
/// the value the Bluetooth SIG reserves for testing; FreeDrop has no assigned
/// identifier yet, and [`MAGIC`] keeps it apart from other users of the value.
pub const COMPANY_ID: u16 = 0xFFFF;
/// First payload byte.
pub const MAGIC: u8 = 0xFD;
/// Advertisement format version written by this build.
pub const FORMAT: u8 = 1;
/// Largest payload that fits a legacy advertisement.
pub const MAX_LEN: usize = 24;

const HEADER_LEN: usize = 3;
const MODE_ANONYMOUS: u8 = 0;
const MODE_PUBLIC: u8 = 1;
const MODE_PRIVATE: u8 = 2;
const FLAG_PAIRING: u8 = 0b100;

/// Who the advertiser says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AdvertIdentity {
    Anonymous,
    Public { id: DeviceId, kind: DeviceKind },
    Private { beacon: [u8; SHORT_BEACON_LEN] },
}

/// Decoded advertisement payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Advert {
    pub identity: AdvertIdentity,
    pub pairing: bool,
    pub proto: u8,
}

fn kind_to_byte(kind: DeviceKind) -> u8 {
    match kind {
        DeviceKind::Windows => 1,
        DeviceKind::Linux => 2,
        DeviceKind::Android => 3,
        DeviceKind::MacOs => 4,
        DeviceKind::Ios => 5,
        _ => 0,
    }
}

fn kind_from_byte(byte: u8) -> DeviceKind {
    match byte {
        1 => DeviceKind::Windows,
        2 => DeviceKind::Linux,
        3 => DeviceKind::Android,
        4 => DeviceKind::MacOs,
        5 => DeviceKind::Ios,
        _ => DeviceKind::Unknown,
    }
}

impl Advert {
    /// What to put on air for `announcement`. `None` if it cannot be
    /// expressed (a private identity that is not a beacon).
    pub fn from_announcement(announcement: &Announcement) -> Option<Self> {
        let identity = match &announcement.identity {
            AdIdentity::Public { id, kind, .. } => AdvertIdentity::Public {
                id: *id,
                kind: *kind,
            },
            AdIdentity::Private { beacon } => AdvertIdentity::Private {
                beacon: Beacon::from_bytes(beacon)?.to_short_bytes(),
            },
            AdIdentity::Anonymous => AdvertIdentity::Anonymous,
        };
        Some(Advert {
            identity,
            pairing: announcement.pairing,
            proto: u8::try_from(announcement.proto).unwrap_or(u8::MAX),
        })
    }

    /// The identity in the form the node understands. A public identity has
    /// an empty name: the advertisement has no room for one.
    pub fn ad_identity(&self) -> AdIdentity {
        match self.identity {
            AdvertIdentity::Anonymous => AdIdentity::Anonymous,
            AdvertIdentity::Public { id, kind } => AdIdentity::Public {
                id,
                name: String::new(),
                kind,
            },
            AdvertIdentity::Private { beacon } => AdIdentity::Private {
                beacon: beacon.to_vec(),
            },
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mode = match self.identity {
            AdvertIdentity::Anonymous => MODE_ANONYMOUS,
            AdvertIdentity::Public { .. } => MODE_PUBLIC,
            AdvertIdentity::Private { .. } => MODE_PRIVATE,
        };
        let mut flags = (FORMAT << 5) | (mode << 3);
        if self.pairing {
            flags |= FLAG_PAIRING;
        }
        let mut out = Vec::with_capacity(MAX_LEN);
        out.extend_from_slice(&[MAGIC, flags, self.proto]);
        match &self.identity {
            AdvertIdentity::Anonymous => {}
            AdvertIdentity::Public { id, kind } => {
                out.extend_from_slice(id.as_bytes());
                out.push(kind_to_byte(*kind));
            }
            AdvertIdentity::Private { beacon } => out.extend_from_slice(beacon),
        }
        debug_assert!(out.len() <= MAX_LEN);
        out
    }

    /// Parse a payload. Anything that is not a FreeDrop advertisement of a
    /// format this build understands yields `None`.
    pub fn decode(payload: &[u8]) -> Option<Self> {
        let (&[magic, flags, proto], rest) = payload.split_first_chunk::<HEADER_LEN>()?;
        if magic != MAGIC || flags >> 5 != FORMAT || proto == 0 {
            return None;
        }
        let identity = match (flags >> 3) & 0b11 {
            MODE_ANONYMOUS => AdvertIdentity::Anonymous,
            MODE_PUBLIC => {
                let (id, rest) = rest.split_first_chunk::<{ DeviceId::LEN }>()?;
                AdvertIdentity::Public {
                    id: DeviceId::from_bytes(*id),
                    kind: kind_from_byte(*rest.first()?),
                }
            }
            MODE_PRIVATE => AdvertIdentity::Private {
                beacon: *rest.first_chunk::<SHORT_BEACON_LEN>()?,
            },
            _ => return None,
        };
        Some(Advert {
            identity,
            pairing: flags & FLAG_PAIRING != 0,
            proto,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> DeviceId {
        DeviceId::from_public_key(&[n; 32])
    }

    fn announcement(identity: AdIdentity, pairing: bool) -> Announcement {
        Announcement {
            identity,
            pairing,
            proto: 1,
            endpoints: vec![],
        }
    }

    #[test]
    fn public_fills_the_advertisement_exactly() {
        let advert = Advert::from_announcement(&announcement(
            AdIdentity::Public {
                id: id(1),
                name: "a name that would never fit".into(),
                kind: DeviceKind::Android,
            },
            true,
        ))
        .unwrap();
        let bytes = advert.encode();
        assert_eq!(bytes.len(), MAX_LEN);
        assert_eq!(Advert::decode(&bytes), Some(advert));
        assert_eq!(
            advert.ad_identity(),
            AdIdentity::Public {
                id: id(1),
                name: String::new(),
                kind: DeviceKind::Android,
            }
        );
        assert!(advert.pairing);
    }

    #[test]
    fn private_carries_a_beacon_the_core_recognises() {
        let secret = [7u8; 32];
        let beacon = Beacon::new(&secret, &id(2));
        let advert = Advert::from_announcement(&announcement(
            AdIdentity::Private {
                beacon: beacon.to_bytes().to_vec(),
            },
            false,
        ))
        .unwrap();
        let bytes = advert.encode();
        assert_eq!(bytes.len(), 23);
        let AdIdentity::Private { beacon: received } =
            Advert::decode(&bytes).unwrap().ad_identity()
        else {
            panic!("identity changed kind");
        };
        let received = Beacon::from_bytes(&received).unwrap();
        assert_eq!(received.nonce, beacon.nonce);
        assert!(received.matches(&secret, &id(2)));
        assert!(!received.matches(&secret, &id(3)));
    }

    #[test]
    fn private_reveals_nothing_stable() {
        let secret = [7u8; 32];
        let encode = || {
            Advert::from_announcement(&announcement(
                AdIdentity::Private {
                    beacon: Beacon::new(&secret, &id(2)).to_bytes().to_vec(),
                },
                false,
            ))
            .unwrap()
            .encode()
        };
        let (a, b) = (encode(), encode());
        assert_eq!(a[..HEADER_LEN], b[..HEADER_LEN]);
        assert_ne!(a[HEADER_LEN..], b[HEADER_LEN..]);
    }

    #[test]
    fn anonymous_pairing() {
        let advert = Advert::from_announcement(&announcement(AdIdentity::Anonymous, true)).unwrap();
        let bytes = advert.encode();
        assert_eq!(bytes.len(), HEADER_LEN);
        assert_eq!(Advert::decode(&bytes), Some(advert));
    }

    #[test]
    fn a_malformed_private_identity_is_not_announced() {
        let ad = announcement(AdIdentity::Private { beacon: vec![1; 5] }, false);
        assert_eq!(Advert::from_announcement(&ad), None);
    }

    #[test]
    fn trailing_bytes_and_reserved_bits_are_ignored() {
        let advert = Advert {
            identity: AdvertIdentity::Anonymous,
            pairing: false,
            proto: 3,
        };
        let mut bytes = advert.encode();
        bytes[1] |= 0b11;
        bytes.extend_from_slice(&[9, 9]);
        assert_eq!(Advert::decode(&bytes), Some(advert));
    }

    #[test]
    fn foreign_and_truncated_payloads_are_rejected() {
        let public = Advert {
            identity: AdvertIdentity::Public {
                id: id(1),
                kind: DeviceKind::Linux,
            },
            pairing: false,
            proto: 1,
        }
        .encode();
        for len in 0..public.len() {
            assert_eq!(Advert::decode(&public[..len]), None, "length {len}");
        }
        let mut other_magic = public.clone();
        other_magic[0] = 0x4C;
        assert_eq!(Advert::decode(&other_magic), None);
        let mut future_format = public.clone();
        future_format[1] = (2 << 5) | (future_format[1] & 0b1_1111);
        assert_eq!(Advert::decode(&future_format), None);
        let mut unknown_mode = public.clone();
        unknown_mode[1] |= 0b1_1000;
        assert_eq!(Advert::decode(&unknown_mode), None);
        let mut no_proto = public;
        no_proto[2] = 0;
        assert_eq!(Advert::decode(&no_proto), None);
    }

    #[test]
    fn proto_saturates() {
        let mut ad = announcement(AdIdentity::Anonymous, false);
        ad.proto = 700;
        assert_eq!(Advert::from_announcement(&ad).unwrap().proto, 255);
    }
}
