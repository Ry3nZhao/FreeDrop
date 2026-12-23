//! Google Quick Share (formerly Nearby Share), over the local network.
//!
//! Rewritten in Rust after adityatelange/quickshare-cli-py (MIT); message
//! definitions from Google's `.proto` files (Apache-2.0). See
//! `docs/INTEROP.md` section 6.2.
//!
//! * Receiving: while discoverable, FreeDrop advertises itself on mDNS
//!   (`_FC9F5ED42C8A._tcp`) and accepts connections from phones.
//! * Sending: to devices that advertise on mDNS. Phones only start
//!   advertising after a Bluetooth LE "wake-up"; that part is not
//!   implemented yet (`docs/INTEROP.md` section 12).
//! * Authentication: none. The key agreement is anonymous; both screens show
//!   a four-digit code derived from it (`PeerAuth::CompareCode`).

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_net::MdnsHub;
use mdns_sd::{ScopedIp, ServiceEvent, ServiceInfo};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::known::KnownPeers;
use crate::{
    Error, ExternalHost, ExternalPeer, ExternalProtocol, ModuleContext, OutgoingOffer, PeerCaps,
    Presence, ProtocolId, ProtocolState, Result, SendOutcome, TransferCtl, Visibility,
};

pub mod advert;
pub mod crypto;
mod pb;
mod session;

/// Quick Share takes files (with their folders), texts and links.
const CAPS: PeerCaps = PeerCaps::ALL;

#[derive(Clone, Debug)]
pub struct QuickShareConfig {
    /// Address and port of the TCP listener (port 0: any).
    pub bind: IpAddr,
    pub port: u16,
    /// Advertise and browse on mDNS (on the hub given to
    /// [`QuickShare::with_hub`], else on a responder of its own). Tests turn
    /// this off and add devices with [`QuickShare::add_manual_peer`].
    pub mdns: bool,
    /// How long an introduction waits for the host's answer at most (the
    /// host has its own, shorter limit).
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

/// The Quick Share adapter.
pub struct QuickShare {
    ctx: ModuleContext,
    config: QuickShareConfig,
    hub: Option<Arc<MdnsHub>>,
    visibility: Arc<Mutex<Visibility>>,
    running: Mutex<Option<Running>>,
}

struct Running {
    shared: Arc<Shared>,
    tasks: Vec<JoinHandle<()>>,
}

#[derive(Clone, Debug)]
pub(crate) struct PeerEntry {
    pub peer: ExternalPeer,
    pub addr: SocketAddr,
}

pub(crate) struct Shared {
    pub ctx: ModuleContext,
    pub config: QuickShareConfig,
    pub host: Arc<dyn ExternalHost>,
    pub known: KnownPeers,
    pub endpoint_id: String,
    pub port: u16,
    pub peers: Mutex<HashMap<String, PeerEntry>>,
    pub visibility: Arc<Mutex<Visibility>>,
    /// The mDNS responder and the full name of our registration, if any.
    pub mdns: Option<Arc<MdnsHub>>,
    /// The responder is ours alone (no hub was given): shut it down with us.
    pub owns_mdns: bool,
    pub registered: Mutex<Option<String>>,
    pub stop: CancellationToken,
}

impl Shared {
    pub fn discoverable(&self) -> bool {
        self.visibility.lock().unwrap().discoverable
    }

    /// Name and endpoint info as currently announced.
    pub fn announced(&self) -> (String, Vec<u8>) {
        let name = self.visibility.lock().unwrap().name.clone();
        let info = advert::endpoint_info(&name, self.ctx.device_kind);
        (name, info)
    }

    /// Register on mDNS while discoverable, withdraw otherwise.
    async fn update_registration(&self) {
        let Some(hub) = &self.mdns else { return };
        let old = self.registered.lock().unwrap().take();
        if let Some(fullname) = old {
            hub.unregister(&fullname).await;
        }
        if !self.discoverable() || self.stop.is_cancelled() {
            return;
        }
        let (_, info) = self.announced();
        let instance = advert::instance_name(&self.endpoint_id);
        let host = format!("fd-qs-{}.local.", self.endpoint_id.to_ascii_lowercase());
        let txt = advert::encode_txt(&info);
        let service = ServiceInfo::new(
            advert::SERVICE_TYPE,
            &instance,
            &host,
            (),
            self.port,
            &[(advert::TXT_ENDPOINT_INFO, txt.as_str())][..],
        );
        match service {
            Ok(service) => match hub.register(service.enable_addr_auto()) {
                Ok(fullname) => *self.registered.lock().unwrap() = Some(fullname),
                Err(err) => tracing::warn!("Quick Share: cannot advertise: {err}"),
            },
            Err(err) => tracing::warn!("Quick Share: cannot advertise: {err}"),
        }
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
    pub fn new(ctx: ModuleContext, config: QuickShareConfig) -> Self {
        Self::build(ctx, config, None)
    }

    /// Use the process's shared mDNS responder (`docs/EXTERNAL-PROTOCOLS.md`
    /// section 9).
    pub fn with_hub(ctx: ModuleContext, config: QuickShareConfig, hub: Arc<MdnsHub>) -> Self {
        Self::build(ctx, config, Some(hub))
    }

    fn build(ctx: ModuleContext, config: QuickShareConfig, hub: Option<Arc<MdnsHub>>) -> Self {
        let visibility = Arc::new(Mutex::new(Visibility::new(&ctx)));
        Self {
            ctx,
            config,
            hub,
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
        let mut peer = session::peer_from(endpoint_id, &[]);
        peer.name = name.to_owned();
        shared.peers.lock().unwrap().insert(
            endpoint_id.to_owned(),
            PeerEntry {
                peer: peer.clone(),
                addr,
            },
        );
        shared.host.peer_found(peer.clone());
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
                if !shared.discoverable() {
                    // Hidden: nobody may send to us.
                    drop(tcp);
                    continue;
                }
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

fn peer_from_service(shared: &Shared, service: &mdns_sd::ResolvedService) -> Option<PeerEntry> {
    let endpoint_id = advert::parse_instance_name(&service.fullname)?;
    if endpoint_id == shared.endpoint_id {
        return None;
    }
    let info = service
        .txt_properties
        .get_property_val_str(advert::TXT_ENDPOINT_INFO)
        .and_then(advert::decode_txt)?;
    advert::parse_endpoint_info(&info)?;
    let addr = service.addresses.iter().find_map(|a| match a {
        ScopedIp::V4(v4) => Some(SocketAddr::new(IpAddr::V4(*v4.addr()), service.port)),
        _ => None,
    })?;
    Some(PeerEntry {
        peer: session::peer_from(&endpoint_id, &info),
        addr,
    })
}

async fn browse_loop(shared: Arc<Shared>, hub: Arc<MdnsHub>) {
    let mut receiver = match hub.subscribe(advert::SERVICE_TYPE) {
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
            e = receiver.recv() => match e { Some(e) => e, None => break },
        };
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let Some(entry) = peer_from_service(&shared, &service) else {
                    continue;
                };
                names.insert(service.fullname.clone(), entry.peer.key.clone());
                let changed = shared
                    .peers
                    .lock()
                    .unwrap()
                    .insert(entry.peer.key.clone(), entry.clone())
                    .is_none_or(|old| old.peer != entry.peer || old.addr != entry.addr);
                if changed {
                    shared.host.peer_found(entry.peer);
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                if let Some(key) = names.remove(&fullname) {
                    shared.peers.lock().unwrap().remove(&key);
                    shared.host.peer_lost(ProtocolId::QuickShare, &key);
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl ExternalProtocol for QuickShare {
    fn id(&self) -> ProtocolId {
        ProtocolId::QuickShare
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> freedrop_core::Result<()> {
        if self.running.lock().unwrap().is_some() {
            return Ok(());
        }
        host.state(ProtocolId::QuickShare, ProtocolState::Starting);
        let started = async {
            let listener =
                tokio::net::TcpListener::bind((self.config.bind, self.config.port)).await?;
            let mdns = match (&self.hub, self.config.mdns) {
                (_, false) => None,
                (Some(hub), true) => Some((hub.clone(), false)),
                (None, true) => Some((MdnsHub::new()?, true)),
            };
            Ok::<_, Error>((listener, mdns))
        }
        .await;
        let (listener, mdns) = match started {
            Ok(s) => s,
            Err(err) => {
                host.state(
                    ProtocolId::QuickShare,
                    ProtocolState::Unavailable {
                        reason: err.to_string(),
                    },
                );
                return Err(err.into());
            }
        };
        let port = listener.local_addr()?.port();
        let shared = Arc::new(Shared {
            ctx: self.ctx.clone(),
            config: self.config.clone(),
            host: host.clone(),
            known: KnownPeers::load(&self.ctx.state_dir.join("known.json")),
            endpoint_id: load_endpoint_id(&self.ctx),
            port,
            peers: Mutex::new(HashMap::new()),
            visibility: self.visibility.clone(),
            owns_mdns: mdns.as_ref().is_some_and(|(_, own)| *own),
            mdns: mdns.map(|(hub, _)| hub),
            registered: Mutex::new(None),
            stop: CancellationToken::new(),
        });
        let mut tasks = vec![tokio::spawn(accept_loop(shared.clone(), listener))];
        if let Some(hub) = shared.mdns.clone() {
            tasks.push(tokio::spawn(browse_loop(shared.clone(), hub)));
        }
        shared.update_registration().await;
        *self.running.lock().unwrap() = Some(Running { shared, tasks });
        // Sending to phones needs the Bluetooth wake-up, not implemented yet.
        host.state(
            ProtocolId::QuickShare,
            ProtocolState::Degraded {
                reason: "phones are found only while their Quick Share is open".into(),
            },
        );
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        self.visibility.lock().unwrap().apply(&presence);
        if let Ok(shared) = self.shared() {
            shared.update_registration().await;
        }
    }

    async fn set_browsing(&self, on: bool) {
        // mDNS browsing reveals nothing about us; it runs all the time.
        self.visibility.lock().unwrap().browsing = on;
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> freedrop_core::Result<SendOutcome> {
        let shared = self.shared()?;
        let entry = shared
            .peers
            .lock()
            .unwrap()
            .get(peer)
            .cloned()
            .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
        Ok(session::send(shared, entry.addr, offer, ctl).await?)
    }

    async fn shutdown(&self) {
        let running = self.running.lock().unwrap().take();
        let Some(running) = running else { return };
        running.shared.stop.cancel();
        running.shared.update_registration().await;
        if let Some(hub) = &running.shared.mdns
            && running.shared.owns_mdns
        {
            hub.shutdown().await;
        }
        for task in running.tasks {
            task.abort();
        }
        running
            .shared
            .host
            .state(ProtocolId::QuickShare, ProtocolState::Off);
    }
}
