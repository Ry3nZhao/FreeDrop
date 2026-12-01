//! Connection setup: dialling, the `Hello` exchange and stream dispatch.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tracing::debug;

use super::{Inner, clip, pair, sync, transfer};
use crate::backend::{BiStream, ConnectOptions, Connection, PeerAddr};
use crate::beacon;
use crate::id::{DeviceId, PublicKey};
use crate::intro;
use crate::proto::{self, ErrorMsg, Hello, Message, close, errcode, kind};
use crate::{Error, Result};

/// Upper bound for connecting plus exchanging `Hello`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);
/// How long the side that sent the last message waits for the peer to close.
const LINGER: Duration = Duration::from_secs(3);
/// Upper bound for asking a device how to reach it. Side channels are slow:
/// a Bluetooth LE connection alone can take several seconds.
const INTRODUCTION_TIMEOUT: Duration = Duration::from_secs(15);

/// One way to reach a device.
#[derive(Clone, Debug)]
pub(crate) struct Route {
    /// Key of the sighting this route was derived from.
    pub key: String,
    pub addrs: Vec<PeerAddr>,
    pub expected: Option<DeviceId>,
    /// What knocks are made from: the group secret that recognised the
    /// device and the nonce of its beacon.
    pub knock: Option<([u8; 32], [u8; beacon::NONCE_LEN])>,
}

impl Route {
    /// A new knock. Each is good for one attempt only, so every connection
    /// and every introduction takes its own.
    pub(crate) fn fresh_knock(&self) -> Option<Vec<u8>> {
        let (secret, nonce) = self.knock.as_ref()?;
        let server = self.expected.as_ref()?;
        Some(beacon::make_knock(secret, server, nonce).to_vec())
    }
}

/// An established connection after the `Hello` exchange.
pub(crate) struct Session {
    pub conn: Arc<dyn Connection>,
    pub peer: PublicKey,
    pub peer_id: DeviceId,
    pub hello: Hello,
    /// Negotiated protocol version.
    #[allow(dead_code)]
    pub version: u16,
    /// Our sending half of the control stream.
    control: tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
}

impl Session {
    /// Send a connection level notification on the control stream.
    pub(crate) async fn send_control<M: Message>(&self, message: &M) -> Result<()> {
        let mut control = self.control.lock().await;
        proto::send(&mut *control, message).await
    }

    /// Does the peer advertise this capability?
    pub(crate) fn has_cap(&self, cap: &str) -> bool {
        self.hello.caps.iter().any(|c| c == cap)
    }

    /// The peer's self-reported name, cleaned for display.
    pub(crate) fn display_name(&self) -> String {
        crate::store::clean_device_name(&self.hello.name)
            .unwrap_or_else(|_| format!("Device {}", self.peer_id.short()))
    }
}

/// Pick the protocol version both sides speak.
pub(crate) fn negotiate(mine: &Hello, theirs: &Hello) -> Result<u16> {
    let version = mine.v_max.min(theirs.v_max);
    if version < mine.v_min || version < theirs.v_min {
        return Err(Error::Version {
            peer_min: theirs.v_min,
            peer_max: theirs.v_max,
        });
    }
    Ok(version)
}

/// Give the peer a moment to read our last message and close.
pub(crate) async fn linger(conn: &dyn Connection) {
    let _ = tokio::time::timeout(LINGER, conn.closed()).await;
}

/// Process connection level notifications arriving on the control stream.
/// Messages this build does not know are ignored, which lets newer peers add
/// notifications without breaking older ones.
fn spawn_control_reader(
    inner: Arc<Inner>,
    peer: DeviceId,
    mut recv: Box<dyn AsyncRead + Send + Unpin>,
) {
    tokio::spawn(async move {
        while let Ok(frame) = proto::read_frame(&mut recv).await {
            match frame.kind {
                kind::CLIPBOARD_ANNOUNCE => match frame.decode() {
                    Ok(announce) => clip::on_announce(&inner, peer, announce).await,
                    Err(err) => debug!("bad clipboard announcement from {}: {err}", peer.short()),
                },
                other => debug!("ignoring control message 0x{other:04x}"),
            }
        }
    });
}

impl Inner {
    /// Connect to a device that is currently visible.
    pub(crate) async fn connect_device(self: &Arc<Self>, id: &DeviceId) -> Result<Session> {
        let routes = {
            let st = self.lock();
            self.routes_to(&st, id)
        };
        if routes.is_empty() {
            return Err(Error::Offline);
        }
        // Routes that need an introduction first are slower; keep them for
        // when nothing else works.
        let (direct, indirect): (Vec<Route>, Vec<Route>) =
            routes.into_iter().partition(|route| self.dialable(route));
        let routes = [direct, indirect].concat();
        let mut last = Error::Offline;
        for route in &routes {
            match self.connect_route(route).await {
                Ok(session) => return Ok(session),
                Err(err) => last = err,
            }
        }
        Err(last)
    }

    /// Does the route have an address a transport can dial as it is?
    fn dialable(&self, route: &Route) -> bool {
        route.addrs.iter().any(|addr| {
            self.backends
                .transports
                .iter()
                .any(|transport| transport.supports(addr))
        })
    }

    /// Ask the device behind a route that has no dialable address how to
    /// reach it.
    async fn introduce(&self, route: &Route) -> Result<Vec<PeerAddr>> {
        let mut last = Error::Transport("no transport can reach this device".into());
        for introducer in &self.backends.introducers {
            for addr in route.addrs.iter().filter(|addr| introducer.supports(addr)) {
                let request = intro::Request {
                    knock: route.fresh_knock(),
                    link: None,
                };
                let asked = tokio::time::timeout(
                    INTRODUCTION_TIMEOUT,
                    introducer.ask(addr, &request.encode()),
                )
                .await
                .unwrap_or(Err(Error::Timeout));
                match asked.and_then(|response| intro::Response::decode(&response)) {
                    Ok(intro::Response::Reachable(addrs)) => {
                        debug!("{} introduced {addrs:?}", introducer.name());
                        return Ok(addrs.into_iter().map(PeerAddr::Quic).collect());
                    }
                    Ok(intro::Response::Link(_)) => {
                        last = Error::Protocol("unasked link answer".into());
                    }
                    Ok(intro::Response::Refused) => {
                        last = Error::Transport("the device refused the introduction".into());
                    }
                    Err(err) => {
                        debug!("introduction over {} failed: {err}", introducer.name());
                        last = err;
                    }
                }
            }
        }
        Err(last)
    }

    /// Connect along one route and greet the peer.
    pub(crate) async fn connect_route(self: &Arc<Self>, route: &Route) -> Result<Session> {
        let result = self.connect_route_inner(route).await;
        if matches!(result, Err(Error::Transport(_) | Error::Timeout)) {
            // The announcement may be stale (device left without saying
            // goodbye); ask the discovery backends to re-check it.
            for discovery in &self.backends.discoveries {
                discovery.suspect(&route.key).await;
            }
        }
        result
    }

    async fn connect_route_inner(self: &Arc<Self>, route: &Route) -> Result<Session> {
        let introduced;
        let mut via_link = false;
        let candidates = if self.dialable(route) {
            &route.addrs
        } else {
            let mut addrs = self.introduce(route).await?;
            if self.wants_link(&addrs) {
                // No network in common: make one (S2b-2).
                addrs = self.link_route(route).await?;
                via_link = true;
            } else if addrs.is_empty() {
                return Err(Error::Transport("the device is not on any network".into()));
            }
            introduced = addrs;
            &introduced
        };
        let attempt = async {
            let mut last = Error::Transport("no transport can reach this device".into());
            for transport in &self.backends.transports {
                let addrs: Vec<PeerAddr> = candidates
                    .iter()
                    .filter(|addr| transport.supports(addr))
                    .cloned()
                    .collect();
                if addrs.is_empty() {
                    continue;
                }
                let options = ConnectOptions {
                    expected_peer: route.expected,
                    knock: route.fresh_knock(),
                };
                match transport.connect(&addrs, options).await {
                    Ok(conn) => {
                        if via_link {
                            self.hold_link(&conn);
                        }
                        return self.greet(conn).await;
                    }
                    Err(err) => last = err,
                }
            }
            Err(last)
        };
        tokio::time::timeout(HANDSHAKE_TIMEOUT, attempt)
            .await
            .unwrap_or(Err(Error::Timeout))
    }

    /// Initiator side of the `Hello` exchange.
    async fn greet(self: &Arc<Self>, conn: Arc<dyn Connection>) -> Result<Session> {
        let mine = self.hello();
        let mut control = conn.open_stream().await?;
        proto::send(&mut control.send, &mine).await?;
        let theirs: Hello = proto::recv(&mut control.recv).await?;
        let version = match negotiate(&mine, &theirs) {
            Ok(version) => version,
            Err(err) => {
                conn.close(close::PROTOCOL, "no common protocol version");
                return Err(err);
            }
        };
        let peer = conn.peer_key();
        let peer_id = peer.device_id();
        spawn_control_reader(self.clone(), peer_id, control.recv);
        self.note_peer(&peer_id, &theirs);
        Ok(Session {
            conn,
            peer,
            peer_id,
            hello: theirs,
            version,
            control: tokio::sync::Mutex::new(control.send),
        })
    }

    /// Responder side: greet, then serve the streams the peer opens.
    pub(crate) async fn handle_incoming(self: Arc<Self>, conn: Arc<dyn Connection>) {
        if self.over_link(&conn) {
            self.hold_link(&conn);
        }
        let mine = self.hello();
        let greeting = async {
            let mut control = conn.accept_stream().await?;
            let theirs: Hello = proto::recv(&mut control.recv).await?;
            match negotiate(&mine, &theirs) {
                Ok(version) => {
                    proto::send(&mut control.send, &mine).await?;
                    Ok((control, theirs, version))
                }
                Err(err) => {
                    let _ = proto::send(
                        &mut control.send,
                        &ErrorMsg::new(errcode::VERSION, "no common protocol version"),
                    )
                    .await;
                    Err(err)
                }
            }
        };
        let (control, hello, version) =
            match tokio::time::timeout(HANDSHAKE_TIMEOUT, greeting).await {
                Ok(Ok(greeted)) => greeted,
                Ok(Err(err)) => {
                    debug!("incoming connection from {} failed: {err}", conn.remote());
                    conn.close(close::PROTOCOL, "handshake failed");
                    return;
                }
                Err(_) => {
                    conn.close(close::PROTOCOL, "handshake timed out");
                    return;
                }
            };
        let peer = conn.peer_key();
        let peer_id = peer.device_id();
        spawn_control_reader(self.clone(), peer_id, control.recv);
        self.note_peer(&peer_id, &hello);
        let session = Arc::new(Session {
            conn,
            peer,
            peer_id,
            hello,
            version,
            control: tokio::sync::Mutex::new(control.send),
        });

        loop {
            let stream = tokio::select! {
                _ = self.shutdown.cancelled() => break,
                stream = session.conn.accept_stream() => match stream {
                    Ok(stream) => stream,
                    Err(_) => break,
                },
            };
            tokio::spawn(self.clone().handle_stream(session.clone(), stream));
        }
    }

    /// Dispatch one peer-initiated stream by its first frame.
    async fn handle_stream(self: Arc<Self>, session: Arc<Session>, mut stream: BiStream) {
        let frame = match proto::read_frame(&mut stream.recv).await {
            Ok(frame) => frame,
            Err(err) => {
                debug!("stream from {} ended early: {err}", session.peer_id.short());
                return;
            }
        };
        let outcome = match frame.kind {
            kind::TRANSFER_OFFER => match frame.decode() {
                Ok(offer) => {
                    transfer::receive(self.clone(), session.clone(), stream, offer).await;
                    Ok(())
                }
                Err(err) => Err(err),
            },
            kind::PAIR_START => match frame.decode() {
                Ok(start) => {
                    pair::host(self.clone(), session.clone(), stream, start).await;
                    Ok(())
                }
                Err(err) => Err(err),
            },
            kind::CLIPBOARD_FETCH => match frame.decode() {
                Ok(request) => {
                    clip::serve_fetch(self.clone(), session.clone(), stream, request).await;
                    Ok(())
                }
                Err(err) => Err(err),
            },
            kind::GROUP_SYNC => match frame.decode() {
                Ok(request) => {
                    sync::respond(self.clone(), session.clone(), stream, request).await;
                    Ok(())
                }
                Err(err) => Err(err),
            },
            other => {
                // Unknown request types get a polite refusal so that newer
                // peers can fall back.
                let _ = proto::send(
                    &mut stream.send,
                    &ErrorMsg::new(
                        errcode::UNSUPPORTED,
                        format!("unknown request 0x{other:04x}"),
                    ),
                )
                .await;
                Ok(())
            }
        };
        if let Err(err) = outcome {
            debug!("bad request from {}: {err}", session.peer_id.short());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::DeviceKind;

    fn hello(v_min: u16, v_max: u16) -> Hello {
        Hello {
            v_min,
            v_max,
            name: "x".into(),
            kind: DeviceKind::Linux,
            caps: vec![],
        }
    }

    #[test]
    fn version_negotiation() {
        assert_eq!(negotiate(&hello(1, 1), &hello(1, 1)).unwrap(), 1);
        assert_eq!(negotiate(&hello(1, 3), &hello(2, 5)).unwrap(), 3);
        assert_eq!(negotiate(&hello(1, 5), &hello(1, 2)).unwrap(), 2);
        assert!(negotiate(&hello(1, 1), &hello(2, 3)).is_err());
        assert!(negotiate(&hello(3, 4), &hello(1, 2)).is_err());
    }
}
