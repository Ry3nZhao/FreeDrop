//! In-process discovery backend.
//!
//! All [`MemoryDiscovery`] instances created from one [`MemoryHub`] see each
//! other's announcements immediately. Useful for tests and for embedding
//! several nodes in one process; it also serves as the smallest possible
//! example of a [`Discovery`] implementation.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use tokio::sync::mpsc;

use crate::Result;
use crate::backend::{Announcement, Discovery, DiscoveryEvent, PeerAddr, Sighting};

#[derive(Default)]
struct HubState {
    next_id: u64,
    /// Announcement serial per participant, so replaced announcements get a
    /// new sighting key like real backends do.
    announcements: HashMap<u64, (u64, Announcement)>,
    listeners: HashMap<u64, mpsc::Sender<DiscoveryEvent>>,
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

fn sighting(participant: u64, serial: u64, announcement: &Announcement) -> Sighting {
    Sighting {
        key: key(participant, serial),
        identity: announcement.identity.clone(),
        pairing: announcement.pairing,
        proto: announcement.proto,
        addrs: announcement
            .endpoints
            .iter()
            .map(|endpoint| match endpoint {
                // Everything lives on this machine.
                PeerAddr::Quic(addr) if addr.ip().is_unspecified() => PeerAddr::Quic(
                    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), addr.port()),
                ),
                other => other.clone(),
            })
            .collect(),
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
                DiscoveryEvent::Found(sighting(self.id, serial, &announcement)),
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
