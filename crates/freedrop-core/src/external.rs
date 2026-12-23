//! Other vendors' transfer protocols: AirDrop, LocalSend, Quick Share and
//! the like. See `docs/EXTERNAL-PROTOCOLS.md` for the design.
//!
//! Each protocol is an *adapter* implementing [`ExternalProtocol`]. The node
//! (the *host*) owns the device list, the confirmation prompt, the transfer
//! records and everything written to disk; adapters only speak their
//! protocol and report through [`ExternalHost`].
//!
//! Devices found this way are never authenticated by FreeDrop: they are
//! always strangers, never auto-accepted and never part of clipboard sync or
//! pairing.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWrite;
use tokio_util::sync::CancellationToken;

use crate::Result;
use crate::id::DeviceId;
use crate::model::{Device, DeviceKind, Thumbnail, TransferItem, Trust};
use crate::util::sha256;

/// A transfer protocol. `FreeDrop` is our own; every other one is external.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolId {
    #[default]
    #[serde(rename = "freedrop")]
    FreeDrop,
    #[serde(rename = "airdrop")]
    AirDrop,
    #[serde(rename = "localsend")]
    LocalSend,
    #[serde(rename = "quickshare")]
    QuickShare,
    Xiaomi,
    Oppo,
    Huawei,
    /// A protocol this build does not know (from a newer peer or worker).
    #[serde(other)]
    Unknown,
}

impl ProtocolId {
    /// Every external protocol this build knows, in display order.
    pub const EXTERNAL: [ProtocolId; 6] = [
        ProtocolId::AirDrop,
        ProtocolId::LocalSend,
        ProtocolId::QuickShare,
        ProtocolId::Xiaomi,
        ProtocolId::Oppo,
        ProtocolId::Huawei,
    ];

    /// Wire/text name, identical to the serde representation.
    pub fn as_str(self) -> &'static str {
        match self {
            ProtocolId::FreeDrop => "freedrop",
            ProtocolId::AirDrop => "airdrop",
            ProtocolId::LocalSend => "localsend",
            ProtocolId::QuickShare => "quickshare",
            ProtocolId::Xiaomi => "xiaomi",
            ProtocolId::Oppo => "oppo",
            ProtocolId::Huawei => "huawei",
            ProtocolId::Unknown => "unknown",
        }
    }

    /// Inverse of [`Self::as_str`]; unknown names map to `Unknown`.
    pub fn parse(text: &str) -> Self {
        match text {
            "freedrop" => ProtocolId::FreeDrop,
            "airdrop" => ProtocolId::AirDrop,
            "localsend" => ProtocolId::LocalSend,
            "quickshare" => ProtocolId::QuickShare,
            "xiaomi" => ProtocolId::Xiaomi,
            "oppo" => ProtocolId::Oppo,
            "huawei" => ProtocolId::Huawei,
            _ => ProtocolId::Unknown,
        }
    }

    pub fn is_freedrop(&self) -> bool {
        *self == ProtocolId::FreeDrop
    }
}

/// What a peer accepts over its protocol.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerCaps {
    pub files: bool,
    /// Without it the host expands folders into files before sending.
    pub folders: bool,
    pub text: bool,
    /// URLs as items of their own (the receiver may open them in a browser).
    pub links: bool,
}

impl PeerCaps {
    pub const ALL: PeerCaps = PeerCaps {
        files: true,
        folders: true,
        text: true,
        links: true,
    };
}

/// How far a protocol proves who the peer is (`docs/INTEROP.md` section 3,
/// `docs/EXTERNAL-PROTOCOLS.md` section 7). Listed from strongest to weakest;
/// use [`PeerAuth::warns`] rather than comparing variants.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum PeerAuth {
    /// Encrypted, the peer's certificate chains to a trusted root (a vendor
    /// account certificate, for example).
    Verified,
    /// Encrypted, the peer's key is pinned after the first contact (trust on
    /// first use): the first contact can be impersonated.
    Pinned,
    /// Encrypted but unauthenticated; both screens show a short code the
    /// users should compare (see `ExternalIncoming::verification_code`).
    CompareCode,
    /// Encrypted but unauthenticated, nothing to compare: anyone in range can
    /// pose as this peer.
    #[default]
    None,
}

impl PeerAuth {
    /// The UI must warn that anyone in range could be this peer.
    pub fn warns(self) -> bool {
        matches!(self, PeerAuth::CompareCode | PeerAuth::None)
    }
}

/// The synthetic [`DeviceId`] of an external peer.
///
/// `key` is the adapter's identifier for the peer, stable for as long as the
/// peer stays visible (an mDNS instance name, a certificate fingerprint, an
/// endpoint ID). The domain string and the protocol keep these IDs apart from
/// real FreeDrop device IDs and from each other.
pub fn external_device_id(protocol: ProtocolId, key: &str) -> DeviceId {
    let digest = sha256(&[
        b"freedrop/external/v1",
        protocol.as_str().as_bytes(),
        &[0],
        key.as_bytes(),
    ]);
    let mut id = [0u8; DeviceId::LEN];
    id.copy_from_slice(&digest[..DeviceId::LEN]);
    DeviceId::from_bytes(id)
}

/// Health of one protocol, shown in settings and under the radar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProtocolState {
    /// Turned off in settings.
    Off,
    /// Cannot run here, e.g. "this Wi-Fi card cannot do AirDrop".
    Unavailable {
        reason: String,
    },
    Starting,
    /// Finds and sends; whether it can be found depends on visibility.
    Ready,
    /// Runs with a limitation, e.g. the Wi-Fi card is still Windows'.
    Degraded {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolStatus {
    pub protocol: ProtocolId,
    #[serde(flatten)]
    pub state: ProtocolState,
    /// Strangers can currently find this device over the protocol.
    pub discoverable: bool,
}

/// Whether strangers may find the local device and send to it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Presence {
    /// Do not accept incoming offers and avoid announcing.
    Hidden,
    /// Discoverable and receiving, until `until` (ms since the Unix epoch).
    Everyone {
        name: String,
        kind: DeviceKind,
        until: Option<u64>,
    },
}

/// Something to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutgoingItem {
    File {
        path: PathBuf,
        name: String,
        size: u64,
        mime: Option<String>,
    },
    /// Only given to adapters whose peer has `caps.folders`.
    Folder {
        path: PathBuf,
        name: String,
    },
    Text(String),
    Link(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutgoingOffer {
    pub items: Vec<OutgoingItem>,
    /// Preview the host made for the first image, if any.
    pub thumbnail: Option<Thumbnail>,
}

/// How a send ended when it did not fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Done,
    Declined,
    Cancelled,
}

/// A peer as an adapter reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalPeer {
    pub protocol: ProtocolId,
    pub key: String,
    pub name: String,
    pub kind: DeviceKind,
    pub model: Option<String>,
    pub caps: PeerCaps,
    /// What the protocol proves about this peer.
    pub auth: PeerAuth,
}

/// An offer from a stranger, waiting for the local user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalIncoming {
    pub protocol: ProtocolId,
    /// The sender's key; the adapter reports it with `peer_found` first.
    pub key: String,
    /// What the sender says it will send.
    pub items: Vec<TransferItem>,
    pub text_preview: Option<String>,
    pub thumbnail: Option<Thumbnail>,
    /// What the protocol proves about the sender of this offer (may be
    /// weaker than what was seen at discovery, e.g. no client certificate).
    pub auth: PeerAuth,
    /// Code to compare with the sender's screen before accepting
    /// (`PeerAuth::CompareCode`).
    pub verification_code: Option<String>,
    /// The sender uses the name of a peer seen before but a different key:
    /// the prompt must say so prominently.
    pub identity_changed: bool,
}

/// Progress and cancellation of an outgoing transfer, provided by the host.
pub trait TransferCtl: Send + Sync {
    /// The offer is out and the peer has not answered yet.
    fn waiting(&self);
    /// Total bytes delivered so far.
    fn progress(&self, bytes_done: u64);
    /// Cancelled once the local user cancels the transfer.
    fn cancelled(&self) -> CancellationToken;
    /// A code to show while the peer decides, for the users to compare
    /// (`PeerAuth::CompareCode` protocols).
    fn verification_code(&self, code: &str) {
        let _ = code;
    }
}

/// Where an accepted incoming transfer is written, provided by the host.
///
/// The host cleans every name (see [`crate::sanitize`]), numbers duplicates,
/// writes to `.part` files and renames them on [`IncomingSink::finish`].
#[async_trait]
pub trait IncomingSink: Send {
    /// A new file at `path`, the sender's relative path components. Bytes
    /// written to it count towards the progress.
    async fn file(
        &mut self,
        path: &[String],
        size: Option<u64>,
    ) -> Result<Box<dyn AsyncWrite + Send + Unpin>>;
    async fn text(&mut self, text: String) -> Result<()>;
    async fn link(&mut self, url: String) -> Result<()>;
    /// Everything arrived.
    async fn finish(self: Box<Self>) -> Result<()>;
    /// The transfer failed or the sender gave up; partial files are removed.
    async fn fail(self: Box<Self>, reason: &str);
    /// Cancelled once the local user cancels; the adapter should hang up.
    fn cancelled(&self) -> CancellationToken;
}

/// The node, as adapters see it.
#[async_trait]
pub trait ExternalHost: Send + Sync + 'static {
    /// A peer appeared or changed. Reporting the same key again updates it.
    fn peer_found(&self, peer: ExternalPeer);
    fn peer_lost(&self, protocol: ProtocolId, key: &str);
    fn state(&self, protocol: ProtocolId, state: ProtocolState);
    /// Ask the local user. `None` means declined, timed out or refused by
    /// the host's limits (see the design document, section 7).
    async fn incoming(&self, request: ExternalIncoming) -> Option<Box<dyn IncomingSink>>;
}

/// One external protocol.
#[async_trait]
pub trait ExternalProtocol: Send + Sync + 'static {
    fn id(&self) -> ProtocolId;

    /// Start; from now on report through `host`.
    async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()>;

    /// The local visibility changed. Under [`Presence::Hidden`] incoming
    /// offers must be refused.
    async fn set_presence(&self, presence: Presence);

    /// The send sheet opened or closed. Protocols whose browsing is costly
    /// or revealing browse only while it is open.
    async fn set_browsing(&self, on: bool);

    /// Send `offer` to the peer with adapter key `peer`. Returns when the
    /// transfer is over.
    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> Result<SendOutcome>;

    async fn shutdown(&self);
}

/// How long a lost external peer stays listed (as offline) before it goes.
pub const LOST_PEER_GRACE: Duration = Duration::from_secs(30);

struct PeerEntry {
    peer: ExternalPeer,
    lost_at: Option<Instant>,
}

/// The external peers the node knows, keyed by their synthetic ID.
#[derive(Default)]
pub struct ExternalPeers {
    peers: BTreeMap<DeviceId, PeerEntry>,
}

impl ExternalPeers {
    pub fn new() -> Self {
        Self::default()
    }

    /// Add or update a peer; returns its synthetic ID.
    pub fn found(&mut self, peer: ExternalPeer) -> DeviceId {
        let id = external_device_id(peer.protocol, &peer.key);
        self.peers.insert(
            id,
            PeerEntry {
                peer,
                lost_at: None,
            },
        );
        id
    }

    /// Mark a peer offline; it is dropped by [`Self::prune`] after the grace
    /// period. Returns its ID if it was known.
    pub fn lost(&mut self, protocol: ProtocolId, key: &str, now: Instant) -> Option<DeviceId> {
        let id = external_device_id(protocol, key);
        let entry = self.peers.get_mut(&id)?;
        entry.lost_at.get_or_insert(now);
        Some(id)
    }

    /// Mark every peer of `protocol` offline, e.g. after its adapter stopped.
    pub fn lost_all(&mut self, protocol: ProtocolId, now: Instant) {
        for entry in self.peers.values_mut() {
            if entry.peer.protocol == protocol {
                entry.lost_at.get_or_insert(now);
            }
        }
    }

    /// Drop peers lost longer than [`LOST_PEER_GRACE`] ago. Returns whether
    /// anything changed.
    pub fn prune(&mut self, now: Instant) -> bool {
        let before = self.peers.len();
        self.peers.retain(|_, entry| {
            entry
                .lost_at
                .is_none_or(|lost| now.duration_since(lost) < LOST_PEER_GRACE)
        });
        self.peers.len() != before
    }

    /// The protocol and adapter key behind a synthetic ID.
    pub fn resolve(&self, id: &DeviceId) -> Option<(ProtocolId, &str)> {
        self.peers
            .get(id)
            .map(|entry| (entry.peer.protocol, entry.peer.key.as_str()))
    }

    pub fn get(&self, id: &DeviceId) -> Option<&ExternalPeer> {
        self.peers.get(id).map(|entry| &entry.peer)
    }

    /// The peers as devices, sorted by protocol and then by name.
    pub fn devices(&self) -> Vec<Device> {
        let mut devices: Vec<Device> = self
            .peers
            .iter()
            .map(|(id, entry)| Device {
                id: *id,
                name: entry.peer.name.clone(),
                kind: entry.peer.kind,
                trust: Trust::Stranger,
                online: entry.lost_at.is_none(),
                protocol: entry.peer.protocol,
                model: entry.peer.model.clone(),
                caps: Some(entry.peer.caps),
                auth: Some(entry.peer.auth),
            })
            .collect();
        devices.sort_by(|a, b| {
            (a.protocol, a.name.to_lowercase(), a.id).cmp(&(
                b.protocol,
                b.name.to_lowercase(),
                b.id,
            ))
        });
        devices
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer(protocol: ProtocolId, key: &str, name: &str) -> ExternalPeer {
        ExternalPeer {
            protocol,
            key: key.into(),
            name: name.into(),
            kind: DeviceKind::Ios,
            model: Some("iPhone16,1".into()),
            caps: PeerCaps {
                files: true,
                folders: false,
                text: true,
                links: true,
            },
            auth: PeerAuth::Pinned,
        }
    }

    #[test]
    fn synthetic_ids_are_stable_and_separated() {
        let a = external_device_id(ProtocolId::AirDrop, "abc");
        assert_eq!(a, external_device_id(ProtocolId::AirDrop, "abc"));
        assert_ne!(a, external_device_id(ProtocolId::LocalSend, "abc"));
        assert_ne!(a, external_device_id(ProtocolId::AirDrop, "abd"));
        // The separator keeps "air"+"dropabc" from colliding with "airdrop"+"abc".
        assert_ne!(
            external_device_id(ProtocolId::AirDrop, "x"),
            external_device_id(ProtocolId::Unknown, "x")
        );
        // Never equal to a real device ID derived from a key of the same bytes.
        assert_ne!(a, DeviceId::from_public_key(&[0; 32]));
    }

    #[test]
    fn protocol_names_round_trip() {
        for protocol in ProtocolId::EXTERNAL
            .into_iter()
            .chain([ProtocolId::FreeDrop])
        {
            assert_eq!(ProtocolId::parse(protocol.as_str()), protocol);
            let json = serde_json::to_value(protocol).unwrap();
            assert_eq!(json, protocol.as_str());
        }
        let unknown: ProtocolId = serde_json::from_str("\"bluetooth_opp\"").unwrap();
        assert_eq!(unknown, ProtocolId::Unknown);
    }

    #[test]
    fn peers_are_strangers_sorted_and_pruned() {
        let mut peers = ExternalPeers::new();
        let t0 = Instant::now();
        let b = peers.found(peer(ProtocolId::LocalSend, "fp1", "Bravo"));
        let a = peers.found(peer(ProtocolId::AirDrop, "inst1", "alpha"));
        let c = peers.found(peer(ProtocolId::AirDrop, "inst2", "Charlie"));

        let devices = peers.devices();
        let order: Vec<_> = devices.iter().map(|d| d.id).collect();
        assert_eq!(order, vec![a, c, b]);
        assert!(
            devices
                .iter()
                .all(|d| d.trust == Trust::Stranger && d.online)
        );
        assert_eq!(peers.resolve(&a), Some((ProtocolId::AirDrop, "inst1")));

        assert_eq!(peers.lost(ProtocolId::AirDrop, "inst1", t0), Some(a));
        assert_eq!(peers.lost(ProtocolId::AirDrop, "nobody", t0), None);
        assert!(!peers.devices().iter().find(|d| d.id == a).unwrap().online);
        assert!(!peers.prune(t0 + Duration::from_secs(29)));
        assert!(peers.prune(t0 + LOST_PEER_GRACE));
        assert!(peers.resolve(&a).is_none());

        // Seen again before the grace ends: back online.
        peers.lost(ProtocolId::AirDrop, "inst2", t0);
        peers.found(peer(ProtocolId::AirDrop, "inst2", "Charlie"));
        assert!(!peers.prune(t0 + Duration::from_secs(60)));
        assert!(peers.get(&c).is_some());

        peers.lost_all(ProtocolId::LocalSend, t0);
        assert!(peers.prune(t0 + LOST_PEER_GRACE));
        assert!(peers.get(&b).is_none());
    }

    #[test]
    fn external_device_json_matches_the_ui_contract() {
        let mut peers = ExternalPeers::new();
        peers.found(peer(ProtocolId::AirDrop, "inst1", "Ryen's iPhone"));
        let json = serde_json::to_value(&peers.devices()[0]).unwrap();
        assert_eq!(json["protocol"], "airdrop");
        assert_eq!(json["kind"], "ios");
        assert_eq!(json["trust"], "stranger");
        assert_eq!(json["model"], "iPhone16,1");
        assert_eq!(json["caps"]["folders"], false);
        assert_eq!(json["caps"]["links"], true);
        assert_eq!(json["auth"], "pinned");
    }

    #[test]
    fn weak_authentication_warns() {
        assert!(!PeerAuth::Verified.warns());
        assert!(!PeerAuth::Pinned.warns());
        assert!(PeerAuth::CompareCode.warns());
        assert!(PeerAuth::None.warns());
        assert_eq!(PeerAuth::default(), PeerAuth::None);
    }

    #[test]
    fn status_json_is_flat() {
        let status = ProtocolStatus {
            protocol: ProtocolId::AirDrop,
            state: ProtocolState::Unavailable {
                reason: "card".into(),
            },
            discoverable: false,
        };
        let json = serde_json::to_value(&status).unwrap();
        assert_eq!(json["protocol"], "airdrop");
        assert_eq!(json["state"], "unavailable");
        assert_eq!(json["reason"], "card");
    }
}
