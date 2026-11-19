//! Network backends for FreeDrop.
//!
//! * [`MdnsDiscovery`] - finds devices on the local network with mDNS/DNS-SD.
//! * [`QuicTransport`] - QUIC (TLS 1.3) connections authenticated with the
//!   devices' long-term keys.
//!
//! Both implement the backend traits of `freedrop-core`, which are
//! re-exported here as [`Discovery`] and [`Transport`]. Further backends
//! (Bluetooth LE discovery, Wi-Fi Direct transport, ...) implement the same
//! traits and are handed to the node next to these.

pub mod mdns;
pub mod quic;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

pub use freedrop_core::backend::{Connection, Discovery, Transport};
use freedrop_core::{Backends, Node, Profile, ProfileConfig, Result};
pub use mdns::MdnsDiscovery;
pub use quic::QuicTransport;

/// Network options for [`start_node`].
#[derive(Clone, Debug)]
pub struct NetConfig {
    /// UDP port for QUIC; 0 picks a free port.
    pub port: u16,
    /// Local address to bind to.
    pub bind: IpAddr,
}

impl Default for NetConfig {
    fn default() -> Self {
        NetConfig {
            port: 0,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        }
    }
}

/// Open the profile and start a node with the standard backends (mDNS and
/// QUIC). Must be called from within a Tokio runtime.
pub async fn start_node(profile: ProfileConfig, net: NetConfig) -> Result<Node> {
    let profile = Profile::open(profile)?;
    let transport = QuicTransport::bind(profile.identity(), SocketAddr::new(net.bind, net.port))?;
    let discovery = MdnsDiscovery::new()?;
    Node::start(
        profile,
        Backends {
            discoveries: vec![std::sync::Arc::new(discovery)],
            transports: vec![transport],
        },
    )
    .await
}
