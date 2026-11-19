//! mDNS / DNS-SD discovery.
//!
//! Service type: `_freedrop._udp.local.`
//!
//! TXT record keys (all optional except `v`):
//!
//! | key  | meaning                                                         |
//! |------|-----------------------------------------------------------------|
//! | `v`  | highest protocol version spoken                                 |
//! | `id` | device ID (only when visible to everyone)                       |
//! | `n`  | device name (only when visible to everyone)                     |
//! | `k`  | device kind: `windows`, `linux`, `android`                      |
//! | `b`  | base32 beacon (only when visible to paired devices)             |
//! | `p`  | `1` while the device shows a pairing code                       |
//!
//! The service instance name and the host name are random and are replaced
//! whenever the announcement changes, so they do not identify the device.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_core::backend::{
    AdIdentity, Announcement, Discovery, DiscoveryEvent, PeerAddr, Sighting,
};
use freedrop_core::{DeviceId, DeviceKind, Error, Result};
use mdns_sd::{IfKind, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// DNS-SD service type of FreeDrop.
pub const SERVICE_TYPE: &str = "_freedrop._udp.local.";

const KEY_PREFIX: &str = "mdns:";

#[derive(Default)]
struct State {
    /// Full name of the currently registered service instance.
    registered: Option<String>,
    /// Every instance name we ever registered (lower case), to filter our own
    /// announcements out of browse results.
    own: HashSet<String>,
    last: Option<Announcement>,
}

/// mDNS implementation of [`Discovery`].
pub struct MdnsDiscovery {
    daemon: ServiceDaemon,
    state: Arc<Mutex<State>>,
}

impl MdnsDiscovery {
    /// Start the mDNS responder on all non-loopback IPv4 interfaces.
    pub fn new() -> Result<Self> {
        let daemon = ServiceDaemon::new().map_err(discovery_error)?;
        // The QUIC transport is IPv4 for now, so IPv6 records would only
        // advertise unreachable addresses.
        daemon
            .disable_interface(IfKind::IPv6)
            .map_err(discovery_error)?;
        daemon
            .disable_interface(IfKind::LoopbackV4)
            .map_err(discovery_error)?;
        Ok(MdnsDiscovery {
            daemon,
            state: Arc::default(),
        })
    }
}

fn discovery_error(err: impl std::fmt::Display) -> Error {
    Error::Discovery(err.to_string())
}

fn random_label() -> String {
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).expect("operating system RNG is unavailable");
    data_encoding::BASE32_NOPAD
        .encode(&raw)
        .to_ascii_lowercase()
}

/// TXT properties for an announcement.
fn txt_properties(announcement: &Announcement) -> Vec<(&'static str, String)> {
    let mut props = vec![("v", announcement.proto.to_string())];
    match &announcement.identity {
        AdIdentity::Public { id, name, kind } => {
            props.push(("id", id.to_string()));
            props.push(("n", name.clone()));
            props.push(("k", kind.as_str().to_string()));
        }
        AdIdentity::Private { beacon } => {
            props.push((
                "b",
                data_encoding::BASE32_NOPAD
                    .encode(beacon)
                    .to_ascii_lowercase(),
            ));
        }
        AdIdentity::Anonymous => {}
    }
    if announcement.pairing {
        props.push(("p", "1".to_string()));
    }
    props
}

/// Interpret the TXT properties of a resolved service.
fn parse_identity(get: impl Fn(&str) -> Option<String>) -> (AdIdentity, bool, u16) {
    let proto = get("v").and_then(|v| v.parse().ok()).unwrap_or(0);
    let pairing = get("p").as_deref() == Some("1");
    let identity = if let Some(id) = get("id").and_then(|id| id.parse::<DeviceId>().ok()) {
        AdIdentity::Public {
            id,
            name: get("n").unwrap_or_default(),
            kind: get("k").map_or(DeviceKind::Unknown, |k| DeviceKind::parse(&k)),
        }
    } else if let Some(beacon) = get("b").and_then(|b| {
        data_encoding::BASE32_NOPAD
            .decode(b.to_ascii_uppercase().as_bytes())
            .ok()
    }) {
        AdIdentity::Private { beacon }
    } else {
        AdIdentity::Anonymous
    };
    (identity, pairing, proto)
}

fn sighting_from(service: &ResolvedService) -> Option<Sighting> {
    let (identity, pairing, proto) = parse_identity(|key| {
        service
            .txt_properties
            .get_property_val_str(key)
            .map(str::to_string)
    });
    if proto == 0 {
        return None;
    }
    let addrs: Vec<PeerAddr> = service
        .addresses
        .iter()
        .filter_map(|address| match address {
            ScopedIp::V4(v4) => Some(PeerAddr::Quic(SocketAddr::new(
                IpAddr::V4(*v4.addr()),
                service.port,
            ))),
            _ => None,
        })
        .collect();
    if addrs.is_empty() {
        return None;
    }
    Some(Sighting {
        key: format!("{KEY_PREFIX}{}", service.fullname),
        identity,
        pairing,
        proto,
        addrs,
    })
}

#[async_trait]
impl Discovery for MdnsDiscovery {
    fn name(&self) -> &'static str {
        "mdns"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        let receiver = self.daemon.browse(SERVICE_TYPE).map_err(discovery_error)?;
        let state = self.state.clone();
        tokio::spawn(async move {
            while let Ok(event) = receiver.recv_async().await {
                let event = match event {
                    ServiceEvent::ServiceResolved(service) => {
                        let own = state.lock().is_ok_and(|state| {
                            state.own.contains(&service.fullname.to_lowercase())
                        });
                        if own {
                            continue;
                        }
                        match sighting_from(&service) {
                            Some(sighting) => DiscoveryEvent::Found(sighting),
                            None => continue,
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        DiscoveryEvent::Lost(format!("{KEY_PREFIX}{fullname}"))
                    }
                    _ => continue,
                };
                if events.send(event).await.is_err() {
                    break;
                }
            }
            debug!("mDNS browse loop ended");
        });
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let previous = {
            let mut state = self.state.lock().map_err(discovery_error)?;
            if state.last == announcement {
                return Ok(());
            }
            state.last = announcement.clone();
            state.registered.take()
        };

        if let Some(announcement) = &announcement {
            let port = announcement
                .endpoints
                .iter()
                .find_map(|endpoint| match endpoint {
                    PeerAddr::Quic(addr) => Some(addr.port()),
                    _ => None,
                })
                .ok_or_else(|| Error::Discovery("no endpoint that mDNS can announce".into()))?;
            let instance = random_label();
            let host = format!("fd-{instance}.local.");
            let props = txt_properties(announcement);
            let info = ServiceInfo::new(SERVICE_TYPE, &instance, &host, (), port, &props[..])
                .map_err(discovery_error)?
                .enable_addr_auto();
            let fullname = info.get_fullname().to_string();
            {
                let mut state = self.state.lock().map_err(discovery_error)?;
                state.own.insert(fullname.to_lowercase());
                state.registered = Some(fullname);
            }
            self.daemon.register(info).map_err(discovery_error)?;
        }

        // Withdraw the old instance after the new one is out, so observers
        // never see the device vanish in between.
        if let Some(previous) = previous
            && let Err(err) = self.daemon.unregister(&previous)
        {
            warn!("cannot withdraw mDNS announcement: {err}");
        }
        Ok(())
    }

    async fn suspect(&self, key: &str) {
        if let Some(fullname) = key.strip_prefix(KEY_PREFIX) {
            // Re-queries the instance and reports it removed if nobody answers.
            let _ = self
                .daemon
                .verify(fullname.to_string(), Duration::from_secs(3));
        }
    }

    async fn shutdown(&self) {
        let registered = self.state.lock().ok().and_then(|mut state| {
            state.last = None;
            state.registered.take()
        });
        if let Some(fullname) = registered
            && let Ok(done) = self.daemon.unregister(&fullname)
        {
            // Give the goodbye packet a moment to leave.
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
        if let Ok(done) = self.daemon.shutdown() {
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn roundtrip(announcement: &Announcement) -> (AdIdentity, bool, u16) {
        let props: HashMap<String, String> = txt_properties(announcement)
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        parse_identity(|key| props.get(key).cloned())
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
    fn public_announcement_roundtrips() {
        let identity = AdIdentity::Public {
            id: DeviceId::from_public_key(&[3; 32]),
            name: "Wohnzimmer 客厅".into(),
            kind: DeviceKind::Android,
        };
        let (parsed, pairing, proto) = roundtrip(&announcement(identity.clone(), false));
        assert_eq!(parsed, identity);
        assert!(!pairing);
        assert_eq!(proto, 1);
    }

    #[test]
    fn private_announcement_reveals_no_identity() {
        let beacon = vec![7u8; 24];
        let ad = announcement(
            AdIdentity::Private {
                beacon: beacon.clone(),
            },
            true,
        );
        let keys: Vec<&str> = txt_properties(&ad).iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["v", "b", "p"]);
        let (parsed, pairing, _) = roundtrip(&ad);
        assert_eq!(parsed, AdIdentity::Private { beacon });
        assert!(pairing);
    }

    #[test]
    fn anonymous_pairing_announcement() {
        let ad = announcement(AdIdentity::Anonymous, true);
        let keys: Vec<&str> = txt_properties(&ad).iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["v", "p"]);
        assert_eq!(roundtrip(&ad), (AdIdentity::Anonymous, true, 1));
    }

    #[test]
    fn garbage_txt_is_tolerated() {
        let props: HashMap<&str, &str> = HashMap::from([
            ("v", "1"),
            ("id", "not an id"),
            ("b", "!!!"),
            ("k", "fridge"),
        ]);
        let (identity, pairing, proto) =
            parse_identity(|key| props.get(key).map(|v| v.to_string()));
        assert_eq!(identity, AdIdentity::Anonymous);
        assert!(!pairing);
        assert_eq!(proto, 1);
    }
}
