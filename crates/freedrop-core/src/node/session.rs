//! Connection setup: dialling, the `Hello` exchange and stream dispatch.

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncWrite};
use tracing::{debug, warn};

use super::{Inner, clip, pair, sync, transfer};
use crate::backend::{BiStream, ConnectOptions, Connection, PeerAddr};
use crate::beacon;
use crate::id::{DeviceId, PublicKey};
use crate::intro;
use crate::link::LinkSecret;
use crate::proto::{self, ErrorMsg, Hello, Message, close, errcode, kind};
use crate::{Error, Result};

/// Upper bound for connecting plus exchanging `Hello`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);
/// How long the side that sent the last message waits for the peer to close.
const LINGER: Duration = Duration::from_secs(3);
/// Upper bound for asking a device how to reach it. Side channels are slow:
/// a Bluetooth LE connection alone can take several seconds.
const INTRODUCTION_TIMEOUT: Duration = Duration::from_secs(15);
/// Why a device from before protocol version 2 is not reached over a side
/// channel. Shown to the user as the reason a send failed.
/// The UI recognises it by "older FreeDrop" and shows its own translation.
pub(crate) const LEGACY_REFUSED: &str = concat!(
    "this device runs an older FreeDrop (1.1 or earlier), ",
    "whose Bluetooth introduction is not encrypted, so it was refused. ",
    "Update FreeDrop on that device, or allow older devices in the settings"
);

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
    /// Highest protocol version the device announced.
    pub proto: u16,
}

impl Route {
    /// A new knock. Each is good for one attempt only, so every connection
    /// and every introduction takes its own.
    pub(crate) fn fresh_knock(&self) -> Option<Vec<u8>> {
        let (secret, nonce) = self.knock.as_ref()?;
        let server = self.expected.as_ref()?;
        Some(beacon::make_knock(secret, server, nonce).to_vec())
    }

    /// Build an introduction request. To a device that announced protocol
    /// version 2 or later: sealed to `secret`, with a knock bound to it.
    /// To an older one: the request it understands, a plain knock and no
    /// sealing key (it would not verify a bound knock).
    pub(crate) fn intro_request(
        &self,
        secret: &LinkSecret,
        link: Option<intro::LinkOffer>,
    ) -> intro::Request {
        if self.proto < SEALED_INTRO_VERSION {
            return intro::Request {
                knock: self.fresh_knock(),
                link,
                seal: None,
            };
        }
        let mut request = intro::Request {
            knock: None,
            link,
            seal: Some(secret.public()),
        };
        if let (Some((group_secret, nonce)), Some(server), Some(binding)) = (
            self.knock.as_ref(),
            self.expected.as_ref(),
            request.binding(),
        ) {
            request.knock =
                Some(beacon::make_bound_knock(group_secret, server, nonce, &binding).to_vec());
        }
        request
    }
}

/// First protocol version whose side channel introductions are sealed and
/// signed ([`intro::open_response`]).
pub(crate) const SEALED_INTRO_VERSION: u16 = 2;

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

    /// May we introduce ourselves to the device behind `route` at all? Not
    /// to devices from before protocol version 2 if the user said so.
    pub(crate) fn check_legacy(&self, route: &Route) -> Result<()> {
        if route.proto < SEALED_INTRO_VERSION && !self.lock().settings.allow_legacy_peers {
            return Err(Error::Protocol(LEGACY_REFUSED.into()));
        }
        Ok(())
    }

    /// Read the answer to an introduction request made with `secret`.
    ///
    /// A device that announced protocol version 2 or later must answer
    /// sealed and signed by the device the route expects; a plain answer
    /// from it means someone in between stripped the protection. Plain
    /// answers from older devices are accepted unless the user turned
    /// [`crate::Settings::allow_legacy_peers`] off. A plain refusal carries
    /// nothing and is always taken as one.
    pub(crate) fn open_introduction(
        &self,
        route: &Route,
        bytes: &[u8],
        secret: &LinkSecret,
    ) -> Result<intro::Response> {
        let opened = intro::open_response(bytes, secret, route.expected.as_ref())?;
        if opened.signer.is_none() && opened.response != intro::Response::Refused {
            if route.proto >= SEALED_INTRO_VERSION {
                warn!(
                    "unsealed introduction from a device that announced protocol {}",
                    route.proto
                );
                return Err(Error::Protocol(
                    "the Bluetooth introduction was not sealed although the device supports it \
                     (possible interference); not connecting"
                        .into(),
                ));
            }
            if !self.lock().settings.allow_legacy_peers {
                return Err(Error::Protocol(LEGACY_REFUSED.into()));
            }
            debug!("plain introduction from a device older than protocol {SEALED_INTRO_VERSION}");
        }
        Ok(opened.response)
    }

    /// Ask the device behind a route that has no dialable address how to
    /// reach it.
    async fn introduce(&self, route: &Route) -> Result<Vec<PeerAddr>> {
        self.check_legacy(route)?;
        let mut last = Error::Transport("no transport can reach this device".into());
        for introducer in &self.backends.introducers {
            for addr in route.addrs.iter().filter(|addr| introducer.supports(addr)) {
                let secret = LinkSecret::new();
                let request = route.intro_request(&secret, None);
                let asked = tokio::time::timeout(
                    INTRODUCTION_TIMEOUT,
                    introducer.ask(addr, &request.encode()),
                )
                .await
                .unwrap_or(Err(Error::Timeout));
                match asked.and_then(|response| self.open_introduction(route, &response, &secret)) {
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
