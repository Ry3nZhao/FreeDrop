//! Google Quick Share (formerly Nearby Share), over the local network.
//!
//! Rewritten in Rust after adityatelange/quickshare-cli-py (MIT); message
//! definitions from Google's `.proto` files (Apache-2.0). See
//! `docs/INTEROP.md` section 6.2.
//!
//! * Receiving: FreeDrop advertises itself on mDNS (`_FC9F5ED42C8A._tcp`)
//!   and accepts connections from phones.
//! * Sending: to devices that advertise on mDNS. Phones only start
//!   advertising after a Bluetooth LE "wake-up"; that part is not
//!   implemented yet (docs/INTEROP.md section 12).
//! * Security level C: the key agreement is anonymous; both screens show a
//!   four-digit code derived from it (`IncomingOffer::verification_code`,
//!   `InteropEvent::VerificationCode`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use mdns_sd::{ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::known::KnownPeers;
use crate::{
    Error, ExternalPeer, ExternalTransferId, InteropEvent, ModuleContext, Outcome, OutgoingItem,
    PeerKind, ProtocolId, Result, SecurityLevel, ShareProtocol,
};

pub mod advert;
pub mod crypto;
mod pb;
mod session;

#[derive(Clone, Debug)]
pub struct QuickShareConfig {
    /// Address and port of the TCP listener (port 0: any).
    pub bind: IpAddr,
    pub port: u16,
    /// Advertise and browse on mDNS. Tests turn this off and add devices
    /// with [`QuickShare::add_manual_peer`].
    pub mdns: bool,
    pub offer_timeout: Duration,
}

impl Default for QuickShareConfig {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 0,
            mdns: true,
            offer_timeout: Duration::from_secs(120),
        }
    }
}

pub struct QuickShare {
    config: QuickShareConfig,
    running: Mutex<Option<Running>>,
}

struct Running {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
    mdns: Option<(ServiceDaemon, String)>,
}

pub(crate) struct Shared {
    pub ctx: ModuleContext,
    pub config: QuickShareConfig,
    pub events: mpsc::Sender<InteropEvent>,
    pub known: KnownPeers,
    pub endpoint_id: String,
    pub endpoint_info: Vec<u8>,
    pub port: u16,
    pub peers: Mutex<HashMap<String, ExternalPeer>>,
    pub inbound: Mutex<HashMap<ExternalTransferId, CancellationToken>>,
    pub outbound: Mutex<HashMap<ExternalTransferId, CancellationToken>>,
    pub stop: CancellationToken,
}

impl Shared {
    pub fn emit(&self, event: InteropEvent) {
        let events = self.events.clone();
        tokio::spawn(async move {
            let _ = events.send(event).await;
        });
    }
}

/// The endpoint ID is kept across restarts so phones recognise the device.
fn load_endpoint_id(ctx: &ModuleContext) -> String {
    let path = ctx.state_dir.join("endpoint_id");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let id = text.trim();
        if id.len() == 4
            && id
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
        {
            return id.to_owned();
        }
    }
    let id = advert::random_endpoint_id();
    let _ = std::fs::create_dir_all(&ctx.state_dir);
    let _ = std::fs::write(&path, &id);
    id
}

impl QuickShare {
    pub fn new(config: QuickShareConfig) -> Self {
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

    pub fn port(&self) -> Option<u16> {
        self.shared().ok().map(|s| s.port)
    }

    pub fn endpoint_id(&self) -> Option<String> {
        self.shared().ok().map(|s| s.endpoint_id.clone())
    }

    /// Add a device by address (tests, or a device found some other way).
    pub fn add_manual_peer(
        &self,
        endpoint_id: &str,
        name: &str,
        addr: SocketAddr,
    ) -> Result<ExternalPeer> {
        let shared = self.shared()?;
        let peer = ExternalPeer {
            protocol: ProtocolId::QuickShare,
            key: endpoint_id.to_owned(),
            name: name.to_owned(),
            model: None,
            kind: PeerKind::Unknown,
            security: SecurityLevel::C,
            fingerprint: None,
            addrs: vec![addr],
            freedrop_marker: false,
            unsupported: None,
        };
        shared
            .peers
            .lock()
            .unwrap()
            .insert(endpoint_id.to_owned(), peer.clone());
        Ok(peer)
    }
}

async fn accept_loop(shared: Arc<Shared>, listener: tokio::net::TcpListener) {
    loop {
        let accepted = tokio::select! {
            _ = shared.stop.cancelled() => return,
            a = listener.accept() => a,
        };
        match accepted {
            Ok((tcp, remote)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    if let Err(err) = session::receive(shared, tcp, remote).await {
                        tracing::debug!("Quick Share: connection from {remote}: {err}");
                    }
                });
            }
            Err(err) => {
                tracing::debug!("Quick Share: accept failed: {err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

fn peer_from_service(shared: &Shared, service: &mdns_sd::ResolvedService) -> Option<ExternalPeer> {
    let endpoint_id = advert::parse_instance_name(&service.fullname)?;
    if endpoint_id == shared.endpoint_id {
        return None;
    }
    let info = service
        .txt_properties
        .get_property_val_str(advert::TXT_ENDPOINT_INFO)
        .and_then(advert::decode_txt)?;
    let (kind, name) = advert::parse_endpoint_info(&info)?;
    let addrs: Vec<SocketAddr> = service
        .addresses
        .iter()
        .filter_map(|a| match a {
            ScopedIp::V4(v4) => Some(SocketAddr::new(IpAddr::V4(*v4.addr()), service.port)),
            _ => None,
        })
        .collect();
    if addrs.is_empty() {
        return None;
    }
    Some(ExternalPeer {
        protocol: ProtocolId::QuickShare,
        name: name.unwrap_or_else(|| format!("Quick Share {endpoint_id}")),
        key: endpoint_id,
        model: None,
        kind,
        security: SecurityLevel::C,
        fingerprint: None,
        addrs,
        freedrop_marker: false,
        unsupported: None,
    })
}

async fn browse_loop(shared: Arc<Shared>, daemon: ServiceDaemon) {
    let receiver = match daemon.browse(advert::SERVICE_TYPE) {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!("Quick Share: cannot browse: {err}");
            return;
        }
    };
    // Instance full name -> endpoint ID, to report removals.
    let mut names: HashMap<String, String> = HashMap::new();
    loop {
        let event = tokio::select! {
            _ = shared.stop.cancelled() => break,
            e = receiver.recv_async() => match e { Ok(e) => e, Err(_) => break },
        };
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let Some(peer) = peer_from_service(&shared, &service) else {
                    continue;
                };
                names.insert(service.fullname.clone(), peer.key.clone());
                let changed = shared
                    .peers
                    .lock()
                    .unwrap()
                    .insert(peer.key.clone(), peer.clone())
                    .as_ref()
                    != Some(&peer);
                if changed {
                    let _ = shared.events.try_send(InteropEvent::PeerFound(peer));
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                if let Some(key) = names.remove(&fullname) {
                    shared.peers.lock().unwrap().remove(&key);
                    let _ = shared.events.try_send(InteropEvent::PeerLost {
                        protocol: ProtocolId::QuickShare,
                        key,
                    });
                }
            }
            _ => {}
        }
    }
    let _ = daemon.stop_browse(advert::SERVICE_TYPE);
}

#[async_trait]
impl ShareProtocol for QuickShare {
    fn id(&self) -> ProtocolId {
        ProtocolId::QuickShare
    }

    async fn start(&self, ctx: ModuleContext, events: mpsc::Sender<InteropEvent>) -> Result<()> {
        if self.running.lock().unwrap().is_some() {
            return Ok(());
        }
        let listener = tokio::net::TcpListener::bind((self.config.bind, self.config.port)).await?;
        let port = listener.local_addr()?.port();
        let endpoint_id = load_endpoint_id(&ctx);
        let endpoint_info = advert::endpoint_info(&ctx.device_name, ctx.device_kind);
        let known = KnownPeers::load(&ctx.state_dir.join("known.json"));
        let shared = Arc::new(Shared {
            ctx,
            config: self.config.clone(),
            events,
            known,
            endpoint_id,
            endpoint_info,
            port,
            peers: Mutex::new(HashMap::new()),
            inbound: Mutex::new(HashMap::new()),
            outbound: Mutex::new(HashMap::new()),
            stop: CancellationToken::new(),
        });
        let mut tasks = vec![tokio::spawn(accept_loop(shared.clone(), listener))];
        let mut mdns = None;
        if self.config.mdns {
            let daemon = ServiceDaemon::new().map_err(|e| Error::Protocol(e.to_string()))?;
            let instance = advert::instance_name(&shared.endpoint_id);
            let host = format!("fd-qs-{}.local.", shared.endpoint_id.to_ascii_lowercase());
            let txt = advert::encode_txt(&shared.endpoint_info);
            let info = ServiceInfo::new(
                advert::SERVICE_TYPE,
                &instance,
                &host,
                (),
                port,
                &[(advert::TXT_ENDPOINT_INFO, txt.as_str())][..],
            )
            .map_err(|e| Error::Protocol(e.to_string()))?
            .enable_addr_auto();
            let fullname = info.get_fullname().to_owned();
            daemon
                .register(info)
                .map_err(|e| Error::Protocol(e.to_string()))?;
            tasks.push(tokio::spawn(browse_loop(shared.clone(), daemon.clone())));
            mdns = Some((daemon, fullname));
        }
        *self.running.lock().unwrap() = Some(Running {
            shared,
            tasks,
            mdns,
        });
        Ok(())
    }

    async fn stop(&self) {
        let running = self.running.lock().unwrap().take();
        let Some(running) = running else { return };
        running.shared.stop.cancel();
        if let Some((daemon, fullname)) = running.mdns {
            if let Ok(done) = daemon.unregister(&fullname) {
                let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
            }
            let _ = daemon.shutdown();
        }
        for task in running.tasks {
            task.abort();
        }
    }

    async fn send(&self, peer: &str, items: Vec<OutgoingItem>) -> Result<ExternalTransferId> {
        let shared = self.shared()?;
        let entry = shared
            .peers
            .lock()
            .unwrap()
            .get(peer)
            .cloned()
            .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
        let addr = *entry
            .addrs
            .first()
            .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
        let transfer = ExternalTransferId::random();
        let token = shared.stop.child_token();
        shared
            .outbound
            .lock()
            .unwrap()
            .insert(transfer, token.clone());
        tokio::spawn(async move {
            let result = session::send(shared.clone(), transfer, addr, items, token).await;
            shared.outbound.lock().unwrap().remove(&transfer);
            let outcome = match result {
                Ok(()) => Outcome::Done { paths: Vec::new() },
                Err(Error::Declined) => Outcome::Declined,
                Err(Error::Cancelled) => Outcome::Cancelled,
                Err(err) => Outcome::Failed {
                    reason: err.to_string(),
                },
            };
            shared.emit(InteropEvent::Finished { transfer, outcome });
        });
        Ok(transfer)
    }

    async fn cancel(&self, transfer: ExternalTransferId) {
        let Ok(shared) = self.shared() else { return };
        if let Some(token) = shared.outbound.lock().unwrap().get(&transfer) {
            token.cancel();
        }
        if let Some(token) = shared.inbound.lock().unwrap().get(&transfer) {
            token.cancel();
        }
    }
}
