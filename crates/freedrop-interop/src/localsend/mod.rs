//! LocalSend protocol v2 (HTTPS only).
//!
//! Implemented from the public specification (`localsend/protocol`, v2.2);
//! no LocalSend code was used. What FreeDrop does and does not do is in
//! `docs/INTEROP.md` section 6.1:
//!
//! * discovery by UDP multicast on 224.0.0.167:53317, answering
//!   announcements with `POST /register`;
//! * receiving through the upload API on an HTTPS server, sending through
//!   the upload API as an HTTPS client that pins the receiver's fingerprint;
//! * no plain HTTP mode and no download API (both are unencrypted).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::known::KnownPeers;
use crate::{
    Error, ExternalPeer, ExternalTransferId, InteropEvent, ModuleContext, OutgoingItem, ProtocolId,
    Result, SecurityLevel, ShareProtocol,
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

/// How often FreeDrop announces itself while the module runs. Every LocalSend
/// device answers an announcement, which also refreshes our device list.
const ANNOUNCE_EVERY: Duration = Duration::from_secs(60);
/// A device that has not been heard of for this long is reported lost.
const PEER_TTL: Duration = Duration::from_secs(200);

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
    /// How long an incoming offer waits for the user.
    pub offer_timeout: Duration,
}

impl Default for LocalSendConfig {
    fn default() -> Self {
        Self {
            port: DEFAULT_PORT,
            multicast_group: DEFAULT_MULTICAST,
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            multicast: true,
            offer_timeout: Duration::from_secs(120),
        }
    }
}

/// The LocalSend module.
pub struct LocalSend {
    config: LocalSendConfig,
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
    pub events: mpsc::Sender<InteropEvent>,
    pub known: KnownPeers,
    /// Port the HTTPS server actually listens on.
    pub port: u16,
    pub peers: Mutex<HashMap<String, PeerEntry>>,
    /// The one incoming session LocalSend allows at a time.
    pub inbound: Mutex<Option<Arc<server::Inbound>>>,
    pub outbound: Mutex<HashMap<ExternalTransferId, CancellationToken>>,
    pub stop: CancellationToken,
}

#[derive(Clone, Debug)]
pub(crate) struct PeerEntry {
    pub info: DeviceInfo,
    pub addr: SocketAddr,
    pub last_seen: Instant,
}

impl Shared {
    /// What FreeDrop says about itself.
    pub fn self_info(&self, announce: Option<bool>) -> DeviceInfo {
        DeviceInfo {
            alias: self.ctx.device_name.clone(),
            version: model::VERSION.into(),
            device_model: Some("FreeDrop".into()),
            device_type: Some(model::device_type_for(self.ctx.device_kind).into()),
            fingerprint: self.identity.fingerprint.clone(),
            port: Some(self.port),
            protocol: Some("https".into()),
            download: Some(false),
            announce,
            freedrop: Some(1),
        }
    }

    /// Normalised peer key for a fingerprint.
    pub fn key_of(fingerprint: &str) -> String {
        fingerprint.to_ascii_uppercase()
    }

    pub fn is_self(&self, fingerprint: &str) -> bool {
        tls::same_fingerprint(fingerprint, &self.identity.fingerprint)
    }

    /// Record a device; reports it when it is new or changed.
    pub fn remember_peer(&self, key: String, info: DeviceInfo, addr: SocketAddr) {
        if self.is_self(&key) || key.is_empty() {
            return;
        }
        let changed = {
            let mut peers = self.peers.lock().unwrap();
            let entry = PeerEntry {
                info: info.clone(),
                addr,
                last_seen: Instant::now(),
            };
            match peers.insert(key.clone(), entry) {
                Some(old) => old.info != info || old.addr != addr,
                None => true,
            }
        };
        if changed {
            let peer = self.external_peer(&key, &info, addr);
            let _ = self.events.try_send(InteropEvent::PeerFound(peer));
        }
    }

    pub fn external_peer(&self, key: &str, info: &DeviceInfo, addr: SocketAddr) -> ExternalPeer {
        let https = info.is_https();
        ExternalPeer {
            protocol: ProtocolId::LocalSend,
            key: key.to_owned(),
            name: info.alias.clone(),
            model: info.device_model.clone(),
            kind: info.kind(),
            security: if https {
                SecurityLevel::B
            } else {
                SecurityLevel::D
            },
            fingerprint: https.then(|| key.to_owned()),
            addrs: vec![addr],
            freedrop_marker: info.freedrop.is_some(),
            unsupported: (!https).then(|| "unencrypted HTTP mode".to_owned()),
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
        let lost: Vec<String> = {
            let mut peers = self.peers.lock().unwrap();
            let now = Instant::now();
            let lost: Vec<String> = peers
                .iter()
                .filter(|(_, p)| now.duration_since(p.last_seen) > PEER_TTL)
                .map(|(k, _)| k.clone())
                .collect();
            for key in &lost {
                peers.remove(key);
            }
            lost
        };
        for key in lost {
            let _ = self.events.try_send(InteropEvent::PeerLost {
                protocol: ProtocolId::LocalSend,
                key,
            });
        }
    }

    pub fn emit(&self, event: InteropEvent) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let _ = events.send(event).await;
        });
    }
}

impl LocalSend {
    pub fn new(config: LocalSendConfig) -> Self {
        Self {
            config,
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

    /// Mark a known device as auto-accepted (or not).
    pub fn set_auto_accept(&self, key: &str, auto_accept: bool) -> Result<bool> {
        Ok(self.shared()?.known.set_auto_accept(key, auto_accept))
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
impl ShareProtocol for LocalSend {
    fn id(&self) -> ProtocolId {
        ProtocolId::LocalSend
    }

    async fn start(&self, ctx: ModuleContext, events: mpsc::Sender<InteropEvent>) -> Result<()> {
        if self.running.lock().unwrap().is_some() {
            return Ok(());
        }
        let identity = tls::Identity::load_or_create(&ctx.state_dir)?;
        let listener = tokio::net::TcpListener::bind((self.config.bind, self.config.port)).await?;
        let port = listener.local_addr()?.port();
        let known = KnownPeers::load(&ctx.state_dir.join("known.json"));
        let shared = Arc::new(Shared {
            ctx,
            config: self.config.clone(),
            identity,
            events,
            known,
            port,
            peers: Mutex::new(HashMap::new()),
            inbound: Mutex::new(None),
            outbound: Mutex::new(HashMap::new()),
            stop: CancellationToken::new(),
        });
        let mut tasks = vec![tokio::spawn(server::serve(shared.clone(), listener))];
        if self.config.multicast {
            let socket = discovery::open(&shared)?;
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
                if housekeeping.config.multicast {
                    discovery::announce(&housekeeping).await;
                }
            }
        }));
        *self.running.lock().unwrap() = Some(Running { shared, tasks });
        Ok(())
    }

    async fn stop(&self) {
        let running = self.running.lock().unwrap().take();
        if let Some(running) = running {
            running.shared.stop.cancel();
            for token in running.shared.outbound.lock().unwrap().values() {
                token.cancel();
            }
            server::cancel_inbound(&running.shared, "module stopped");
            for task in running.tasks {
                task.abort();
            }
        }
    }

    async fn send(&self, peer: &str, items: Vec<OutgoingItem>) -> Result<ExternalTransferId> {
        let shared = self.shared()?;
        client::send(shared, peer, items).await
    }

    async fn cancel(&self, transfer: ExternalTransferId) {
        let Ok(shared) = self.shared() else { return };
        if let Some(token) = shared.outbound.lock().unwrap().get(&transfer) {
            token.cancel();
            return;
        }
        server::cancel_inbound_transfer(&shared, transfer);
    }
}
