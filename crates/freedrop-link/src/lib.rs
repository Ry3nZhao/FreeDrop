//! Direct links for FreeDrop: a Wi-Fi network two devices set up between
//! themselves when they share none (S2b-2 in `docs/PROTOCOL.md`).
//!
//! The node decides when a link is needed and passes the credentials around
//! (see `freedrop_core::link`); the backends here only host or join the
//! network:
//!
//! * Windows hosts a Wi-Fi Direct group in "legacy" mode, which any Wi-Fi
//!   client - including an Android phone joining with the network name and
//!   passphrase - can join ([`platform_link`]). Joining is not implemented
//!   on Windows yet.
//! * On Android the Wi-Fi Direct API is a Java API; the application drives
//!   it and plugs in as a [`LinkDriver`], wrapped in a [`BridgedLink`].

pub mod bridge;
#[cfg(windows)]
mod winrt;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use freedrop_core::backend::Link;

pub use bridge::{BridgedLink, LinkDriver};

/// IPv4 addresses of the local interfaces with their prefix lengths,
/// loopback excluded.
pub fn local_ipv4() -> Vec<(Ipv4Addr, u8)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some((v4.ip, v4.prefixlen)),
            _ => None,
        })
        .collect()
}

/// Whether `ip` is in the subnet of `net`/`prefix`.
pub fn in_subnet(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    u32::from(ip) & mask == u32::from(net) & mask
}

/// Whether `ip` is on one of the networks this device is connected to now.
pub fn on_local_network(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            ip.is_loopback()
                || local_ipv4()
                    .into_iter()
                    .any(|(net, prefix)| in_subnet(ip, net, prefix))
        }
        // IPv6 is not used for QUIC yet.
        IpAddr::V6(_) => false,
    }
}

fn random_chars<const N: usize>(alphabet: &[u8]) -> String {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).expect("operating system RNG is unavailable");
    bytes
        .iter()
        .map(|b| char::from(alphabet[usize::from(*b) % alphabet.len()]))
        .collect()
}

/// A fresh network name. Wi-Fi Direct groups are called `DIRECT-xy...`.
pub fn random_ssid() -> String {
    format!(
        "DIRECT-{}-FreeDrop",
        random_chars::<2>(b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789")
    )
}

/// A fresh passphrase: 16 characters, about 90 bits.
pub fn random_passphrase() -> String {
    random_chars::<16>(b"abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789")
}

/// The link backend of this platform that needs nothing from the
/// application, if there is one.
pub fn platform_link() -> Option<Arc<dyn Link>> {
    #[cfg(windows)]
    {
        Some(Arc::new(winrt::WifiDirectHost::new()))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_subnets() {
        let ssid = random_ssid();
        assert!(ssid.starts_with("DIRECT-") && ssid.len() <= 32, "{ssid}");
        assert_eq!(random_passphrase().len(), 16);
        assert_ne!(random_passphrase(), random_passphrase());
        let net = Ipv4Addr::new(192, 168, 137, 1);
        assert!(in_subnet(Ipv4Addr::new(192, 168, 137, 9), net, 24));
        assert!(!in_subnet(Ipv4Addr::new(192, 168, 1, 9), net, 24));
        assert!(on_local_network(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!on_local_network("8.8.8.8".parse().unwrap()));
    }
}
