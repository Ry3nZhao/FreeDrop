//! LocalSend protocol v2 (HTTPS only).
//!
//! Implemented from the public specification (`localsend/protocol`, v2.2);
//! no LocalSend code was used. What FreeDrop does and does not do is in
//! `docs/INTEROP.md` section 6.1:
//!
//! * discovery by UDP multicast on 224.0.0.167:53317, answering
//!   announcements with `POST /register` while discoverable;
//! * receiving through the upload API on an HTTPS server, sending through
//!   the upload API as an HTTPS client that pins the receiver's fingerprint;
//! * no plain HTTP mode and no download API (both are unencrypted);
//! * devices that say they are FreeDrop devices are not listed: FreeDrop
//!   devices talk FreeDrop's own protocol to each other.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::known::KnownPeers;
use crate::{
    Error, ExternalHost, ExternalPeer, ExternalProtocol, ModuleContext, OutgoingOffer, PeerAuth,
    PeerCaps, Presence, ProtocolId, ProtocolState, Result, SendOutcome, TransferCtl, Visibility,
};

mod client;
mod discovery;
pub mod model;
mod server;
pub mod tls;

use model::DeviceInfo;

/// Default port for both the multicast group and the HTTPS server.
pub const DEFAULT_PORT: u16 = 53317;
/// Default multicast group.
pub const DEFAULT_MULTICAST: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);

/// How often FreeDrop announces itself while discoverable or browsing.
/// Every LocalSend device answers an announcement, which also refreshes our
/// device list.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);
/// A device that has not been heard of for this long is reported lost.
const PEER_TTL: Duration = Duration::from_secs(200);

/// What LocalSend devices accept: files, folders (as `folder/file` names)
/// and texts; links travel as texts.
const CAPS: PeerCaps = PeerCaps::ALL;

#[derive(Clone, Debug)]
pub struct LocalSendConfig {
    /// Port of the HTTPS server (and of the multicast group).
    pub port: u16,
    pub multicast_group: Ipv4Addr,
    /// Address the HTTPS server listens on.
    pub bind: IpAddr,
    /// Join the multicast group and announce. Tests turn this off and add
    /// devices by address instead.
    pub multicast: bool,
    /// Mark announcements as FreeDrop's (`"freedrop":1`), so other FreeDrop
    /// devices skip this one here and use FreeDrop's own protocol. Tests turn
    /// it off to play a plain LocalSend device.
    pub freedrop_marker: bool,
}

impl Default for LocalSendConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            multicast_group: DEFAULT_MULTICAST,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            multicast: true,
            freedrop_marker: true,
        }
    }
}

/// The LocalSend adapter.
pub struct LocalSend {
    ctx: ModuleContext,
    config: LocalSendConfig,
    visibility: Arc<Mutex<Visibility>>,
    running: Mutex<Option<Running>>,
}

struct Running {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

/// State shared by the server, the discovery loop and outgoing transfers.
pub(crate) struct Shared {
    pub ctx: ModuleContext,
    pub config: LocalSendConfig,
    pub identity: tls::Identity,
    pub host: Arc<dyn ExternalHost>,
    pub known: KnownPeers,
    /// Port the HTTPS server actually listens on.
    pub port: u16,
    pub peers: Mutex<HashMap<String, PeerEntry>>,
    /// The one incoming session LocalSend allows at a time.
    pub inbound: Mutex<Option<Arc<server::Inbound>>>,
    pub visibility: Arc<Mutex<Visibility>>,
    pub stop: CancellationToken,
}

#[derive(Clone, Debug)]
pub(crate) struct PeerEntry {
    pub info: DeviceInfo,
    pub addr: SocketAddr,
    pub last_seen: Instant,
}

/// Devices FreeDrop lists and sends to: HTTPS, and not FreeDrop itself.
fn usable(info: &DeviceInfo) -> bool {
    info.is_https() && info.freedrop.is_none()
}

impl Shared {
    pub fn discoverable(&self) -> bool {
        self.visibility.lock().unwrap().discoverable
    }

    /// What FreeDrop says about itself.
    pub fn self_info(&self, announce: Option<bool>) -> DeviceInfo {
        DeviceInfo {
            alias: self.visibility.lock().unwrap().name.clone(),
            version: model::VERSION.into(),
            device_model: Some("FreeDrop".into()),
            device_type: Some(model::device_type_for(self.ctx.device_kind).into()),
            fingerprint: self.identity.fingerprint.clone(),
            port: Some(self.port),
            protocol: Some("https".into()),
            download: Some(false),
            announce,
            freedrop: self.config.freedrop_marker.then_some(1),
        }
    }

    /// Normalised peer key for a fingerprint.
    pub fn key_of(fingerprint: &str) -> String {
        fingerprint.to_ascii_uppercase()
    }

    pub fn is_self(&self, fingerprint: &str) -> bool {
        tls::same_fingerprint(fingerprint, &self.identity.fingerprint)
    }

    /// Record a device; reports it to the host when it is new or changed
    /// and FreeDrop can talk to it.
    pub fn remember_peer(&self, key: String, info: DeviceInfo, addr: SocketAddr) {
        if self.is_self(&key) || key.is_empty() {
            return;
        }
        let (changed, was_usable) = {
            let mut peers = self.peers.lock().unwrap();
            let entry = PeerEntry {
                info: info.clone(),
                addr,
                last_seen: Instant::now(),
            };
            match peers.insert(key.clone(), entry) {
                Some(old) => (old.info != info || old.addr != addr, usable(&old.info)),
                None => (true, false),
            }
        };
        if !changed {
            return;
        }
        if usable(&info) {
            self.host.peer_found(external_peer(&key, &info));
        } else if was_usable {
            self.host.peer_lost(ProtocolId::LocalSend, &key);
        }
    }

    /// The key of the device that announced itself from `ip`, if exactly one did.
    pub fn key_for_ip(&self, ip: IpAddr) -> Option<String> {
        let peers = self.peers.lock().unwrap();
        let mut found = peers.iter().filter(|(_, p)| p.addr.ip() == ip);
        let first = found.next()?;
        found.next().is_none().then(|| first.0.clone())
    }

    /// Report devices not heard of for a while as lost.
    fn expire_peers(&self) {
        let lost: Vec<(String, bool)> = {
            let mut peers = self.peers.lock().unwrap();
            let now = Instant::now();
            let lost: Vec<(String, bool)> = peers
                .iter()
                .filter(|(_, p)| now.duration_since(p.last_seen) > PEER_TTL)
                .map(|(k, p)| (k.clone(), usable(&p.info)))
                .collect();
            for (key, _) in &lost {
                peers.remove(key);
            }
            lost
        };
        for (key, reported) in lost {
            if reported {
                self.host.peer_lost(ProtocolId::LocalSend, &key);
            }
        }
    }
}

/// A LocalSend device as the host sees it. HTTPS devices are pinned to the
/// certificate fingerprint they announce (trust on first use).
pub(crate) fn external_peer(key: &str, info: &DeviceInfo) -> ExternalPeer {
    ExternalPeer {
        protocol: ProtocolId::LocalSend,
        key: key.to_owned(),
        name: info.alias.clone(),
        kind: info.kind(),
        model: info.device_model.clone(),
        caps: CAPS,
        auth: PeerAuth::Pinned,
    }
}

impl LocalSend {
    pub fn new(ctx: ModuleContext, config: LocalSendConfig) -> Self {
        let visibility = Arc::new(Mutex::new(Visibility::new(&ctx)));
        Self {
            ctx,
            config,
            visibility,
            running: Mutex::new(None),
        }
    }

    fn shared(&self) -> Result<Arc<Shared>> {
        self.running
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.shared.clone())
            .ok_or(Error::NotRunning)
    }

    /// The port the HTTPS server listens on (useful when configured as 0).
    pub fn port(&self) -> Option<u16> {
        self.shared().ok().map(|s| s.port)
    }

    /// This device's fingerprint, for the settings page.
    pub fn fingerprint(&self) -> Option<String> {
        self.shared().ok().map(|s| s.identity.fingerprint.clone())
    }

    /// Add a device by address (for networks without multicast): registers
    /// with it over HTTPS, trusting the certificate it presents on first use.
    pub async fn add_by_address(&self, addr: SocketAddr) -> Result<ExternalPeer> {
        let shared = self.shared()?;
        client::register(&shared, addr, None).await
    }

    /// Ask every device on the network to answer (the "refresh" button).
    pub async fn announce(&self) -> Result<()> {
        let shared = self.shared()?;
        if shared.config.multicast {
            discovery::announce(&shared).await;
        }
        Ok(())
    }
}

#[async_trait]
impl ExternalProtocol for LocalSend {
    fn id(&self) -> ProtocolId {
        ProtocolId::LocalSend
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> freedrop_core::Result<()> {
        if self.running.lock().unwrap().is_some() {
            return Ok(());
        }
        host.state(ProtocolId::LocalSend, ProtocolState::Starting);
        let started = async {
            let identity = tls::Identity::load_or_create(&self.ctx.state_dir)?;
            let listener =
                tokio::net::TcpListener::bind((self.config.bind, self.config.port)).await?;
            let port = listener.local_addr()?.port();
            let socket = if self.config.multicast {
                Some(discovery::open(&self.config)?)
            } else {
                None
            };
            Ok::<_, Error>((identity, listener, port, socket))
        }
        .await;
        let (identity, listener, port, socket) = match started {
            Ok(s) => s,
            Err(err) => {
                host.state(
                    ProtocolId::LocalSend,
                    ProtocolState::Unavailable {
                        reason: err.to_string(),
                    },
                );
                return Err(err.into());
            }
        };
        let shared = Arc::new(Shared {
            ctx: self.ctx.clone(),
            config: self.config.clone(),
            identity,
            host: host.clone(),
            known: KnownPeers::load(&self.ctx.state_dir.join("known.json")),
            port,
            peers: Mutex::new(HashMap::new()),
            inbound: Mutex::new(None),
            visibility: self.visibility.clone(),
            stop: CancellationToken::new(),
        });
        let mut tasks = vec![tokio::spawn(server::serve(shared.clone(), listener))];
        if let Some(socket) = socket {
            tasks.push(tokio::spawn(discovery::run(shared.clone(), socket)));
        }
        let housekeeping = shared.clone();
        tasks.push(tokio::spawn(async move {
            let mut tick = tokio::time::interval(ANNOUNCE_EVERY);
            tick.tick().await;
            loop {
                tokio::select! {
                    _ = housekeeping.stop.cancelled() => break,
                    _ = tick.tick() => {}
                }
                housekeeping.expire_peers();
                server::expire_idle_inbound(&housekeeping);
                let visible = {
                    let v = housekeeping.visibility.lock().unwrap();
                    v.discoverable || v.browsing
                };
                if housekeeping.config.multicast && visible {
                    discovery::announce(&housekeeping).await;
                }
            }
        }));
        *self.running.lock().unwrap() = Some(Running { shared, tasks });
        host.state(ProtocolId::LocalSend, ProtocolState::Ready);
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        let now_visible = {
            let mut v = self.visibility.lock().unwrap();
            let was = v.discoverable;
            v.apply(&presence);
            v.discoverable && !was
        };
        if let Ok(shared) = self.shared() {
            if !shared.discoverable() {
                server::cancel_inbound(&shared, "no longer visible").await;
            } else if now_visible && shared.config.multicast {
                discovery::announce(&shared).await;
            }
        }
    }

    async fn set_browsing(&self, on: bool) {
        self.visibility.lock().unwrap().browsing = on;
        if on && let Ok(shared) = self.shared() {
            // Scanning means announcing ourselves: everyone answers that.
            if shared.config.multicast {
                discovery::announce(&shared).await;
            }
        }
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> freedrop_core::Result<SendOutcome> {
        let shared = self.shared()?;
        Ok(client::send(shared, peer, offer, ctl).await?)
    }

    async fn shutdown(&self) {
        let running = self.running.lock().unwrap().take();
        if let Some(running) = running {
            running.shared.stop.cancel();
            server::cancel_inbound(&running.shared, "LocalSend was turned off").await;
            // Wait until each task is gone, so its listening socket is closed and the port can be
            // used again as soon as this returns (turning LocalSend straight back on).
            for task in &running.tasks {
                task.abort();
            }
            for task in running.tasks {
                let _ = task.await;
            }
            running
                .shared
                .host
                .state(ProtocolId::LocalSend, ProtocolState::Off);
        }
    }
}
