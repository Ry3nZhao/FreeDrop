//! Bookkeeping between the radio and the node.
//!
//! Advertisements are repeated several times a second and never say goodbye.
//! The tracker reports a device once when it first shows up, again when the
//! address it advertises from changes, and as lost when nothing was heard
//! from it for [`EXPIRY`].

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use freedrop_core::backend::{DiscoveryEvent, PeerAddr, Sighting};
use tokio::sync::mpsc;
use tracing::{debug, trace};

use crate::TRANSPORT;
use crate::advert::Advert;

/// Silence after which a device counts as gone. Phones advertise as rarely
/// as once a second and a scanner hears only part of that.
pub const EXPIRY: Duration = Duration::from_secs(15);
/// Time a device gets to be heard again after the node could not reach it.
pub const SUSPECT_GRACE: Duration = Duration::from_secs(3);

/// How often silent devices are looked for.
const EXPIRY_TICK: Duration = Duration::from_secs(2);

const KEY_PREFIX: &str = "ble:";

/// One received advertisement: FreeDrop payload and sender address.
pub(crate) type Reception = (Vec<u8>, u64);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the scan loop of a backend shares with the rest of it.
#[derive(Default)]
pub(crate) struct ScanState {
    pub tracker: Mutex<Tracker>,
    /// Payload currently handed to the radio for advertising.
    pub own: Mutex<Option<Vec<u8>>>,
}

/// Feed receptions into the tracker and pass its verdicts on to the node,
/// until either channel closes.
pub(crate) async fn run(
    state: Arc<ScanState>,
    mut receptions: mpsc::UnboundedReceiver<Reception>,
    events: mpsc::Sender<DiscoveryEvent>,
) {
    let mut tick = tokio::time::interval(EXPIRY_TICK);
    loop {
        let pending: Vec<DiscoveryEvent> = tokio::select! {
            reception = receptions.recv() => {
                let Some((payload, address)) = reception else { break };
                trace!("heard {} bytes from {}", payload.len(), format_address(address));
                // Some controllers hand a device its own advertisements.
                if lock(&state.own).as_deref() == Some(&payload[..]) {
                    continue;
                }
                lock(&state.tracker)
                    .observe(&payload, address, Instant::now())
                    .into_iter()
                    .collect()
            }
            _ = tick.tick() => lock(&state.tracker).expire(Instant::now()),
        };
        for event in pending {
            match &event {
                DiscoveryEvent::Found(sighting) => {
                    debug!(
                        "found {} {:?} at {:?}",
                        sighting.key, sighting.identity, sighting.addrs
                    );
                }
                DiscoveryEvent::Lost(key) => debug!("lost {key}"),
            }
            if events.send(event).await.is_err() {
                return;
            }
        }
    }
    debug!("Bluetooth scan loop ended");
}

struct Entry {
    address: u64,
    payload: Vec<u8>,
    deadline: Instant,
}

/// See the module documentation.
#[derive(Default)]
pub struct Tracker {
    seen: HashMap<String, Entry>,
}

/// Sighting key for an advertisement payload. The payload changes whenever
/// the announcement does, so the key identifies one announcement.
pub fn key_for(payload: &[u8]) -> String {
    let mut key = String::with_capacity(KEY_PREFIX.len() + payload.len() * 2);
    key.push_str(KEY_PREFIX);
    for byte in payload {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

/// Text form of a Bluetooth address as used in [`PeerAddr::Other`].
pub fn format_address(address: u64) -> String {
    format!("{:012x}", address & 0xFFFF_FFFF_FFFF)
}

impl Tracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// An advertisement with this manufacturer payload was received from
    /// `address`. Returns the event to pass on, if any.
    pub fn observe(
        &mut self,
        payload: &[u8],
        address: u64,
        now: Instant,
    ) -> Option<DiscoveryEvent> {
        let advert = Advert::decode(payload)?;
        // Only the bytes that were understood make up the key, so trailing
        // garbage cannot be used to flood the list with copies.
        let payload = advert.encode();
        let key = key_for(&payload);
        let deadline = now + EXPIRY;
        if let Some(entry) = self.seen.get_mut(&key) {
            entry.deadline = deadline;
            if entry.address == address {
                return None;
            }
            entry.address = address;
        } else {
            self.seen.insert(
                key.clone(),
                Entry {
                    address,
                    payload,
                    deadline,
                },
            );
        }
        Some(DiscoveryEvent::Found(Sighting {
            key,
            identity: advert.ad_identity(),
            pairing: advert.pairing,
            proto: u16::from(advert.proto),
            addrs: vec![PeerAddr::Other {
                transport: TRANSPORT.to_string(),
                address: format_address(address),
            }],
        }))
    }

    /// The payload last heard from `address`, if the device is still around.
    pub fn payload_from(&self, address: u64) -> Option<Vec<u8>> {
        self.seen
            .values()
            .find(|entry| entry.address == address)
            .map(|entry| entry.payload.clone())
    }

    /// Drop everything not heard from in time.
    pub fn expire(&mut self, now: Instant) -> Vec<DiscoveryEvent> {
        let mut lost = Vec::new();
        self.seen.retain(|key, entry| {
            let alive = entry.deadline > now;
            if !alive {
                lost.push(DiscoveryEvent::Lost(key.clone()));
            }
            alive
        });
        lost
    }

    /// The node could not reach the device behind `key`: unless it is heard
    /// again soon, report it lost.
    pub fn suspect(&mut self, key: &str, now: Instant) {
        if let Some(entry) = self.seen.get_mut(key) {
            entry.deadline = entry.deadline.min(now + SUSPECT_GRACE);
        }
    }

    /// Forget everything, reporting each device as lost.
    pub fn clear(&mut self) -> Vec<DiscoveryEvent> {
        self.seen
            .drain()
            .map(|(key, _)| DiscoveryEvent::Lost(key))
            .collect()
    }

    pub fn len(&self) -> usize {
        self.seen.len()
    }

    pub fn is_empty(&self) -> bool {
        self.seen.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use freedrop_core::backend::AdIdentity;
    use freedrop_core::{DeviceId, DeviceKind};

    use super::*;
    use crate::advert::AdvertIdentity;

    fn payload(n: u8) -> Vec<u8> {
        Advert {
            identity: AdvertIdentity::Public {
                id: DeviceId::from_public_key(&[n; 32]),
                kind: DeviceKind::Linux,
            },
            pairing: false,
            proto: 1,
        }
        .encode()
    }

    #[test]
    fn reports_once_then_again_when_the_address_changes() {
        let mut tracker = Tracker::new();
        let now = Instant::now();
        let Some(DiscoveryEvent::Found(sighting)) = tracker.observe(&payload(1), 0xAABB, now)
        else {
            panic!("first advertisement must be reported");
        };
        assert!(sighting.key.starts_with("ble:fd"));
        assert!(matches!(sighting.identity, AdIdentity::Public { .. }));
        assert_eq!(
            sighting.addrs,
            [PeerAddr::Other {
                transport: "ble".into(),
                address: "00000000aabb".into()
            }]
        );
        assert_eq!(tracker.observe(&payload(1), 0xAABB, now), None);
        let Some(DiscoveryEvent::Found(moved)) = tracker.observe(&payload(1), 0xCCDD, now) else {
            panic!("address change must be reported");
        };
        assert_eq!(moved.key, sighting.key);
        assert_eq!(tracker.len(), 1);
    }

    #[test]
    fn silence_means_lost_and_hearing_again_means_found() {
        let mut tracker = Tracker::new();
        let start = Instant::now();
        tracker.observe(&payload(1), 1, start);
        tracker.observe(&payload(2), 2, start);
        tracker.observe(&payload(2), 2, start + EXPIRY / 2);
        let lost = tracker.expire(start + EXPIRY);
        assert_eq!(lost, [DiscoveryEvent::Lost(key_for(&payload(1)))]);
        assert_eq!(tracker.len(), 1);
        assert!(tracker.observe(&payload(1), 1, start + EXPIRY).is_some());
    }

    #[test]
    fn a_suspected_device_must_show_up_quickly() {
        let mut tracker = Tracker::new();
        let start = Instant::now();
        tracker.observe(&payload(1), 1, start);
        tracker.observe(&payload(2), 2, start);
        tracker.suspect(&key_for(&payload(1)), start);
        tracker.suspect(&key_for(&payload(2)), start);
        tracker.observe(&payload(2), 2, start + SUSPECT_GRACE / 2);
        let lost = tracker.expire(start + SUSPECT_GRACE);
        assert_eq!(lost, [DiscoveryEvent::Lost(key_for(&payload(1)))]);
    }

    #[test]
    fn foreign_payloads_are_ignored_and_padding_does_not_multiply_devices() {
        let mut tracker = Tracker::new();
        let now = Instant::now();
        assert_eq!(tracker.observe(&[0x4C, 0x00, 0x12], 1, now), None);
        let mut padded = payload(1);
        tracker.observe(&padded, 1, now);
        padded.push(0x55);
        assert_eq!(tracker.observe(&padded, 1, now), None);
        assert_eq!(tracker.len(), 1);
        assert_eq!(tracker.clear().len(), 1);
        assert!(tracker.is_empty());
    }
}
