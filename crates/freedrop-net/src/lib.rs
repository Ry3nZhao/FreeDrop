//! Network backends for FreeDrop.
//!
//! * [`MdnsDiscovery`] - finds devices on the local network with mDNS/DNS-SD.
//! * `dnssd::DnsSdDiscovery` (Apple platforms) - the same through the
//!   system's DNS-SD service; used on iOS, where applications may not send
//!   multicast themselves.
//! * [`QuicTransport`] - QUIC (TLS 1.3) connections authenticated with the
//!   devices' long-term keys.
//! * [`MdnsHub`] - one mDNS responder shared with the external protocols.
//!
//! Bluetooth LE discovery lives in the crate `freedrop-ble` and is added by
//! [`start_node`] on request.
//!
//! All implement the backend traits of `freedrop-core`, which are
//! re-exported here as [`Discovery`] and [`Transport`]. Further backends
//! (Bluetooth LE discovery, Wi-Fi Direct transport, ...) implement the same
//! traits and are handed to the node next to these.

#[cfg(target_vendor = "apple")]
#[allow(unsafe_code)]
pub mod dnssd;
pub mod hub;
pub mod mdns;
pub mod quic;

use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::Arc;

pub use freedrop_core::backend::{Connection, Discovery, Transport};
use freedrop_core::{Backends, Node, Profile, ProfileConfig, Result};
pub use hub::MdnsHub;
pub use mdns::MdnsDiscovery;
pub use quic::QuicTransport;

/// Network options for [`start_node`].
#[derive(Clone)]
pub struct NetConfig {
    /// UDP port for QUIC; 0 picks a free port.
    pub port: u16,
    /// Local address to bind to. The default `[::]` serves IPv4 and IPv6
    /// with one dual-stack socket, or IPv4 alone where that is not possible
    /// (see [`QuicTransport::bind`]).
    pub bind: IpAddr,
    /// Also announce and look for devices over Bluetooth LE. Off by default
    /// until it has been tried out on real devices.
    pub ble: bool,
    /// Switches Bluetooth LE discovery on and off while the node runs and
    /// sets its expiry time; keep a clone to do so. Only matters with `ble`.
    /// The default is on, with the default expiry time.
    pub ble_control: freedrop_ble::BleControl,
    /// Look for devices with mDNS. On by default; off is for testing other
    /// discovery backends on a network where mDNS would find devices first.
    pub mdns: bool,
    /// Shared mDNS responder, when external protocols (Quick Share, ...)
    /// run in the same process; `None` gives FreeDrop a responder of its own.
    pub mdns_hub: Option<Arc<MdnsHub>>,
    /// Backends that set up a network between devices that share none
    /// (Wi-Fi Direct). Supplied by the application; none by default.
    pub links: Vec<Arc<dyn freedrop_core::backend::Link>>,
    /// Other vendors' protocols (AirDrop, LocalSend, ...). Supplied by the
    /// application; none by default.
    pub external: Vec<Arc<dyn freedrop_core::external::ExternalProtocol>>,
}

impl std::fmt::Debug for NetConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetConfig")
            .field("port", &self.port)
            .field("bind", &self.bind)
            .field("ble", &self.ble)
            .field("ble_control", &self.ble_control)
            .field("mdns", &self.mdns)
            .field("mdns_hub", &self.mdns_hub.is_some())
            .field(
                "links",
                &self
                    .links
                    .iter()
                    .map(|link| link.name())
                    .collect::<Vec<_>>(),
            )
            .field(
                "external",
                &self
                    .external
                    .iter()
                    .map(|protocol| protocol.id().as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            port: 0,
            bind: IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            ble: false,
            ble_control: freedrop_ble::BleControl::default(),
            mdns: true,
            mdns_hub: None,
            links: Vec::new(),
            external: Vec::new(),
        }
    }
}

/// Open the profile and start a node with the standard backends (mDNS and
/// QUIC, plus Bluetooth LE discovery if asked for and available). Must be
/// called from within a Tokio runtime.
pub async fn start_node(profile: ProfileConfig, net: NetConfig) -> Result<Node> {
    let profile = Profile::open(profile)?;
    let transport = QuicTransport::bind(profile.identity(), SocketAddr::new(net.bind, net.port))?;
    let mut discoveries: Vec<Arc<dyn Discovery>> = Vec::new();
    if net.mdns {
        // iOS only lets applications with a special entitlement use
        // multicast sockets; the system's DNS-SD service needs none.
        #[cfg(target_os = "ios")]
        discoveries.push(Arc::new(dnssd::DnsSdDiscovery::new()?));
        #[cfg(not(target_os = "ios"))]
        {
            let mdns = match &net.mdns_hub {
                Some(hub) => MdnsDiscovery::with_hub(hub.clone()),
                None => MdnsDiscovery::new()?,
            };
            discoveries.push(Arc::new(mdns));
        }
    }
    let mut introducers = Vec::new();
    if net.ble {
        match freedrop_ble::BleDiscovery::new() {
            Ok(ble) => {
                // Devices seen over Bluetooth only are asked for their
                // network address over Bluetooth, too.
                introducers.push(ble.introducer());
                discoveries.push(Arc::new(freedrop_ble::Gated::new(
                    ble,
                    net.ble_control.clone(),
                )));
            }
            Err(err) => tracing::warn!("continuing without Bluetooth LE discovery: {err}"),
        }
    }
    Node::start(
        profile,
        Backends {
            discoveries,
            transports: vec![transport],
            introducers,
            links: net.links.clone(),
            external: net.external.clone(),
        },
    )
    .await
}
