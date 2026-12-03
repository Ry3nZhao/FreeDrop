//! Introduction: asking a device how it can be reached.
//!
//! A device found through a backend that cannot tell network addresses
//! (Bluetooth LE) is asked for them over that backend's side channel, see
//! [`crate::backend::Introducer`]. This module defines the two messages. They
//! are small binary records rather than the framed messages of
//! [`crate::proto`] because they have to fit a single GATT attribute value.
//!
//! ```text
//! request   = version(1) || field*
//! response  = version(1) || status(1) || field*
//! field     = type(1) || length(1) || value(length)
//! ```
//!
//! Fields of an unknown type are skipped, so new ones can be added without a
//! new version. A message with another version is rejected as a whole.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use crate::backend::MAX_INTRODUCTION_LEN;
use crate::{Error, Result};

/// Version of the message layout.
pub const VERSION: u8 = 1;

/// Most addresses taken from a response, per address family.
pub const MAX_ADDRS: usize = 8;

const STATUS_OK: u8 = 0;
const STATUS_REFUSED: u8 = 1;

/// Request field: the knock, see [`crate::beacon::make_knock`].
const FIELD_KNOCK: u8 = 1;
/// Request field: the asker wants a direct link, see [`LinkOffer`].
const FIELD_LINK_OFFER: u8 = 2;
/// Response field: IPv4 address (4 bytes) and UDP port (2 bytes, big endian)
/// of a QUIC endpoint. May repeat, best first.
const FIELD_QUIC_V4: u8 = 1;
/// Response field: sealed credentials of a direct link ([`crate::link`]).
const FIELD_LINK_READY: u8 = 2;
/// Response field: the link is being set up; ask again after this many
/// milliseconds (2 bytes, big endian).
const FIELD_LINK_PENDING: u8 = 3;
/// Response field: IPv6 address (16 bytes) and UDP port (2 bytes, big
/// endian) of a QUIC endpoint. May repeat, best first. Link-local addresses
/// go without their scope, which only means something on the sender.
const FIELD_QUIC_V6: u8 = 4;

const LINK_CAN_JOIN: u8 = 1;
const LINK_CAN_HOST: u8 = 2;

/// "We share no network; can we make one?" Sent by a device that found no
/// common network in a plain introduction (S2b-2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkOffer {
    /// The asker can join a network the asked device hosts.
    pub can_join: bool,
    /// The asker could host one itself.
    pub can_host: bool,
    /// One-off X25519 key the credentials are sealed to.
    pub key: [u8; crate::link::KEY_LEN],
}

/// The asked device's answer to a [`LinkOffer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkAnswer {
    /// The network is being set up; ask again after `retry_ms`.
    Pending { retry_ms: u16 },
    /// Sealed [`crate::link::LinkCredentials`].
    Ready(Vec<u8>),
}

/// "How can I reach you?"
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    /// Proof of group membership for devices in `mine` visibility. It is
    /// spent by this request; the connection that follows needs a new one.
    pub knock: Option<Vec<u8>>,
    /// Present when the asker wants a direct link.
    pub link: Option<LinkOffer>,
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Response {
    /// The device does not talk to the asker (same verdict as for a
    /// connection attempt).
    Refused,
    /// QUIC endpoints of the device on the networks it is connected to.
    /// Empty if it has no network at all.
    Reachable(Vec<SocketAddr>),
    /// Answer to a [`LinkOffer`]. A device that cannot set up a link
    /// answers [`Response::Reachable`] instead.
    Link(LinkAnswer),
}

fn put_field(out: &mut Vec<u8>, kind: u8, value: &[u8]) {
    debug_assert!(value.len() <= usize::from(u8::MAX));
    out.push(kind);
    out.push(value.len() as u8);
    out.extend_from_slice(value);
}

/// Iterate the fields of `bytes`; a truncated field ends the message.
pub(crate) fn fields(mut bytes: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&kind, rest) = bytes.split_first()?;
        let (&len, rest) = rest.split_first()?;
        let value = rest.get(..usize::from(len))?;
        bytes = &rest[usize::from(len)..];
        Some((kind, value))
    })
}

fn body(bytes: &[u8]) -> Result<&[u8]> {
    match bytes.split_first() {
        Some((&VERSION, rest)) if bytes.len() <= MAX_INTRODUCTION_LEN => Ok(rest),
        _ => Err(Error::Protocol("unusable introduction message".into())),
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = vec![VERSION];
        if let Some(knock) = &self.knock {
            put_field(&mut out, FIELD_KNOCK, knock);
        }
        if let Some(offer) = &self.link {
            let mut flags = 0;
            if offer.can_join {
                flags |= LINK_CAN_JOIN;
            }
            if offer.can_host {
                flags |= LINK_CAN_HOST;
            }
            let mut value = vec![flags];
            value.extend_from_slice(&offer.key);
            put_field(&mut out, FIELD_LINK_OFFER, &value);
        }
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let mut request = Request::default();
        for (kind, value) in fields(body(bytes)?) {
            match kind {
                FIELD_KNOCK => request.knock = Some(value.to_vec()),
                FIELD_LINK_OFFER => {
                    if let Some((&flags, key)) = value.split_first()
                        && let Ok(key) = key.try_into()
                    {
                        request.link = Some(LinkOffer {
                            can_join: flags & LINK_CAN_JOIN != 0,
                            can_host: flags & LINK_CAN_HOST != 0,
                            key,
                        });
                    }
                }
                _ => {}
            }
        }
        Ok(request)
    }
}

/// Whether we are willing to dial an address a device named for itself.
///
/// The response is not authenticated, so it must not be able to point us at
/// arbitrary hosts: only addresses that cannot lie beyond the local networks
/// are used.
pub(crate) fn is_local_scope(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let shared = ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64;
            ip.is_private() || ip.is_link_local() || ip.is_loopback() || shared
        }
        IpAddr::V6(ip) => ip.is_unique_local() || ip.is_unicast_link_local() || ip.is_loopback(),
    }
}

impl Response {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Response::Refused => vec![VERSION, STATUS_REFUSED],
            Response::Reachable(addrs) => {
                let mut out = vec![VERSION, STATUS_OK];
                let v4 = addrs.iter().filter_map(|addr| match addr {
                    SocketAddr::V4(v4) => Some(v4),
                    SocketAddr::V6(_) => None,
                });
                for addr in v4.take(MAX_ADDRS) {
                    let mut value = addr.ip().octets().to_vec();
                    value.extend_from_slice(&addr.port().to_be_bytes());
                    put_field(&mut out, FIELD_QUIC_V4, &value);
                }
                // After the IPv4 ones, which is all that devices from before
                // IPv6 support read. Only the ones a receiver would use.
                let v6 = addrs.iter().filter_map(|addr| match addr {
                    SocketAddr::V6(v6) if is_local_scope(IpAddr::V6(*v6.ip())) => Some(v6),
                    _ => None,
                });
                for addr in v6.take(MAX_ADDRS) {
                    let mut value = addr.ip().octets().to_vec();
                    value.extend_from_slice(&addr.port().to_be_bytes());
                    put_field(&mut out, FIELD_QUIC_V6, &value);
                }
                out
            }
            Response::Link(answer) => {
                let mut out = vec![VERSION, STATUS_OK];
                match answer {
                    LinkAnswer::Pending { retry_ms } => {
                        put_field(&mut out, FIELD_LINK_PENDING, &retry_ms.to_be_bytes())
                    }
                    LinkAnswer::Ready(sealed) => put_field(&mut out, FIELD_LINK_READY, sealed),
                }
                out
            }
        }
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let Some((&status, rest)) = body(bytes)?.split_first() else {
            return Err(Error::Protocol(
                "introduction response without status".into(),
            ));
        };
        if status != STATUS_OK {
            return Ok(Response::Refused);
        }
        let mut addrs: Vec<SocketAddr> = Vec::new();
        for (kind, value) in fields(rest) {
            match (kind, value) {
                (FIELD_LINK_READY, _) => {
                    return Ok(Response::Link(LinkAnswer::Ready(value.to_vec())));
                }
                (FIELD_LINK_PENDING, &[hi, lo]) => {
                    return Ok(Response::Link(LinkAnswer::Pending {
                        retry_ms: u16::from_be_bytes([hi, lo]),
                    }));
                }
                _ => {}
            }
            let (ip, port) = match (kind, value) {
                (FIELD_QUIC_V4, &[a, b, c, d, hi, lo]) => {
                    (IpAddr::V4(Ipv4Addr::new(a, b, c, d)), [hi, lo])
                }
                (FIELD_QUIC_V6, value) if value.len() == 18 => {
                    let mut ip = [0u8; 16];
                    ip.copy_from_slice(&value[..16]);
                    (IpAddr::V6(Ipv6Addr::from(ip)), [value[16], value[17]])
                }
                _ => continue,
            };
            let addr = SocketAddr::new(ip, u16::from_be_bytes(port));
            let same_family = addrs.iter().filter(|a| a.is_ipv4() == addr.is_ipv4());
            if is_local_scope(ip)
                && addr.port() != 0
                && !addrs.contains(&addr)
                && same_family.count() < MAX_ADDRS
            {
                addrs.push(addr);
            }
        }
        Ok(Response::Reachable(addrs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn request_round_trip() {
        for request in [
            Request::default(),
            Request {
                knock: Some(vec![7; 24]),
                link: None,
            },
            Request {
                knock: None,
                link: Some(LinkOffer {
                    can_join: true,
                    can_host: false,
                    key: [9; 32],
                }),
            },
        ] {
            assert_eq!(Request::decode(&request.encode()).unwrap(), request);
        }
    }

    #[test]
    fn response_round_trip() {
        let reachable =
            Response::Reachable(vec![addr("192.168.1.20:47001"), addr("10.0.0.3:5000")]);
        assert_eq!(Response::decode(&reachable.encode()).unwrap(), reachable);
        assert_eq!(
            Response::decode(&Response::Refused.encode()).unwrap(),
            Response::Refused
        );
        let nowhere = Response::Reachable(Vec::new());
        assert_eq!(Response::decode(&nowhere.encode()).unwrap(), nowhere);
        for answer in [
            LinkAnswer::Pending { retry_ms: 750 },
            LinkAnswer::Ready(vec![3; 171]),
        ] {
            let link = Response::Link(answer);
            assert_eq!(Response::decode(&link.encode()).unwrap(), link);
        }
    }

    #[test]
    fn unknown_fields_are_skipped_and_truncation_ends_the_message() {
        let mut bytes = vec![VERSION, 0, 200, 3, 1, 2, 3];
        bytes.extend_from_slice(&[FIELD_QUIC_V4, 6, 192, 168, 0, 9, 0x12, 0x34]);
        bytes.extend_from_slice(&[FIELD_QUIC_V4, 6, 192, 168]);
        assert_eq!(
            Response::decode(&bytes).unwrap(),
            Response::Reachable(vec![addr("192.168.0.9:4660")])
        );
        let request = [VERSION, 99, 1, 0, FIELD_KNOCK, 2, 5, 6];
        assert_eq!(
            Request::decode(&request).unwrap().knock.as_deref(),
            Some(&[5u8, 6][..])
        );
    }

    #[test]
    fn other_versions_and_oversized_messages_are_rejected() {
        assert!(Request::decode(&[]).is_err());
        assert!(Request::decode(&[VERSION + 1]).is_err());
        assert!(Response::decode(&[VERSION]).is_err());
        assert!(Request::decode(&vec![VERSION; MAX_INTRODUCTION_LEN + 1]).is_err());
    }

    #[test]
    fn addresses_beyond_the_local_networks_are_dropped() {
        let response = Response::Reachable(vec![
            addr("8.8.8.8:53"),
            addr("192.168.1.2:0"),
            addr("100.64.1.1:9"),
            addr("169.254.3.4:9"),
            addr("172.16.5.6:9"),
            addr("172.16.5.6:9"),
        ]);
        assert_eq!(
            Response::decode(&response.encode()).unwrap(),
            Response::Reachable(vec![
                addr("100.64.1.1:9"),
                addr("169.254.3.4:9"),
                addr("172.16.5.6:9"),
            ])
        );
    }

    #[test]
    fn at_most_max_addrs_are_used() {
        let many: Vec<SocketAddr> = (0..20u8)
            .flat_map(|n| {
                [
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)), 1),
                    SocketAddr::new(
                        IpAddr::V6(Ipv6Addr::new(0xfd00, 0, 0, 0, 0, 0, 0, n.into())),
                        1,
                    ),
                ]
            })
            .collect();
        let encoded = Response::Reachable(many).encode();
        assert!(encoded.len() <= MAX_INTRODUCTION_LEN);
        let Response::Reachable(addrs) = Response::decode(&encoded).unwrap() else {
            panic!("refused");
        };
        assert_eq!(
            addrs.iter().filter(|addr| addr.is_ipv4()).count(),
            MAX_ADDRS
        );
        assert_eq!(
            addrs.iter().filter(|addr| addr.is_ipv6()).count(),
            MAX_ADDRS
        );
    }

    #[test]
    fn ipv6_endpoints_round_trip_and_stay_local() {
        let response = Response::Reachable(vec![
            addr("[fe80::1:2%7]:47001"),
            addr("192.168.1.20:47001"),
            addr("[2001:db8::1]:47001"),
            addr("[fd12:3456::9]:47001"),
            addr("[::1]:47001"),
        ]);
        // IPv4 first; the scope stays behind, global addresses are dropped.
        assert_eq!(
            Response::decode(&response.encode()).unwrap(),
            Response::Reachable(vec![
                addr("192.168.1.20:47001"),
                addr("[fe80::1:2]:47001"),
                addr("[fd12:3456::9]:47001"),
                addr("[::1]:47001"),
            ])
        );
    }

    #[test]
    fn readers_without_ipv6_still_find_the_ipv4_endpoints() {
        let bytes = Response::Reachable(vec![addr("[fd00::1]:9"), addr("10.1.2.3:9")]).encode();
        // How a reader that only knows field 1 sees the message.
        let v4: Vec<&[u8]> = fields(&bytes[2..])
            .filter(|&(kind, _)| kind == FIELD_QUIC_V4)
            .map(|(_, value)| value)
            .collect();
        assert_eq!(v4, [&[10u8, 1, 2, 3, 0, 9][..]]);
        // A malformed IPv6 field is skipped like an unknown one.
        let mut bytes = vec![VERSION, 0, FIELD_QUIC_V6, 4, 1, 2, 3, 4];
        bytes.extend_from_slice(&[FIELD_QUIC_V4, 6, 10, 0, 0, 1, 0, 9]);
        assert_eq!(
            Response::decode(&bytes).unwrap(),
            Response::Reachable(vec![addr("10.0.0.1:9")])
        );
    }
}
