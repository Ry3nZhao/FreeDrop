//! Interoperability with other vendors' sharing protocols.
//!
//! Each protocol is a module that implements [`ShareProtocol`]. Modules are
//! off until the front end starts them, and they report everything they see
//! and do through [`InteropEvent`]s. They never touch FreeDrop's own identity,
//! trust group or transport: an external device is always a stranger to the
//! FreeDrop core, and the security level of each protocol is reported as it
//! is ([`SecurityLevel`]) so the user interface can warn about weak ones.
//!
//! The design, the per-protocol security analysis and the platform matrix
//! are in `docs/INTEROP.md`. The types in this file are the draft of the
//! external-device abstraction described there (section 5); the adapter to
//! `freedrop_core::Node` will be written once that abstraction is settled
//! with the native AirDrop work.

use std::fmt;
use std::net::SocketAddr;
use std::path::PathBuf;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};

pub mod known;
mod paths;

#[cfg(feature = "localsend")]
pub mod localsend;
#[cfg(feature = "quickshare")]
pub mod quickshare;

/// Which foreign protocol a device or transfer belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolId {
    LocalSend,
    QuickShare,
    /// Mutual Transmission Alliance (OPPO, OnePlus, realme, vivo, Xiaomi, ...).
    Mta,
    /// Xiaomi Lyra / MiShare with a signed-in Xiaomi account.
    Xiaomi,
    Huawei,
    AirDrop,
}

impl ProtocolId {
    /// Stable text name, identical to the serde representation. Also used as
    /// the settings key and the state directory name.
    pub fn as_str(self) -> &'static str {
        match self {
            ProtocolId::LocalSend => "local_send",
            ProtocolId::QuickShare => "quick_share",
            ProtocolId::Mta => "mta",
            ProtocolId::Xiaomi => "xiaomi",
            ProtocolId::Huawei => "huawei",
            ProtocolId::AirDrop => "air_drop",
        }
    }
}

impl fmt::Display for ProtocolId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How well a protocol (or one connection of it) protects the user, see
/// `docs/INTEROP.md` section 3. Ordered from strongest to weakest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecurityLevel {
    /// Encrypted, both sides authenticated by a trusted root (vendor account
    /// certificates).
    A,
    /// Encrypted, the peer's certificate is pinned after first contact
    /// (trust on first use). The first contact can be impersonated by an
    /// active attacker on the same network.
    B,
    /// Encrypted but unauthenticated; the protocol shows both users a short
    /// code that they must compare.
    C,
    /// Encrypted but unauthenticated, no code to compare. An active attacker
    /// in network or radio range can impersonate the peer.
    D,
}

/// Rough device family, for icons.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PeerKind {
    Phone,
    Tablet,
    Laptop,
    Desktop,
    #[default]
    Unknown,
}

/// A device found through a foreign protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPeer {
    pub protocol: ProtocolId,
    /// Stable within the protocol (LocalSend: certificate fingerprint).
    pub key: String,
    pub name: String,
    pub model: Option<String>,
    pub kind: PeerKind,
    /// What this device achieves with this protocol right now.
    pub security: SecurityLevel,
    /// Fingerprint to show the user (level B), if any.
    pub fingerprint: Option<String>,
    pub addrs: Vec<SocketAddr>,
    /// The device says it is a FreeDrop device too. Such entries are hidden
    /// from device lists: FreeDrop devices talk FreeDrop's own protocol only.
    pub freedrop_marker: bool,
    /// The device cannot be sent to (for example a LocalSend device in its
    /// unencrypted HTTP mode). Shown greyed out with this reason.
    pub unsupported: Option<String>,
}

impl ExternalPeer {
    /// Globally unique key: `"<protocol>:<key>"`.
    pub fn global_key(&self) -> String {
        format!("{}:{}", self.protocol, self.key)
    }
}

/// One entry of an incoming offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferItem {
    /// Relative path as sent (components separated by `/`), not yet cleaned.
    pub name: String,
    pub size: u64,
    pub mime: Option<String>,
}

/// Something another device wants to send, waiting for the user.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingOffer {
    pub peer: ExternalPeer,
    pub items: Vec<OfferItem>,
    /// A text message (sent instead of files).
    pub text: Option<String>,
    /// Code the user must compare with the sender's screen (level C).
    pub verification_code: Option<String>,
    /// First time this device sends anything: the UI must ask, whatever the
    /// auto-accept settings say.
    pub first_contact: bool,
    /// The peer's pinned certificate changed since the last contact.
    pub fingerprint_changed: bool,
    /// The user chose to auto-accept this device earlier (and nothing about
    /// its identity changed). The host may answer at once.
    pub auto_accept: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Accept,
    Decline,
}

/// Identifies one transfer of one module.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ExternalTransferId(pub u64);

impl ExternalTransferId {
    pub fn random() -> Self {
        let mut b = [0u8; 8];
        getrandom::fill(&mut b).expect("system random number generator");
        Self(u64::from_le_bytes(b) >> 11)
    }
}

/// What a transfer ended with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Outcome {
    /// Received files, saved at these paths (empty for a sent transfer).
    Done {
        paths: Vec<PathBuf>,
    },
    /// A text message was received.
    Text {
        text: String,
    },
    Declined,
    Cancelled,
    Failed {
        reason: String,
    },
}

/// Everything a module reports.
#[derive(Debug)]
pub enum InteropEvent {
    PeerFound(ExternalPeer),
    PeerLost {
        protocol: ProtocolId,
        key: String,
    },
    /// An incoming offer. Answer through `reply`; dropping it declines.
    Offer {
        transfer: ExternalTransferId,
        offer: IncomingOffer,
        reply: oneshot::Sender<Decision>,
    },
    /// A code to show while sending, for the user to compare with the
    /// receiver's screen (level C protocols).
    VerificationCode {
        transfer: ExternalTransferId,
        code: String,
    },
    Progress {
        transfer: ExternalTransferId,
        bytes_done: u64,
        bytes_total: u64,
    },
    Finished {
        transfer: ExternalTransferId,
        outcome: Outcome,
    },
}

/// Something to send.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OutgoingItem {
    /// A file or a folder (sent recursively).
    Path(PathBuf),
    Text(String),
}

/// What every module gets from the host when it starts.
#[derive(Clone, Debug)]
pub struct ModuleContext {
    pub device_name: String,
    pub device_kind: PeerKind,
    /// Where received files go.
    pub download_dir: PathBuf,
    /// Private state of this module (`<data>/interop/<protocol>/`).
    pub state_dir: PathBuf,
}

/// One foreign protocol. See `docs/INTEROP.md` section 5.2.
#[async_trait]
pub trait ShareProtocol: Send + Sync + 'static {
    fn id(&self) -> ProtocolId;

    /// Open ports, start discovery and announcing. Events go to `events`.
    async fn start(&self, ctx: ModuleContext, events: mpsc::Sender<InteropEvent>) -> Result<()>;

    /// Withdraw announcements, close ports and drop all connections.
    async fn stop(&self);

    /// Send to the peer with this key (protocol-local, see
    /// [`ExternalPeer::key`]). Returns at once; progress and the result
    /// arrive as events.
    async fn send(&self, peer: &str, items: Vec<OutgoingItem>) -> Result<ExternalTransferId>;

    async fn cancel(&self, transfer: ExternalTransferId);
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("unknown device {0}")]
    UnknownPeer(String),
    #[error("the device cannot be used: {0}")]
    Unsupported(String),
    #[error("declined by the receiver")]
    Declined,
    #[error("the receiver requires a PIN")]
    PinRequired,
    #[error("cancelled")]
    Cancelled,
    #[error("the certificate of {0} does not match the one announced or pinned")]
    FingerprintMismatch(String),
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    #[error("the module is not running")]
    NotRunning,
}

impl From<freedrop_core::Error> for Error {
    fn from(err: freedrop_core::Error) -> Self {
        match err {
            freedrop_core::Error::UnsafePath(p) => Error::UnsafePath(p),
            other => Error::Protocol(other.to_string()),
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Random bytes from the system generator.
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system random number generator");
    b
}

/// Random lowercase hex string of `bytes` bytes.
pub(crate) fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("system random number generator");
    data_encoding::HEXLOWER.encode(&b)
}

/// A MIME type from a file name's extension, for the receiver's icons.
pub(crate) fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("apk") => "application/vnd.android.package-archive",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}
