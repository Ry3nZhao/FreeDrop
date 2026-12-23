//! Multicast discovery (specification section 3.1).

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;

use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use super::model::DeviceInfo;
use super::{LocalSendConfig, Shared};
use crate::Result;

/// Largest datagram read; announcements are a few hundred bytes.
const MAX_DATAGRAM: usize = 8 * 1024;

/// IPv4 addresses of the interfaces that can carry multicast.
fn interfaces() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.ip() {
            IpAddr::V4(v4) if !v4.is_link_local() => Some(v4),
            _ => None,
        })
        .collect()
}

/// Bind the multicast port and join the group on every interface.
pub(crate) fn open(config: &LocalSendConfig) -> Result<UdpSocket> {
    let group = config.multicast_group;
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(unix, not(any(target_os = "solaris", target_os = "illumos"))))]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, config.port).into())?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(1)?;
    let mut joined = 0;
    for iface in interfaces() {
        match socket.join_multicast_v4(&group, &iface) {
            Ok(()) => joined += 1,
            Err(err) => tracing::debug!("LocalSend: cannot join {group} on {iface}: {err}"),
        }
    }
    if joined == 0 {
        socket.join_multicast_v4(&group, &Ipv4Addr::UNSPECIFIED)?;
    }
    socket.set_nonblocking(true)?;
    Ok(UdpSocket::from_std(socket.into())?)
}

/// Send `info` to the group on every interface.
async fn multicast(shared: &Shared, info: &DeviceInfo) {
    let payload = serde_json::to_vec(info).expect("serialisable");
    let target = SocketAddr::from((shared.config.multicast_group, shared.config.port));
    for iface in interfaces() {
        let attempt = (|| -> std::io::Result<std::net::UdpSocket> {
            let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
            s.set_multicast_if_v4(&iface)?;
            s.set_multicast_ttl_v4(1)?;
            s.set_multicast_loop_v4(true)?;
            s.bind(&SocketAddrV4::new(iface, 0).into())?;
            s.set_nonblocking(true)?;
            Ok(s.into())
        })();
        let Ok(std_socket) = attempt else { continue };
        let Ok(socket) = UdpSocket::from_std(std_socket) else {
            continue;
        };
        if let Err(err) = socket.send_to(&payload, target).await {
            tracing::debug!("LocalSend: announce on {iface} failed: {err}");
        }
    }
}

/// Ask everyone to answer.
pub(crate) async fn announce(shared: &Shared) {
    multicast(shared, &shared.self_info(Some(true))).await;
}

pub(crate) async fn run(shared: Arc<Shared>, socket: UdpSocket) {
    if shared.discoverable() {
        announce(&shared).await;
    }
    let mut buf = vec![0u8; MAX_DATAGRAM];
    loop {
        let received = tokio::select! {
            _ = shared.stop.cancelled() => return,
            r = socket.recv_from(&mut buf) => r,
        };
        let (n, from) = match received {
            Ok(r) => r,
            Err(err) => {
                tracing::debug!("LocalSend: multicast receive failed: {err}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let Ok(info) = serde_json::from_slice::<DeviceInfo>(&buf[..n]) else {
            continue;
        };
        if shared.is_self(&info.fingerprint) || info.alias.is_empty() {
            continue;
        }
        let port = info.port.unwrap_or(shared.config.port);
        let addr = SocketAddr::new(from.ip(), port);
        let key = Shared::key_of(&info.fingerprint);
        // Answering tells the asker about us: only while discoverable.
        let wants_answer = info.announce == Some(true) && shared.discoverable();
        let https = info.is_https();
        shared.remember_peer(key.clone(), info, addr);
        if wants_answer {
            let shared = shared.clone();
            tokio::spawn(async move {
                // Answer over HTTPS, pinned to the fingerprint just announced;
                // fall back to a multicast answer (also how we answer devices
                // in HTTP mode, which we never connect to).
                let answered = https
                    && super::client::register(&shared, addr, Some(&key))
                        .await
                        .is_ok();
                if !answered {
                    multicast(&shared, &shared.self_info(Some(false))).await;
                }
            });
        }
    }
}
