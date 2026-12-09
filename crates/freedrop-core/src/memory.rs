//! In-process discovery backend.
//!
//! All [`MemoryDiscovery`] instances created from one [`MemoryHub`] see each
//! other's announcements immediately. Useful for tests and for embedding
//! several nodes in one process; it also serves as the smallest possible
//! example of a [`Discovery`] implementation.
//!
//! A hub made with [`MemoryHub::without_addresses`] behaves like Bluetooth
//! LE: sightings carry no network address, only `memory:<participant>`, and
//! the [`MemoryIntroducer`] of [`MemoryDiscovery::introducer`] is needed to
//! ask a participant for its endpoints.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::backend::{
    Announcement, Discovery, DiscoveryEvent, Introducer, IntroductionHandler, PeerAddr, Sighting,
};
use crate::{Error, Result};

/// Transport name of the addresses a hub without addresses reports.
const TRANSPORT: &str = "memory";

#[derive(Default)]
struct HubState {
    next_id: u64,
    /// Announcement serial per participant, so replaced announcements get a
    /// new sighting key like real backends do.
    announcements: HashMap<u64, (u64, Announcement)>,
    listeners: HashMap<u64, mpsc::Sender<DiscoveryEvent>>,
    /// Report `memory:<participant>` instead of the announced endpoints.
    without_addresses: bool,
    handlers: HashMap<u64, Arc<dyn IntroductionHandler>>,
    /// Requests carried by the introducers, for tests to inspect.
    introductions: u64,
    tap: Option<Arc<dyn IntroductionTap>>,
    proto: Option<u16>,
}

/// Something sitting on the side channel between the asking and the asked
/// device (for tests: an attacker in the middle). It sees each request and
/// decides what the asker gets back; `forward` delivers any bytes to the
/// device that was asked and returns its answer.
pub trait IntroductionTap: Send + Sync {
    fn relay(&self, request: &[u8], forward: &dyn Fn(&[u8]) -> Vec<u8>) -> Vec<u8>;
}

/// Shared medium connecting [`MemoryDiscovery`] instances.
#[derive(Clone, Default)]
pub struct MemoryHub {
    state: Arc<Mutex<HubState>>,
}

impl MemoryHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// A hub whose sightings carry no network address.
    pub fn without_addresses() -> Self {
        let hub = Self::default();
        hub.state.lock().unwrap().without_addresses = true;
        hub
    }

    /// How many introduction requests were carried so far.
    pub fn introductions(&self) -> u64 {
        self.state.lock().unwrap().introductions
    }

    /// Route every introduction through `tap` from now on.
    pub fn tap(&self, tap: Arc<dyn IntroductionTap>) {
        self.state.lock().unwrap().tap = Some(tap);
    }

    /// Report every device as announcing this protocol version, as if they
    /// all were older (or newer) builds.
    pub fn announce_proto(&self, proto: u16) {
        self.state.lock().unwrap().proto = Some(proto);
    }
    /// Create a participant.
    pub fn discovery(&self) -> MemoryDiscovery {
        let mut state = self.state.lock().unwrap();
        state.next_id += 1;
        MemoryDiscovery {
            hub: self.clone(),
            id: state.next_id,
        }
    }
}

/// One participant of a [`MemoryHub`].
pub struct MemoryDiscovery {
    hub: MemoryHub,
    id: u64,
}

fn key(participant: u64, serial: u64) -> String {
    format!("memory:{participant}:{serial}")
}

fn sighting(
    participant: u64,
    serial: u64,
    announcement: &Announcement,
    without_addresses: bool,
    proto: Option<u16>,
) -> Sighting {
    let addrs = if without_addresses {
        vec![PeerAddr::Other {
            transport: TRANSPORT.into(),
            address: participant.to_string(),
        }]
    } else {
        announcement
            .endpoints
            .iter()
            .map(|endpoint| match endpoint {
                // Everything lives on this machine.
                PeerAddr::Quic(addr) if addr.ip().is_unspecified() => {
                    let loopback = match addr {
                        SocketAddr::V4(_) => IpAddr::V4(Ipv4Addr::LOCALHOST),
                        SocketAddr::V6(_) => IpAddr::V6(Ipv6Addr::LOCALHOST),
                    };
                    PeerAddr::Quic(SocketAddr::new(loopback, addr.port()))
                }
                other => other.clone(),
            })
            .collect()
    };
    Sighting {
        key: key(participant, serial),
        identity: announcement.identity.clone(),
        pairing: announcement.pairing,
        proto: proto.unwrap_or(announcement.proto),
        addrs,
    }
}

impl MemoryDiscovery {
    /// The side channel to the other participants of the hub.
    pub fn introducer(&self) -> MemoryIntroducer {
        MemoryIntroducer {
            hub: self.hub.clone(),
            id: self.id,
        }
    }
}

/// Carries introduction requests between the participants of a
/// [`MemoryHub`].
pub struct MemoryIntroducer {
    hub: MemoryHub,
    id: u64,
}

#[async_trait]
impl Introducer for MemoryIntroducer {
    fn name(&self) -> &'static str {
        TRANSPORT
    }

    fn supports(&self, addr: &PeerAddr) -> bool {
        matches!(addr, PeerAddr::Other { transport, .. } if transport == TRANSPORT)
    }

    fn set_handler(&self, handler: Arc<dyn IntroductionHandler>) {
        self.hub
            .state
            .lock()
            .unwrap()
            .handlers
            .insert(self.id, handler);
    }

    async fn ask(&self, addr: &PeerAddr, request: &[u8]) -> Result<Vec<u8>> {
        let (handler, tap) = {
            let mut state = self.hub.state.lock().unwrap();
            state.introductions += 1;
            let handler = match addr {
                PeerAddr::Other { address, .. } => address
                    .parse()
                    .ok()
                    .and_then(|participant: u64| state.handlers.get(&participant).cloned()),
                _ => None,
            };
            (handler, state.tap.clone())
        };
        match (handler, tap) {
            (Some(handler), Some(tap)) => Ok(tap.relay(request, &|bytes| handler.answer(bytes))),
            (Some(handler), None) => Ok(handler.answer(request)),
            (None, _) => Err(Error::Transport("no such participant".into())),
        }
    }

    async fn shutdown(&self) {
        self.hub.state.lock().unwrap().handlers.remove(&self.id);
    }
}

fn deliver(listeners: &[mpsc::Sender<DiscoveryEvent>], event: DiscoveryEvent) {
    for listener in listeners {
        // A full or closed queue only means the listener is going away.
        let _ = listener.try_send(event.clone());
    }
}

#[async_trait]
impl Discovery for MemoryDiscovery {
    fn name(&self) -> &'static str {
        "memory"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        let mut state = self.hub.state.lock().unwrap();
        for (participant, (serial, announcement)) in &state.announcements {
            if *participant != self.id {
                let _ = events.try_send(DiscoveryEvent::Found(sighting(
                    *participant,
                    *serial,
                    announcement,
                    state.without_addresses,
                    state.proto,
                )));
            }
        }
        state.listeners.insert(self.id, events);
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let mut state = self.hub.state.lock().unwrap();
        let others: Vec<_> = state
            .listeners
            .iter()
            .filter(|(participant, _)| **participant != self.id)
            .map(|(_, listener)| listener.clone())
            .collect();
        let previous = state.announcements.remove(&self.id);
        if let Some(announcement) = announcement {
            let serial = previous.as_ref().map_or(1, |(serial, _)| serial + 1);
            deliver(
                &others,
                DiscoveryEvent::Found(sighting(
                    self.id,
                    serial,
                    &announcement,
                    state.without_addresses,
                    state.proto,
                )),
            );
            state.announcements.insert(self.id, (serial, announcement));
        }
        if let Some((serial, _)) = previous {
            deliver(&others, DiscoveryEvent::Lost(key(self.id, serial)));
        }
        Ok(())
    }

    async fn shutdown(&self) {
        let _ = self.announce(None).await;
        self.hub.state.lock().unwrap().listeners.remove(&self.id);
    }
}
