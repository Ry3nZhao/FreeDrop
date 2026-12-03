//! Pluggable backend interfaces.
//!
//! The core never talks to a network directly. It announces and finds devices
//! through any number of [`Discovery`] backends and exchanges data through
//! any number of [`Transport`] backends. The first release ships mDNS and
//! QUIC (crate `freedrop-net`); Bluetooth LE discovery or a Wi-Fi Direct
//! transport can be added later without touching the core.

use std::net::SocketAddr;
use std::sync::Arc;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

use crate::id::{DeviceId, PublicKey};
use crate::model::DeviceKind;
use crate::{Error, Result};

/// Where a device can be reached. Each transport understands its own
/// variants and ignores the others.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum PeerAddr {
    /// QUIC over UDP/IP.
    Quic(SocketAddr),
    /// An address for a transport this build does not know natively.
    Other { transport: String, address: String },
}

/// What a device says about itself when announcing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdIdentity {
    /// Visible to everyone: plain identity. Unauthenticated until a
    /// connection confirms the device ID.
    Public {
        id: DeviceId,
        name: String,
        kind: DeviceKind,
    },
    /// Visible to group members only: an opaque rotating token, see
    /// [`crate::beacon`].
    Private { beacon: Vec<u8> },
    /// Nothing at all; used while only the pairing flag matters.
    Anonymous,
}

/// One announcement of the local device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Announcement {
    pub identity: AdIdentity,
    /// The device currently shows a pairing code.
    pub pairing: bool,
    /// Highest protocol version spoken.
    pub proto: u16,
    /// Endpoints of all local transports. Backends pick what they can express
    /// (for example mDNS uses the UDP port and adds interface addresses).
    pub endpoints: Vec<PeerAddr>,
}

/// One announcement received from another device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sighting {
    /// Backend-unique key; identical keys replace each other. Backends prefix
    /// it with their name (`"mdns:..."`).
    pub key: String,
    pub identity: AdIdentity,
    pub pairing: bool,
    pub proto: u16,
    /// Candidate addresses, best first.
    pub addrs: Vec<PeerAddr>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiscoveryEvent {
    Found(Sighting),
    /// The sighting with this key disappeared.
    Lost(String),
}

/// Finds nearby devices and makes the local device findable.
#[async_trait]
pub trait Discovery: Send + Sync + 'static {
    /// Short backend name, e.g. `"mdns"`.
    fn name(&self) -> &'static str;

    /// Start looking for devices; sightings are delivered through `events`.
    /// The backend must not report the local device's own announcements.
    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()>;

    /// Replace the current announcement. `None` stops announcing (browsing
    /// continues).
    async fn announce(&self, announcement: Option<Announcement>) -> Result<()>;

    /// Hint that the sighting with this key could not be reached. Backends
    /// that cache announcements should re-check it and report `Lost` if the
    /// device is gone. The default does nothing.
    async fn suspect(&self, _key: &str) {}

    /// The local network changed. Backends should make the current
    /// announcement reach the new network promptly and re-check what they
    /// have cached. The default does nothing.
    async fn refresh(&self) {}

    /// Stop everything and withdraw the announcement.
    async fn shutdown(&self);
}

/// Options for an outgoing connection.
#[derive(Clone, Debug, Default)]
pub struct ConnectOptions {
    /// The connection must fail unless the peer proves to be this device.
    /// With `None` any peer is accepted (used when joining a pairing with a
    /// device that does not reveal its identity up front).
    pub expected_peer: Option<DeviceId>,
    /// Pre-authentication token for peers in `mine` visibility, see
    /// [`AdmissionGate`].
    pub knock: Option<Vec<u8>>,
}

/// Decides whether an incoming connection attempt may proceed.
///
/// The transport calls this *before* it reveals the local identity to the
/// peer. `knock` is the token the peer supplied in [`ConnectOptions::knock`].
pub trait AdmissionGate: Send + Sync + 'static {
    fn admit(&self, knock: Option<&[u8]>) -> bool;
}

/// A bidirectional byte stream inside a connection.
pub struct BiStream {
    pub send: Box<dyn AsyncWrite + Send + Unpin>,
    pub recv: Box<dyn AsyncRead + Send + Unpin>,
}

/// An encrypted, mutually authenticated connection to one device.
#[async_trait]
pub trait Connection: Send + Sync + 'static {
    /// The peer's long-term public key as proven by the transport handshake.
    fn peer_key(&self) -> PublicKey;

    /// Human readable remote address for logs.
    fn remote(&self) -> String;

    /// Open a new stream. The peer learns about it once data is written.
    async fn open_stream(&self) -> Result<BiStream>;

    /// Wait for the peer to open a stream.
    async fn accept_stream(&self) -> Result<BiStream>;

    /// Close the connection, telling the peer why (see
    /// [`crate::proto::close`]).
    fn close(&self, code: u32, reason: &str);

    /// If the peer closed the connection on purpose: the code it gave.
    fn peer_close_code(&self) -> Option<u32>;

    /// Resolves once the connection is gone, for whatever reason.
    async fn closed(&self);

    /// Whether the connection is gone already. The default never says so.
    fn is_closed(&self) -> bool {
        false
    }
}

/// Establishes [`Connection`]s.
#[async_trait]
pub trait Transport: Send + Sync + 'static {
    /// Short backend name, e.g. `"quic"`.
    fn name(&self) -> &'static str;

    /// Local endpoints to announce.
    fn local_endpoints(&self) -> Vec<PeerAddr>;

    /// Local endpoints in the form another device can dial right now, i.e.
    /// with the addresses of the interfaces filled in. This is what an
    /// [`Introducer`] hands out. The default is [`Self::local_endpoints`].
    fn reachable_endpoints(&self) -> Vec<PeerAddr> {
        self.local_endpoints()
    }

    /// Can this transport dial `addr`?
    fn supports(&self, addr: &PeerAddr) -> bool;

    /// Install the admission gate for incoming connections. Until one is
    /// installed nothing is admitted.
    fn set_gate(&self, gate: Arc<dyn AdmissionGate>);

    /// Connect to a device reachable at any of `addrs`.
    async fn connect(
        &self,
        addrs: &[PeerAddr],
        options: ConnectOptions,
    ) -> Result<Arc<dyn Connection>>;

    /// Wait for the next admitted, fully authenticated incoming connection.
    /// Returns `None` after shutdown.
    async fn accept(&self) -> Option<Arc<dyn Connection>>;

    async fn shutdown(&self);
}

/// Largest introduction request or response, in bytes. Chosen to fit one
/// Bluetooth GATT attribute value.
pub const MAX_INTRODUCTION_LEN: usize = 512;

/// Answers introduction requests on behalf of the local device. Installed by
/// the node, see [`Introducer::set_handler`].
pub trait IntroductionHandler: Send + Sync + 'static {
    /// The response to `request`. Both are opaque to the backend; their
    /// format is defined in [`crate::intro`].
    fn answer(&self, request: &[u8]) -> Vec<u8>;
}

/// A side channel over which a device that was discovered without a usable
/// network address can be asked how to reach it.
///
/// Some discovery backends report addresses no transport can dial (Bluetooth
/// LE reports the advertiser's radio address). An introducer understands such
/// an address, carries one request to the device behind it and brings back
/// the response. It is a courier only: the channel is neither encrypted nor
/// authenticated by it, and nothing learned through it is trusted beyond
/// "try these addresses" - who the device is gets settled by the transport
/// handshake afterwards.
#[async_trait]
pub trait Introducer: Send + Sync + 'static {
    /// Short backend name, e.g. `"ble"`.
    fn name(&self) -> &'static str;

    /// Can this introducer ask the device at `addr`?
    fn supports(&self, addr: &PeerAddr) -> bool;

    /// Install what answers incoming requests. Until one is installed
    /// requests are not answered.
    fn set_handler(&self, handler: Arc<dyn IntroductionHandler>);

    /// Deliver `request` (at most [`MAX_INTRODUCTION_LEN`] bytes) to the
    /// device at `addr` and return its response.
    async fn ask(&self, addr: &PeerAddr, request: &[u8]) -> Result<Vec<u8>>;

    async fn shutdown(&self);
}

/// A network this device set up for others to join, see [`Link::host`].
#[derive(Clone, PartialEq, Eq)]
pub struct HostedLink {
    pub ssid: String,
    pub passphrase: String,
    /// This device's address on that network.
    pub address: std::net::Ipv4Addr,
    /// Prefix length of that network.
    pub prefix: u8,
    /// Channel frequency in MHz, if known.
    pub frequency: Option<u16>,
}

impl std::fmt::Debug for HostedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostedLink")
            .field("ssid", &self.ssid)
            .field("address", &self.address)
            .field("prefix", &self.prefix)
            .field("frequency", &self.frequency)
            .finish_non_exhaustive()
    }
}

/// Sets up a network between two devices that share none (Wi-Fi Direct),
/// see [`crate::link`].
///
/// The node decides when: it asks the device it wants to reach to host and
/// joins what it is told, or hosts when asked. Both calls may take seconds.
/// The node releases the link once no connection has used it for a while.
#[async_trait]
pub trait Link: Send + Sync + 'static {
    /// Short backend name, e.g. `"wifi-direct"`.
    fn name(&self) -> &'static str;

    /// Can this device host a network others join?
    fn can_host(&self) -> bool;

    /// Can this device join a network another device hosts?
    fn can_join(&self) -> bool;

    /// Is `ip` on a network this device is connected to right now (same
    /// subnet), i.e. directly reachable without a link?
    fn on_link(&self, ip: std::net::IpAddr) -> bool;

    /// Start hosting, or return the network already hosted. Resolves once
    /// others can join.
    async fn host(&self) -> Result<HostedLink>;

    /// Join the network another device hosts. Resolves once this device has
    /// an address on it.
    async fn join(&self, credentials: &crate::link::LinkCredentials) -> Result<()>;

    /// How long a link may go unused before the node releases it. The
    /// default suits Wi-Fi Direct; tests use less.
    fn idle_timeout(&self) -> std::time::Duration {
        crate::link::LINK_IDLE
    }

    /// Stop hosting and leave any joined network.
    async fn release(&self);
}

/// Convenience for backends: turn any displayable error into
/// [`Error::Transport`].
pub fn transport_error(err: impl std::fmt::Display) -> Error {
    Error::Transport(err.to_string())
}
