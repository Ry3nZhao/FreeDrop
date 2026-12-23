//! Apple AirDrop for FreeDrop, in "Everyone" mode (`docs/AIRDROP.md`).
//!
//! An [`ExternalProtocol`] adapter on top of [owly-airdrop] (MIT): its
//! sans-IO receiver runs in this crate's own connection loop, so that
//! received files go through the node's [`IncomingSink`] (name cleaning,
//! no overwriting, `.part` files) instead of owly's staging directory; its
//! sender driver sends.
//!
//! AirDrop runs over AWDL. This crate does not touch the radio: it needs an
//! IPv6 interface that carries AWDL, `awdl0`, which `freedrop-airdropd`
//! provides (Wintun on Windows, owly-radio on Linux). On Windows the
//! adapter asks the service for it over the control pipe while it needs it
//! (the send sheet is open, a send runs, or the device is visible to
//! everyone) and lets it go afterwards (module `service`). Without the
//! service or a supported card it reports itself unavailable and says why.
//!
//! [owly-airdrop]: https://github.com/t4t5/owly

mod receive;
mod send;
mod service;

pub use service::{PipeService, ServiceLink};

use std::collections::HashMap;
use std::io;
use std::net::{Ipv6Addr, SocketAddrV6};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use freedrop_core::external::{
    ExternalHost, ExternalPeer, ExternalProtocol, OutgoingOffer, PeerAuth, PeerCaps, Presence,
    ProtocolId, ProtocolState, SendOutcome, TransferCtl,
};
use freedrop_core::{DeviceKind, Error, Result};
use owly_airdrop::driver::mdns::{Mdns, Registration};
use owly_airdrop::driver::tls::Identity;
use owly_airdrop::proto::mdns::{BrowseEvent, RECEIVER_FLAGS, SUPPORTS_URL, Service, service_id};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

/// The port to receive on. Apple's own receivers use 8770; like nekodrop,
/// FreeDrop stays off it (`docs/AIRDROP.md` section 6.2, firewall rule).
pub const DEFAULT_PORT: u16 = 8771;
/// The interface `freedrop-airdropd` creates.
pub const AWDL_INTERFACE: &str = "awdl0";

/// Where AirDrop runs.
#[derive(Clone)]
pub enum Interface {
    /// Looked up by name when the adapter starts.
    Named(String),
    /// A fixed address and scope, e.g. `[::1]` with scope 0 in tests.
    Fixed { addr: Ipv6Addr, scope_id: u32 },
    /// Asked for from `freedrop-airdropd` while needed.
    Service(Arc<dyn ServiceLink>),
}

impl std::fmt::Debug for Interface {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Interface::Named(name) => f.debug_tuple("Named").field(name).finish(),
            Interface::Fixed { addr, scope_id } => f
                .debug_struct("Fixed")
                .field("addr", addr)
                .field("scope_id", scope_id)
                .finish(),
            Interface::Service(_) => f.write_str("Service"),
        }
    }
}

/// Where AirDrop runs by default: from the service on Windows, on an
/// `awdl0` that is already there elsewhere.
pub fn default_interface() -> Interface {
    if cfg!(windows) {
        Interface::Service(Arc::new(PipeService))
    } else {
        Interface::Named(AWDL_INTERFACE.into())
    }
}

#[derive(Clone, Debug)]
pub struct AirDropConfig {
    pub interface: Interface,
    /// TCP port to receive on; 0 picks one.
    pub port: u16,
    /// Announce and browse with mDNS on the interface. Off in tests.
    pub mdns: bool,
    /// Keeps the TLS identity (`<data>/interop/airdrop` in the apps).
    pub state_dir: PathBuf,
}

impl AirDropConfig {
    pub fn new(state_dir: PathBuf) -> Self {
        AirDropConfig {
            interface: default_interface(),
            port: DEFAULT_PORT,
            mdns: true,
            state_dir,
        }
    }
}

/// A receiver found by browsing.
#[derive(Clone, Debug)]
struct Target {
    addr: SocketAddrV6,
    flags: u32,
    /// Its certificate at `/Discover`; sends go to this one only.
    pin: send::Pin,
}

struct Receiving {
    name: String,
    /// The link it listens on.
    link: (Ipv6Addr, u32),
    addr: SocketAddrV6,
    stop: CancellationToken,
    /// Withdrawn when dropped.
    _registration: Option<Registration>,
}

struct Browsing {
    scope_id: u32,
    stop: CancellationToken,
}

#[derive(Default)]
struct State {
    targets: HashMap<String, Target>,
    receiving: Option<Receiving>,
    browsing: Option<Browsing>,
    /// Name to send under; the local device name once visible.
    name: Option<String>,
    /// What the node asked for: visible to everyone, the send sheet open.
    visible: bool,
    browse: bool,
    /// Sends running.
    sending: usize,
}

struct Shared {
    config: AirDropConfig,
    host: OnceLock<Arc<dyn ExternalHost>>,
    identity: OnceLock<Identity>,
    /// The AWDL interface's link-local address and scope, while there is one.
    link: watch::Sender<Option<(Ipv6Addr, u32)>>,
    /// What the card is needed for (module `service`).
    need: watch::Sender<service::Need>,
    /// Serialises bringing receiving and browsing in line.
    applying: tokio::sync::Mutex<()>,
    /// The conversation with the service.
    session: Mutex<Option<(CancellationToken, tokio::task::JoinHandle<()>)>>,
    /// Our service ID: mDNS instance name and `SenderID`.
    service_id: String,
    state: Mutex<State>,
}

/// The AirDrop adapter. Cheap to clone.
#[derive(Clone)]
pub struct AirDrop {
    shared: Arc<Shared>,
}

impl AirDrop {
    pub fn new(config: AirDropConfig) -> Self {
        let mut random = [0u8; 6];
        getrandom::fill(&mut random).expect("operating system RNG is unavailable");
        AirDrop {
            shared: Arc::new(Shared {
                config,
                host: OnceLock::new(),
                identity: OnceLock::new(),
                link: watch::Sender::new(None),
                need: watch::Sender::new(service::Need::default()),
                applying: tokio::sync::Mutex::new(()),
                session: Mutex::new(None),
                service_id: service_id(random),
                state: Mutex::default(),
            }),
        }
    }

    /// Ask the receiver at `addr` for its name and report it as a peer, as
    /// browsing would. For tests and for receivers that mDNS does not find.
    /// Returns its key.
    pub async fn add_receiver(&self, addr: SocketAddrV6, flags: u32) -> io::Result<Option<String>> {
        let key = format!("addr:{addr}");
        Ok(self
            .shared
            .clone()
            .resolve(key.clone(), addr, flags)
            .await?
            .then_some(key))
    }

    /// The address the receiver listens on while visible.
    pub fn receiving_addr(&self) -> Option<SocketAddrV6> {
        self.shared
            .state
            .lock()
            .unwrap()
            .receiving
            .as_ref()
            .map(|receiving| receiving.addr)
    }
}

impl Shared {
    fn host(&self) -> Option<&Arc<dyn ExternalHost>> {
        self.host.get()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn sender_name(&self) -> String {
        self.state()
            .name
            .clone()
            .unwrap_or_else(|| "FreeDrop".into())
    }

    /// `/Discover` the receiver at `addr` and report it under `key`.
    async fn resolve(
        self: Arc<Self>,
        key: String,
        addr: SocketAddrV6,
        flags: u32,
    ) -> io::Result<bool> {
        let Some((receiver, pin)) = send::discover(addr).await? else {
            return Ok(false);
        };
        self.state()
            .targets
            .insert(key.clone(), Target { addr, flags, pin });
        if let Some(host) = self.host() {
            host.peer_found(ExternalPeer {
                protocol: ProtocolId::AirDrop,
                key,
                name: clean_name(&receiver.computer_name),
                kind: kind_of(receiver.model_name.as_deref().unwrap_or_default()),
                model: receiver.model_name,
                caps: PeerCaps {
                    files: true,
                    folders: true,
                    text: false,
                    links: flags & SUPPORTS_URL != 0,
                },
                auth: PeerAuth::None,
            });
        }
        Ok(true)
    }

    fn report(&self, state: ProtocolState) {
        if let Some(host) = self.host() {
            host.state(ProtocolId::AirDrop, state);
        }
    }

    /// The card is needed while the send sheet is open or a send runs (to
    /// send) or while visible to everyone (to receive).
    fn update_need(&self) {
        let reason = {
            let state = self.state();
            if state.browse || state.sending > 0 {
                Some(service::Reason::Send)
            } else if state.visible {
                Some(service::Reason::Receive)
            } else {
                None
            }
        };
        self.need.send_if_modified(|now| {
            if now.reason == reason {
                return false;
            }
            if now.reason.is_none() {
                now.asks += 1;
            }
            now.reason = reason;
            true
        });
    }

    async fn set_link(self: &Arc<Self>, link: Option<(Ipv6Addr, u32)>) {
        self.link.send_if_modified(|now| {
            let changed = *now != link;
            *now = link;
            changed
        });
        self.apply().await;
    }

    /// Receive and browse on the link if asked to and there is one; stop
    /// where not.
    async fn apply(self: &Arc<Self>) {
        let _applying = self.applying.lock().await;
        let link = *self.link.borrow();
        let (visible, name, browse) = {
            let state = self.state();
            (state.visible, state.name.clone(), state.browse)
        };
        match (link, visible, name) {
            (Some(link), true, Some(name)) => {
                let same = self
                    .state()
                    .receiving
                    .as_ref()
                    .is_some_and(|receiving| receiving.name == name && receiving.link == link);
                if !same {
                    self.stop_receiving();
                    if let Err(err) = self.start_receiving(name, link).await {
                        warn!("AirDrop could not start receiving: {err}");
                        self.report(ProtocolState::Degraded {
                            reason: format!("cannot receive: {err}"),
                        });
                    }
                }
            }
            _ => self.stop_receiving(),
        }
        let scope = link
            .filter(|_| browse && self.config.mdns)
            .map(|(_, scope)| scope);
        let mut state = self.state();
        let current = state.browsing.as_ref().map(|browsing| browsing.scope_id);
        if current != scope {
            if let Some(old) = state.browsing.take() {
                old.stop.cancel();
            }
            if let Some(scope_id) = scope {
                let stop = CancellationToken::new();
                state.browsing = Some(Browsing {
                    scope_id,
                    stop: stop.clone(),
                });
                drop(state);
                tokio::spawn(self.clone().browse(scope_id, stop));
            }
        }
    }

    fn stop_receiving(&self) {
        if let Some(receiving) = self.state().receiving.take() {
            receiving.stop.cancel();
        }
    }

    async fn start_receiving(
        self: &Arc<Self>,
        name: String,
        link: (Ipv6Addr, u32),
    ) -> io::Result<()> {
        let (addr, scope_id) = link;
        let identity = self
            .identity
            .get()
            .ok_or_else(|| io::Error::other("not started"))?;
        let stop = CancellationToken::new();
        let bound = receive::start(
            self.clone(),
            SocketAddrV6::new(addr, self.config.port, 0, scope_id),
            identity,
            name.clone(),
            stop.clone(),
        )
        .await?;
        let registration = if self.config.mdns {
            let service = Service {
                instance: self.service_id.clone(),
                host: self.service_id.clone(),
                port: bound.port(),
                addr,
                flags: RECEIVER_FLAGS,
            };
            Some(Mdns::new(scope_id).register(service).await?)
        } else {
            None
        };
        self.state().receiving = Some(Receiving {
            name,
            link,
            addr: bound,
            stop,
            _registration: registration,
        });
        Ok(())
    }

    async fn browse(self: Arc<Self>, scope_id: u32, stop: CancellationToken) {
        let mut browse = match Mdns::new(scope_id).browse().await {
            Ok(browse) => browse,
            Err(err) => {
                warn!("AirDrop browsing failed: {err}");
                return;
            }
        };
        let mut seen = Vec::new();
        loop {
            let event = tokio::select! {
                _ = stop.cancelled() => break,
                event = browse.events.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            match event {
                BrowseEvent::Found(found) => {
                    let addr = SocketAddrV6::new(found.addr, found.port, 0, scope_id);
                    let key = found.instance.clone();
                    if !seen.contains(&key) {
                        seen.push(key.clone());
                    }
                    let shared = self.clone();
                    tokio::spawn(async move {
                        if let Err(err) = shared.resolve(key, addr, found.flags).await {
                            debug!("AirDrop /Discover of {addr} failed: {err}");
                        }
                    });
                }
                BrowseEvent::Lost(instance) => {
                    self.state().targets.remove(&instance);
                    if let Some(host) = self.host() {
                        host.peer_lost(ProtocolId::AirDrop, &instance);
                    }
                }
            }
        }
        // Not browsing any more: what was found goes stale.
        for key in seen {
            self.state().targets.remove(&key);
            if let Some(host) = self.host() {
                host.peer_lost(ProtocolId::AirDrop, &key);
            }
        }
    }
}

/// The interface's link-local address and scope.
fn find_link(interface: &Interface) -> io::Result<(Ipv6Addr, u32)> {
    match interface {
        Interface::Fixed { addr, scope_id } => Ok((*addr, *scope_id)),
        Interface::Service(_) => Err(io::Error::other("the service's interface is not fixed")),
        Interface::Named(name) => if_addrs::get_if_addrs()?
            .into_iter()
            .filter(|iface| iface.name == *name)
            .find_map(|iface| match iface.addr {
                if_addrs::IfAddr::V6(v6) if v6.ip.is_unicast_link_local() => {
                    Some((v6.ip, iface.index.unwrap_or(0)))
                }
                _ => None,
            })
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!(
                        "no {name} interface: AirDrop needs the FreeDrop AirDrop component and a \
                         supported Wi-Fi card"
                    ),
                )
            }),
    }
}

fn install_crypto_provider() {
    // Already installed (by the QUIC transport, say) is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[async_trait]
impl ExternalProtocol for AirDrop {
    fn id(&self) -> ProtocolId {
        ProtocolId::AirDrop
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()> {
        install_crypto_provider();
        let shared = &self.shared;
        // A fixed or named interface has to be there now; the service's
        // comes and goes.
        let link = match &shared.config.interface {
            Interface::Service(_) => None,
            other => Some(find_link(other).map_err(|e| Error::Transport(e.to_string()))?),
        };
        let dir = shared.config.state_dir.clone();
        let identity = tokio::task::spawn_blocking(move || Identity::load_or_generate(&dir))
            .await
            .map_err(|e| Error::InvalidState(e.to_string()))?
            .map_err(|e| Error::Storage(format!("AirDrop identity: {e}")))?;
        let _ = shared.identity.set(identity);
        let _ = shared.host.set(host.clone());
        match &shared.config.interface {
            Interface::Service(service) => {
                host.state(ProtocolId::AirDrop, ProtocolState::Starting);
                let stop = CancellationToken::new();
                let task = tokio::spawn(service::run(
                    shared.clone(),
                    service.clone(),
                    shared.need.subscribe(),
                    stop.clone(),
                ));
                *shared.session.lock().unwrap() = Some((stop, task));
            }
            _ => {
                shared.link.send_replace(link);
                host.state(ProtocolId::AirDrop, ProtocolState::Ready);
            }
        }
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        let shared = &self.shared;
        {
            let mut state = shared.state();
            match presence {
                Presence::Hidden => state.visible = false,
                Presence::Everyone { name, .. } => {
                    state.visible = true;
                    state.name = Some(name);
                }
            }
        }
        shared.update_need();
        shared.apply().await;
    }

    async fn set_browsing(&self, on: bool) {
        let shared = &self.shared;
        shared.state().browse = on;
        shared.update_need();
        shared.apply().await;
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> Result<SendOutcome> {
        let target = self
            .shared
            .state()
            .targets
            .get(peer)
            .cloned()
            .ok_or_else(|| Error::DeviceNotFound(peer.to_string()))?;
        // Keep the card while the transfer runs, even once the sheet closes.
        let _sending = Sending::new(&self.shared);
        send::send(
            &self.shared,
            target.addr,
            target.flags,
            target.pin,
            offer,
            ctl,
        )
        .await
    }

    async fn shutdown(&self) {
        let shared = &self.shared;
        {
            let mut state = shared.state();
            state.visible = false;
            state.browse = false;
        }
        shared.update_need();
        let session = shared.session.lock().unwrap().take();
        if let Some((stop, task)) = session {
            stop.cancel();
            // It tells the service to give the card back; do not hang on it.
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
        shared.set_link(None).await;
    }
}

/// One running send, counted while it lives.
struct Sending(Arc<Shared>);

impl Sending {
    fn new(shared: &Arc<Shared>) -> Self {
        shared.state().sending += 1;
        shared.update_need();
        Sending(shared.clone())
    }
}

impl Drop for Sending {
    fn drop(&mut self) {
        self.0.state().sending -= 1;
        self.0.update_need();
    }
}

/// The device kind an AirDrop model name stands for (`iPhone16,1`, ...).
fn kind_of(model: &str) -> DeviceKind {
    if model.starts_with("iPhone") || model.starts_with("iPod") {
        DeviceKind::Ios
    } else if model.starts_with("iPad") {
        DeviceKind::Ipados
    } else if model.starts_with("Mac") || model.starts_with("iMac") {
        DeviceKind::MacOs
    } else {
        DeviceKind::Unknown
    }
}

/// A peer-chosen name made safe to show: no control characters, bounded.
fn clean_name(raw: &str) -> String {
    let name: String = raw
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect::<String>()
        .trim()
        .to_string();
    if name.is_empty() {
        "AirDrop".into()
    } else {
        name
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_model_names() {
        assert_eq!(kind_of("iPhone16,1"), DeviceKind::Ios);
        assert_eq!(kind_of("iPad13,4"), DeviceKind::Ipados);
        assert_eq!(kind_of("MacBookPro18,3"), DeviceKind::MacOs);
        assert_eq!(kind_of("Linux"), DeviceKind::Unknown);
    }

    #[test]
    fn names_are_cleaned() {
        assert_eq!(clean_name(" Anna\u{7}'s iPhone "), "Anna's iPhone");
        assert_eq!(clean_name("\n"), "AirDrop");
        assert_eq!(clean_name(&"x".repeat(100)).len(), 64);
    }
}
