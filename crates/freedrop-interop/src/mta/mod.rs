//! MTA (互传联盟, the Mutual Transmission Alliance): file sharing with the
//! phones of Xiaomi, OPPO, vivo, OnePlus, realme, Meizu and the other
//! members, without any app on the phone. See `docs/INTEROP.md` section 6.4.
//!
//! Every transfer needs Bluetooth LE (advertising, a GATT service, a GATT
//! client) and a Wi-Fi Direct group, which differ per platform and are
//! supplied as a [`Radio`]. Without one the module reports itself as
//! unavailable. Everything above the radio, from the key exchange to the
//! ZIP stream, is here and is tested over loopback with a simulated radio.
//!
//! Security level D: the key exchange over Bluetooth is anonymous and the
//! HTTPS certificate is made up per transfer, so anyone in range could be
//! the other side. The UI says so, and every offer needs confirmation.

pub mod radio;
pub mod session;
#[cfg(windows)]
pub mod winrt;
pub mod wire;
pub mod zip;

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use self::wire::{Advert, DeviceInfo, EphemeralKey, P2pInfo};
use crate::{
    DeviceKind, Error, ExternalHost, ExternalPeer, ExternalProtocol, ModuleContext, OutgoingOffer,
    PeerAuth, PeerCaps, Presence, ProtocolId, ProtocolState, Result, SendOutcome, TransferCtl,
    Visibility,
};

/// Phones keep only file names: folders are expanded by the host, texts
/// arrive as `.txt` files (CatShare also shows them as text).
pub const CAPS: PeerCaps = PeerCaps {
    files: true,
    folders: false,
    text: false,
    links: false,
};

/// A phone seen advertising.
#[derive(Clone, Debug)]
pub struct Sighting {
    /// What the radio needs to connect to it (a Bluetooth address).
    pub handle: String,
    pub advert: Advert,
}

/// A Wi-Fi Direct group we opened or joined. Dropping `lease` closes or
/// leaves it.
pub struct Group {
    pub ssid: String,
    pub psk: String,
    /// Our MAC address in the group, `02:00:00:00:00:00` if unknown.
    pub mac: String,
    /// The group owner's address: ours when we opened it.
    pub owner: IpAddr,
    pub lease: Box<dyn Send + Sync>,
}

/// Serves the current status characteristic.
pub type StatusFn = Arc<dyn Fn() -> Vec<u8> + Send + Sync>;
/// Turns the status read from a phone into what to write back.
pub type WriteFn = Box<dyn FnOnce(&[u8]) -> Result<Vec<u8>> + Send>;

/// The platform's Bluetooth LE and Wi-Fi Direct, as MTA needs them.
#[async_trait]
pub trait Radio: Send + Sync {
    /// Advertise `advert` ([`wire::ADV_SERVICE_UUID`] with its service data)
    /// and serve the GATT service: reads of the status characteristic get
    /// `status()`, each complete write to the P2P characteristic goes to
    /// `writes`. `None` stops both. A later call replaces an earlier one.
    async fn advertise(
        &self,
        advert: Option<Advert>,
        status: StatusFn,
        writes: mpsc::UnboundedSender<Vec<u8>>,
    ) -> Result<()>;
    /// Report phones advertising [`wire::ADV_SERVICE_UUID`] to `found`, or
    /// stop with `None`.
    async fn scan(&self, found: Option<mpsc::UnboundedSender<Sighting>>) -> Result<()>;
    /// Connect to `handle`, read its status characteristic, write what
    /// `write` makes of it to the P2P characteristic, disconnect.
    async fn exchange(&self, handle: &str, write: WriteFn) -> Result<()>;
    /// Open a group for a phone to join (we send).
    async fn open_group(&self, prefer_5ghz: bool) -> Result<Group>;
    /// Join a phone's group (we receive).
    async fn join_group(&self, ssid: &str, psk: &str) -> Result<Group>;
    /// What this radio cannot do that MTA expects, for the status line.
    fn limits(&self) -> Option<&'static str> {
        None
    }
}

#[derive(Clone, Debug)]
pub struct MtaConfig {
    /// How long the phone's user may take to accept.
    pub offer_timeout: Duration,
    /// A phone not seen for this long is gone.
    pub peer_timeout: Duration,
}

impl Default for MtaConfig {
    fn default() -> Self {
        Self {
            offer_timeout: Duration::from_secs(60),
            peer_timeout: Duration::from_secs(15),
        }
    }
}

pub(crate) struct PeerEntry {
    pub handle: String,
    pub advert: Advert,
    pub seen: Instant,
}

pub(crate) struct Shared {
    pub host: Arc<dyn ExternalHost>,
    pub radio: Arc<dyn Radio>,
    pub config: MtaConfig,
    pub visibility: Mutex<Visibility>,
    /// Our two random advert bytes, also `senderId` in offers.
    pub sender_id: String,
    /// The key behind the status characteristic; replaced after every use.
    key: Mutex<Option<EphemeralKey>>,
    public: Mutex<String>,
    pub peers: Mutex<HashMap<String, PeerEntry>>,
    receiving: AtomicBool,
    stop: CancellationToken,
}

impl Shared {
    fn rotate_key(&self) -> Option<EphemeralKey> {
        let fresh = EphemeralKey::generate().ok();
        let public = fresh
            .as_ref()
            .map(|k| k.public().to_owned())
            .unwrap_or_default();
        *self.public.lock().unwrap() = public;
        std::mem::replace(&mut *self.key.lock().unwrap(), fresh)
    }

    fn status(&self) -> Vec<u8> {
        let public = self.public.lock().unwrap().clone();
        serde_json::to_vec(&DeviceInfo {
            state: 0,
            key: (!public.is_empty()).then_some(public),
            mac: wire::PLACEHOLDER_MAC.into(),
            cat_share: None,
        })
        .expect("serializable")
    }

    fn advert(&self) -> Advert {
        Advert {
            sender_id: self.sender_id.clone(),
            name: self.visibility.lock().unwrap().name.clone(),
            brand: None,
            supports_5ghz: true,
        }
    }

    fn external_peer(key: &str, advert: &Advert) -> ExternalPeer {
        ExternalPeer {
            protocol: ProtocolId::Oppo,
            key: key.to_owned(),
            name: advert.name.clone(),
            kind: DeviceKind::Android,
            model: advert.brand.and_then(wire::brand_name).map(str::to_owned),
            caps: CAPS,
            auth: PeerAuth::None,
        }
    }
}

struct Running {
    shared: Arc<Shared>,
    writes: mpsc::UnboundedSender<Vec<u8>>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
    scan: Option<tokio::task::JoinHandle<()>>,
}

/// The MTA module.
pub struct Mta {
    ctx: ModuleContext,
    config: MtaConfig,
    radio: Option<Arc<dyn Radio>>,
    running: tokio::sync::Mutex<Option<Running>>,
}

impl Mta {
    /// `radio` is the platform's Bluetooth and Wi-Fi Direct; `None` where
    /// there is none yet.
    pub fn new(ctx: ModuleContext, config: MtaConfig, radio: Option<Arc<dyn Radio>>) -> Self {
        Self {
            ctx,
            config,
            radio,
            running: tokio::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl ExternalProtocol for Mta {
    fn id(&self) -> ProtocolId {
        ProtocolId::Oppo
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> freedrop_core::Result<()> {
        let Some(radio) = self.radio.clone() else {
            return Err(Error::Unsupported(
                "needs Bluetooth LE and Wi-Fi Direct support that this build does not have yet"
                    .into(),
            )
            .into());
        };
        let mut running = self.running.lock().await;
        if running.is_some() {
            return Ok(());
        }
        let shared = Arc::new(Shared {
            host: host.clone(),
            radio,
            config: self.config.clone(),
            visibility: Mutex::new(Visibility::new(&self.ctx)),
            sender_id: crate::random_hex(2),
            key: Mutex::new(None),
            public: Mutex::new(String::new()),
            peers: Mutex::new(HashMap::new()),
            receiving: AtomicBool::new(false),
            stop: CancellationToken::new(),
        });
        shared.rotate_key();
        let (writes, rx) = mpsc::unbounded_channel();
        let tasks = vec![
            tokio::spawn(write_loop(shared.clone(), rx)),
            tokio::spawn(expire_loop(shared.clone())),
        ];
        let limits = shared.radio.limits();
        *running = Some(Running {
            shared,
            writes,
            tasks,
            scan: None,
        });
        host.state(
            ProtocolId::Oppo,
            match limits {
                Some(reason) => ProtocolState::Degraded {
                    reason: reason.into(),
                },
                None => ProtocolState::Ready,
            },
        );
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        let running = self.running.lock().await;
        let Some(running) = running.as_ref() else {
            return;
        };
        let shared = &running.shared;
        let discoverable = {
            let mut v = shared.visibility.lock().unwrap();
            v.apply(&presence);
            v.discoverable
        };
        let status: StatusFn = {
            let weak = Arc::downgrade(shared);
            Arc::new(move || weak.upgrade().map(|s| s.status()).unwrap_or_default())
        };
        let advert = discoverable.then(|| shared.advert());
        if let Err(err) = shared
            .radio
            .advertise(advert, status, running.writes.clone())
            .await
        {
            warn!("MTA: cannot advertise: {err}");
            shared.host.state(
                ProtocolId::Oppo,
                ProtocolState::Degraded {
                    reason: format!("cannot be found: {err}"),
                },
            );
        }
    }

    async fn set_browsing(&self, on: bool) {
        let mut running = self.running.lock().await;
        let Some(running) = running.as_mut() else {
            return;
        };
        let shared = running.shared.clone();
        shared.visibility.lock().unwrap().browsing = on;
        if let Some(task) = running.scan.take() {
            task.abort();
        }
        if !on {
            let _ = shared.radio.scan(None).await;
            let gone: Vec<String> = shared
                .peers
                .lock()
                .unwrap()
                .drain()
                .map(|(k, _)| k)
                .collect();
            for key in gone {
                shared.host.peer_lost(ProtocolId::Oppo, &key);
            }
            return;
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<Sighting>();
        if let Err(err) = shared.radio.scan(Some(tx)).await {
            warn!("MTA: cannot scan: {err}");
            return;
        }
        running.scan = Some(tokio::spawn(async move {
            while let Some(sighting) = rx.recv().await {
                let key = sighting.advert.sender_id.clone();
                let changed = {
                    let mut peers = shared.peers.lock().unwrap();
                    let changed = peers
                        .get(&key)
                        .is_none_or(|p| p.advert != sighting.advert || p.handle != sighting.handle);
                    peers.insert(
                        key.clone(),
                        PeerEntry {
                            handle: sighting.handle,
                            advert: sighting.advert.clone(),
                            seen: Instant::now(),
                        },
                    );
                    changed
                };
                if changed {
                    shared
                        .host
                        .peer_found(Shared::external_peer(&key, &sighting.advert));
                }
            }
        }));
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> freedrop_core::Result<SendOutcome> {
        let shared = match self.running.lock().await.as_ref() {
            Some(running) => running.shared.clone(),
            None => return Err(Error::NotRunning.into()),
        };
        let entry = {
            let peers = shared.peers.lock().unwrap();
            peers.get(peer).map(|p| PeerEntry {
                handle: p.handle.clone(),
                advert: p.advert.clone(),
                seen: p.seen,
            })
        };
        let entry = entry.ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
        Ok(session::send(&shared, &entry, offer, ctl).await?)
    }

    async fn shutdown(&self) {
        let Some(running) = self.running.lock().await.take() else {
            return;
        };
        running.shared.stop.cancel();
        let status: StatusFn = Arc::new(Vec::new);
        let _ = running
            .shared
            .radio
            .advertise(None, status, running.writes.clone())
            .await;
        let _ = running.shared.radio.scan(None).await;
        for task in running.tasks.into_iter().chain(running.scan) {
            task.abort();
        }
        running
            .shared
            .host
            .state(ProtocolId::Oppo, ProtocolState::Off);
    }
}

/// Phones write their group to our characteristic; take one at a time.
async fn write_loop(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Vec<u8>>) {
    while let Some(bytes) = rx.recv().await {
        let info = match decode_write(&shared, &bytes) {
            Ok(info) => info,
            Err(err) => {
                debug!("MTA: ignoring a write: {err}");
                continue;
            }
        };
        if !shared.visibility.lock().unwrap().discoverable {
            debug!("MTA: ignoring a sender while hidden");
            continue;
        }
        if shared.receiving.swap(true, Ordering::SeqCst) {
            debug!("MTA: busy, ignoring a second sender");
            continue;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            let stop = shared.stop.clone();
            tokio::select! {
                r = session::receive(shared.clone(), info) => {
                    if let Err(err) = r {
                        warn!("MTA: receiving failed: {err}");
                    }
                }
                _ = stop.cancelled() => {}
            }
            shared.receiving.store(false, Ordering::SeqCst);
        });
    }
}

fn decode_write(shared: &Shared, bytes: &[u8]) -> Result<P2pInfo> {
    let mut info: P2pInfo =
        serde_json::from_slice(bytes).map_err(|_| Error::Protocol("unreadable P2P info".into()))?;
    if let Some(peer_key) = info.key.take() {
        let ours = shared
            .rotate_key()
            .ok_or_else(|| Error::Protocol("no key to agree with".into()))?;
        let cipher = ours.agree(&peer_key)?;
        info.ssid = cipher.decrypt(&info.ssid)?;
        info.psk = cipher.decrypt(&info.psk)?;
        info.mac = cipher.decrypt(&info.mac)?;
    }
    if info.ssid.is_empty() || info.port == 0 {
        return Err(Error::Protocol("P2P info without a group".into()));
    }
    Ok(info)
}

/// Drop phones that stopped advertising.
async fn expire_loop(shared: Arc<Shared>) {
    let mut tick = tokio::time::interval(Duration::from_secs(2));
    loop {
        tick.tick().await;
        let timeout = shared.config.peer_timeout;
        let gone: Vec<String> = {
            let mut peers = shared.peers.lock().unwrap();
            let gone: Vec<String> = peers
                .iter()
                .filter(|(_, p)| p.seen.elapsed() > timeout)
                .map(|(k, _)| k.clone())
                .collect();
            for key in &gone {
                peers.remove(key);
            }
            gone
        };
        for key in gone {
            shared.host.peer_lost(ProtocolId::Oppo, &key);
        }
    }
}
