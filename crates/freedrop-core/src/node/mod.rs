//! The facade front ends talk to.
//!
//! A [`Node`] owns the device identity, the trust state and all running
//! transfers. It is driven through plain method calls and reports changes
//! through a broadcast channel of [`Event`]s, which maps one-to-one onto the
//! commands and events of a desktop or mobile shell.

mod clip;
mod ext;
mod link;
mod pair;
mod session;
mod sync;
mod transfer;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

use tokio::sync::{Notify, broadcast, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use crate::backend::{
    AdIdentity, AdmissionGate, Announcement, Discovery, DiscoveryEvent, Introducer,
    IntroductionHandler, Link, PeerAddr, Sighting, Transport,
};
use crate::beacon::{self, Beacon};
use crate::clipboard::{ClipboardBackend, ClipboardConfig, ClipboardStatus};
use crate::external::{ExternalProtocol, ProtocolStatus};
use crate::group::{Group, MemberHint};
use crate::id::{DeviceId, TransferId};
use crate::identity::Identity;
use crate::intro;
use crate::model::{
    Device, DeviceKind, Event, PairingState, SelfInfo, Settings, Transfer, Trust, Visibility,
    VisibilityState,
};
use crate::proto::{Hello, PROTOCOL_VERSION, PROTOCOL_VERSION_MIN, caps};
use crate::store::{KnownDevice, PersistedState, Profile, clean_device_name};
use crate::util::now_unix_ms;
use crate::visibility::VisibilityController;
use crate::{Error, Result};

pub(crate) use session::{Route, Session};
pub use transfer::SendFile;

/// How often the private beacon (and with it the announced service instance)
/// is replaced.
const BEACON_ROTATION: Duration = Duration::from_secs(15 * 60);
/// Minimum pause between group sync attempts with the same member.
const SYNC_COOLDOWN: Duration = Duration::from_secs(20);
/// Finished transfers kept for display.
const MAX_FINISHED_TRANSFERS: usize = 100;
/// Minimum pause between progress events of one transfer.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(100);

/// The discovery and transport backends a node uses.
#[derive(Clone, Default)]
pub struct Backends {
    pub discoveries: Vec<Arc<dyn Discovery>>,
    pub transports: Vec<Arc<dyn Transport>>,
    /// Side channels for devices discovered without a network address.
    pub introducers: Vec<Arc<dyn Introducer>>,
    /// Ways to set up a network with a device that shares none.
    pub links: Vec<Arc<dyn Link>>,
    /// Other vendors' protocols (`docs/EXTERNAL-PROTOCOLS.md`).
    pub external: Vec<Arc<dyn ExternalProtocol>>,
}

/// A running FreeDrop node. Cheap to clone; all clones share one node.
#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

pub(crate) struct Inner {
    pub(crate) identity: Arc<Identity>,
    pub(crate) me: DeviceId,
    pub(crate) kind: DeviceKind,
    profile: Profile,
    state: Mutex<State>,
    events: broadcast::Sender<Event>,
    pub(crate) backends: Backends,
    pub(crate) shutdown: CancellationToken,
    announce_wake: Notify,
    clip: Mutex<clip::ClipState>,
    /// Runtime the node was started on, for work kicked off from backend
    /// callbacks that may run on other threads.
    rt: tokio::runtime::Handle,
    link: Mutex<link::LinkState>,
}

/// A sighting plus what we made of it.
struct SightingEntry {
    sighting: Sighting,
    resolved: Option<Resolved>,
}

/// The device a sighting belongs to.
#[derive(Clone)]
struct Resolved {
    id: DeviceId,
    /// Name and kind as claimed by a public announcement.
    claimed: Option<(String, DeviceKind)>,
    /// For private announcements: the secret that matched and the beacon
    /// nonce, needed to knock.
    knock: Option<([u8; 32], [u8; beacon::NONCE_LEN])>,
    /// The device was removed from the group but still announces with an
    /// old secret, i.e. it has not heard of its removal. Such sightings are
    /// only used to deliver that news; the device is not listed.
    former: bool,
}

/// The beacon we currently announce.
struct BeaconSlot {
    current: Beacon,
    secret: [u8; 32],
    created: Instant,
    /// Nonce of the previous beacon; knocks for it are still honoured.
    previous: Option<[u8; beacon::NONCE_LEN]>,
}

struct TransferSlot {
    transfer: Transfer,
    cancel: CancellationToken,
    /// Present while an incoming transfer waits for the user.
    decision: Option<oneshot::Sender<bool>>,
    last_emit: Instant,
    /// Paths of a sent transfer, to offer the same files again.
    resend: Option<Vec<PathBuf>>,
}

#[derive(Default)]
struct SyncMark {
    /// Group digest both sides agreed on last time.
    digest: Option<[u8; 32]>,
    last_attempt: Option<Instant>,
}

pub(crate) struct State {
    settings: Settings,
    visibility: VisibilityController,
    pub(crate) group: Option<Group>,
    known: BTreeMap<DeviceId, KnownDevice>,
    sightings: HashMap<String, SightingEntry>,
    transfers: HashMap<TransferId, TransferSlot>,
    transfer_order: VecDeque<TransferId>,
    pub(crate) hosting: Option<pair::Hosting>,
    pub(crate) joining: Option<CancellationToken>,
    beacon: Option<BeaconSlot>,
    /// (server nonce, client nonce) pairs already used to knock.
    knocks: HashSet<([u8; beacon::NONCE_LEN], [u8; beacon::NONCE_LEN])>,
    sync_marks: HashMap<DeviceId, SyncMark>,
    /// Former members already told about their removal, with the group
    /// digest that was delivered.
    farewells: HashMap<DeviceId, [u8; 32]>,
    last_devices: Vec<Device>,
    clipboard_config: ClipboardConfig,
    /// Staging directories (names) in use by running transfers.
    staging: HashSet<String>,
    /// Peers and state of external protocols.
    ext: ext::ExtState,
}

struct Gate(Weak<Inner>);

impl AdmissionGate for Gate {
    fn admit(&self, knock: Option<&[u8]>) -> bool {
        self.0
            .upgrade()
            .is_some_and(|inner| inner.admit(knock, None))
    }
}

struct Introductions(Weak<Inner>);

impl IntroductionHandler for Introductions {
    fn answer(&self, request: &[u8]) -> Vec<u8> {
        match self.0.upgrade() {
            Some(inner) => inner.introduce_self(request),
            None => intro::Response::Refused.encode(),
        }
    }
}

impl Node {
    /// Start a node on top of an opened profile and a set of backends.
    ///
    /// Must be called from within a Tokio runtime.
    pub async fn start(profile: Profile, backends: Backends) -> Result<Node> {
        let now = now_unix_ms();
        let identity = profile.identity().clone();
        let me = identity.device_id();
        let persisted = profile.state().clone();
        let group = persisted
            .group
            .and_then(|bundle| match Group::from_bundle(bundle, &me) {
                Ok(group) => Some(group),
                Err(err) => {
                    warn!("stored group state is unusable, starting unpaired: {err}");
                    None
                }
            });
        let visibility = persisted
            .visibility
            .map(|state| VisibilityController::restore(state, now))
            .unwrap_or_default();
        let (events, _) = broadcast::channel(256);
        let state = State {
            settings: profile.settings().clone(),
            visibility,
            group,
            known: persisted.known,
            sightings: HashMap::new(),
            transfers: HashMap::new(),
            transfer_order: VecDeque::new(),
            hosting: None,
            joining: None,
            beacon: None,
            knocks: HashSet::new(),
            sync_marks: HashMap::new(),
            farewells: HashMap::new(),
            last_devices: Vec::new(),
            clipboard_config: persisted.clipboard.unwrap_or_default(),
            staging: HashSet::new(),
            ext: ext::ExtState::default(),
        };
        let inner = Arc::new(Inner {
            identity,
            me,
            kind: DeviceKind::current(),
            profile,
            state: Mutex::new(state),
            events,
            backends,
            shutdown: CancellationToken::new(),
            announce_wake: Notify::new(),
            clip: Mutex::new(clip::ClipState::default()),
            rt: tokio::runtime::Handle::current(),
            link: Mutex::new(link::LinkState::default()),
        });
        {
            let mut st = inner.lock();
            inner.touch_own_hint(&mut st);
        }

        for transport in &inner.backends.transports {
            transport.set_gate(Arc::new(Gate(Arc::downgrade(&inner))));
            let transport = transport.clone();
            let inner = inner.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = inner.shutdown.cancelled() => break,
                        conn = transport.accept() => {
                            let Some(conn) = conn else { break };
                            tokio::spawn(inner.clone().handle_incoming(conn));
                        }
                    }
                }
            });
        }

        for introducer in &inner.backends.introducers {
            introducer.set_handler(Arc::new(Introductions(Arc::downgrade(&inner))));
        }

        let (tx, rx) = mpsc::channel(256);
        for discovery in &inner.backends.discoveries {
            discovery.start(tx.clone()).await?;
        }
        tokio::spawn(inner.clone().discovery_loop(rx));
        inner.start_external().await;
        tokio::spawn(inner.clone().announcer());
        if !inner.backends.links.is_empty() {
            tokio::spawn(inner.clone().link_reaper());
        }

        // Forget interrupted transfers nobody continued in time.
        let download_dir = inner.download_dir();
        tokio::task::spawn_blocking(move || {
            transfer::prune_partials(&download_dir, &HashSet::new());
        });

        Ok(Node { inner })
    }

    /// Subscribe to events. Slow subscribers lose the oldest events.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.inner.events.subscribe()
    }

    pub fn get_self(&self) -> SelfInfo {
        let st = self.inner.lock();
        SelfInfo {
            id: self.inner.me,
            name: st.settings.device_name.clone(),
            kind: self.inner.kind,
        }
    }

    /// Devices currently visible nearby plus paired devices that are offline.
    pub fn list_devices(&self) -> Vec<Device> {
        let st = self.inner.lock();
        self.inner.devices(&st)
    }

    /// Paired devices (excluding this one).
    pub fn list_my_devices(&self) -> Vec<Device> {
        let st = self.inner.lock();
        self.inner
            .devices(&st)
            .into_iter()
            .filter(|device| device.trust == Trust::Mine)
            .collect()
    }

    /// All transfers of this session, oldest first.
    pub fn list_transfers(&self) -> Vec<Transfer> {
        let st = self.inner.lock();
        st.transfer_order
            .iter()
            .filter_map(|id| st.transfers.get(id))
            .map(|slot| slot.transfer.clone())
            .collect()
    }

    pub fn get_transfer(&self, id: &TransferId) -> Option<Transfer> {
        self.inner
            .lock()
            .transfers
            .get(id)
            .map(|slot| slot.transfer.clone())
    }

    /// Offer files and/or folders to a device. Returns as soon as the
    /// transfer is registered; progress arrives as `transfer_updated` events.
    pub async fn send_files(&self, device: DeviceId, paths: Vec<PathBuf>) -> Result<TransferId> {
        if paths.is_empty() {
            return Err(Error::InvalidInput("nothing to send".into()));
        }
        if self.inner.is_external(&device) {
            return self.inner.external_send_paths(device, paths).await;
        }
        let plan = tokio::task::spawn_blocking(move || transfer::plan_files(&paths))
            .await
            .map_err(|e| Error::InvalidState(format!("planning task failed: {e}")))??;
        self.inner.start_send(device, plan)
    }

    /// Like [`send_files`](Self::send_files) for files that have no path:
    /// the caller hands over open handles (see [`SendFile`]).
    pub async fn send_open_files(
        &self,
        device: DeviceId,
        files: Vec<SendFile>,
    ) -> Result<TransferId> {
        if files.is_empty() {
            return Err(Error::InvalidInput("nothing to send".into()));
        }
        if self.inner.is_external(&device) {
            return Err(Error::InvalidInput(
                "files without a path cannot be sent over other protocols yet".into(),
            ));
        }
        let plan = tokio::task::spawn_blocking(move || transfer::plan_open_files(files))
            .await
            .map_err(|e| Error::InvalidState(format!("planning task failed: {e}")))??;
        self.inner.start_send(device, plan)
    }

    /// The network changed (another Wi-Fi, a new address, back from sleep).
    /// Discovery backends announce again and re-check the devices they
    /// know. Desktop systems notice this by themselves; mobile shells call
    /// it from their connectivity callbacks.
    pub async fn network_changed(&self) {
        for discovery in &self.inner.backends.discoveries {
            discovery.refresh().await;
        }
        self.inner.wake_announcer();
    }

    /// Offer a text snippet to a device.
    pub async fn send_text(&self, device: DeviceId, text: String) -> Result<TransferId> {
        if self.inner.is_external(&device) {
            if text.is_empty() {
                return Err(Error::InvalidInput("nothing to send".into()));
            }
            return self.inner.external_send_text(device, text);
        }
        let plan = transfer::plan_text(text)?;
        self.inner.start_send(device, plan)
    }

    /// Offer the files of a sent transfer that failed or was cancelled once
    /// more. If the receiver kept what arrived before, only the rest is
    /// sent. Only works for transfers started with [`send_files`](Self::send_files).
    pub async fn resend_transfer(&self, id: TransferId) -> Result<TransferId> {
        let (device, paths) = self.inner.resend_paths(&id)?;
        self.send_files(device, paths).await
    }

    /// Accept or decline an incoming transfer that is `waiting`.
    pub fn respond_incoming(&self, id: TransferId, accept: bool) -> Result<()> {
        let mut st = self.inner.lock();
        let slot = st.transfers.get_mut(&id).ok_or(Error::TransferNotFound)?;
        let decision = slot.decision.take().ok_or_else(|| {
            Error::InvalidState("the transfer is not waiting for an answer".into())
        })?;
        let _ = decision.send(accept);
        Ok(())
    }

    /// Cancel a transfer in either direction.
    pub fn cancel_transfer(&self, id: TransferId) -> Result<()> {
        let st = self.inner.lock();
        let slot = st.transfers.get(&id).ok_or(Error::TransferNotFound)?;
        if slot.transfer.state.is_final() {
            return Err(Error::InvalidState(
                "the transfer is already finished".into(),
            ));
        }
        slot.cancel.cancel();
        Ok(())
    }

    /// Health of each external protocol (`protocols_changed` events carry
    /// the same list).
    pub fn protocol_statuses(&self) -> Vec<ProtocolStatus> {
        self.inner.protocol_statuses()
    }

    /// The send sheet opened or closed: protocols that only look for
    /// devices while it is open start or stop browsing.
    pub async fn set_browsing(&self, on: bool) {
        self.inner.set_browsing(on).await;
    }

    pub fn get_visibility(&self) -> VisibilityState {
        self.inner.lock().visibility.current(now_unix_ms())
    }

    pub fn set_visibility(&self, mode: Visibility) -> VisibilityState {
        let state = {
            let mut st = self.inner.lock();
            let state = st.visibility.set(mode, now_unix_ms());
            self.inner.persist(&st);
            state
        };
        self.inner.emit(Event::VisibilityChanged(state));
        self.inner.announce_wake.notify_one();
        self.inner.sync_presence();
        state
    }

    /// Show a pairing code on this device. The returned six digit code must
    /// be entered on the other device within five minutes.
    pub fn pairing_start(&self) -> Result<String> {
        self.inner.pairing_start()
    }

    /// Enter the code shown on another device. Resolves once pairing
    /// succeeded or failed; the same outcome is reported as a
    /// `pairing_state` event.
    pub async fn pairing_join(&self, code: &str) -> Result<Device> {
        self.inner.pairing_join(code).await
    }

    /// Abort hosting or joining.
    pub fn pairing_cancel(&self) {
        self.inner.pairing_cancel();
    }

    pub fn pairing_state(&self) -> PairingState {
        let st = self.inner.lock();
        if let Some(hosting) = &st.hosting {
            PairingState::Hosting {
                code: hosting.code.clone(),
                expires_at: hosting.expires_at,
            }
        } else if st.joining.is_some() {
            PairingState::Joining
        } else {
            PairingState::Idle
        }
    }

    /// Remove a device from "my devices". Passing this device's own ID
    /// leaves the group.
    pub async fn remove_device(&self, device: DeviceId) -> Result<()> {
        sync::remove_device(&self.inner, device).await
    }

    pub fn get_settings(&self) -> Settings {
        self.inner.lock().settings.clone()
    }

    pub fn set_settings(&self, settings: Settings) -> Result<Settings> {
        let mut settings = settings;
        settings.device_name = clean_device_name(&settings.device_name)?;
        if settings.download_dir.as_os_str().is_empty() {
            return Err(Error::InvalidInput(
                "the download directory must not be empty".into(),
            ));
        }
        {
            let mut st = self.inner.lock();
            self.inner.profile.save_settings(&settings)?;
            st.settings = settings.clone();
            self.inner.touch_own_hint(&mut st);
            self.inner.persist(&st);
        }
        self.inner.announce_wake.notify_one();
        clip::settings_changed(&self.inner);
        Ok(settings)
    }

    /// Attach a platform clipboard and start sharing it with "my devices".
    ///
    /// Sharing only happens while `Settings::clipboard_sync` is on; the
    /// backend can stay attached while the switch is off. Must be called
    /// from within the Tokio runtime.
    pub fn clipboard_start(&self, backend: Arc<dyn ClipboardBackend>) -> Result<()> {
        clip::start(&self.inner, backend)
    }

    /// Detach the clipboard backend; anything shared at the moment is
    /// withdrawn.
    pub fn clipboard_stop(&self) {
        clip::stop(&self.inner);
    }

    /// Record that this system has no usable clipboard backend, so that
    /// [`Self::clipboard_status`] can tell the user why.
    pub fn clipboard_mark_unsupported(&self, reason: impl Into<String>) {
        clip::mark_unsupported(&self.inner, reason.into());
    }

    pub fn clipboard_status(&self) -> ClipboardStatus {
        clip::status(&self.inner)
    }

    pub fn get_clipboard_config(&self) -> ClipboardConfig {
        self.inner.lock().clipboard_config
    }

    pub fn set_clipboard_config(&self, config: ClipboardConfig) -> Result<ClipboardConfig> {
        const MIN: u64 = 1024;
        const MAX: u64 = 1024 * 1024 * 1024;
        if !(MIN..=MAX).contains(&config.max_bytes) {
            return Err(Error::InvalidInput(
                "the clipboard size limit must be between 1 KiB and 1 GiB".into(),
            ));
        }
        if !(1..=crate::clipboard::OFFER_TTL.as_secs()).contains(&config.ttl_secs) {
            return Err(Error::InvalidInput(
                "the clipboard lifetime must be between 1 and 120 seconds".into(),
            ));
        }
        let mut st = self.inner.lock();
        st.clipboard_config = config;
        self.inner.persist(&st);
        Ok(config)
    }

    /// Stop announcing, close all connections and end background tasks.
    pub async fn shutdown(&self) {
        clip::stop(&self.inner);
        self.inner.shutdown.cancel();
        for discovery in &self.inner.backends.discoveries {
            discovery.shutdown().await;
        }
        for introducer in &self.inner.backends.introducers {
            introducer.shutdown().await;
        }
        for link in &self.inner.backends.links {
            link.release().await;
        }
        for transport in &self.inner.backends.transports {
            transport.shutdown().await;
        }
        self.inner.shutdown_external().await;
    }
}

impl Inner {
    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    pub(crate) fn wake_announcer(&self) {
        self.announce_wake.notify_one();
    }

    pub(crate) fn persist(&self, st: &State) {
        let persisted = PersistedState {
            visibility: Some(st.visibility.current(now_unix_ms())),
            group: st.group.as_ref().map(|group| group.bundle(true)),
            known: st.known.clone(),
            clipboard: Some(st.clipboard_config),
        };
        if let Err(err) = self.profile.save_state(&persisted) {
            warn!("cannot save state: {err}");
        }
    }

    pub(crate) fn hello(&self) -> Hello {
        let mut capabilities = Vec::new();
        if self.clip_enabled() {
            capabilities.push(caps::CLIPBOARD.to_string());
        }
        Hello {
            v_min: PROTOCOL_VERSION_MIN,
            v_max: PROTOCOL_VERSION,
            name: self.lock().settings.device_name.clone(),
            kind: self.kind,
            caps: capabilities,
        }
    }

    pub(crate) fn is_member(&self, id: &DeviceId) -> bool {
        self.lock()
            .group
            .as_ref()
            .is_some_and(|group| group.is_member(id))
    }

    /// Paired devices that are visible right now.
    pub(crate) fn online_members(&self) -> Vec<DeviceId> {
        let st = self.lock();
        let Some(group) = &st.group else {
            return Vec::new();
        };
        let online: BTreeSet<DeviceId> = st
            .sightings
            .values()
            .filter_map(|entry| entry.resolved.as_ref())
            .filter(|resolved| !resolved.former && group.is_member(&resolved.id))
            .map(|resolved| resolved.id)
            .collect();
        online.into_iter().collect()
    }

    pub(crate) fn download_dir(&self) -> PathBuf {
        self.lock().settings.download_dir.clone()
    }

    /// Keep the group's display hint for this device in line with settings.
    pub(crate) fn touch_own_hint(&self, st: &mut State) {
        let name = st.settings.device_name.clone();
        if let Some(group) = st.group.as_mut() {
            group.set_hint(MemberHint {
                id: self.me,
                name,
                kind: self.kind,
            });
        }
    }

    // ------------------------------------------------------------ devices

    fn resolve(&self, st: &State, sighting: &Sighting) -> Option<Resolved> {
        match &sighting.identity {
            AdIdentity::Public { id, name, kind } => (*id != self.me).then(|| Resolved {
                id: *id,
                claimed: Some((name.clone(), *kind)),
                knock: None,
                former: false,
            }),
            AdIdentity::Private { beacon } => {
                let beacon = Beacon::from_bytes(beacon)?;
                let group = st.group.as_ref()?;
                for entry in group.secrets() {
                    for member in group.members() {
                        if member != self.me && beacon.matches(&entry.secret, &member) {
                            return Some(Resolved {
                                id: member,
                                claimed: None,
                                knock: Some((entry.secret, beacon.nonce)),
                                former: false,
                            });
                        }
                    }
                }
                for entry in group.secrets() {
                    for former in group.former_members() {
                        if beacon.matches(&entry.secret, &former) {
                            return Some(Resolved {
                                id: former,
                                claimed: None,
                                knock: Some((entry.secret, beacon.nonce)),
                                former: true,
                            });
                        }
                    }
                }
                None
            }
            AdIdentity::Anonymous => None,
        }
    }

    fn reresolve_all(&self, st: &mut State) {
        let keys: Vec<String> = st.sightings.keys().cloned().collect();
        for key in keys {
            let resolved = self.resolve(st, &st.sightings[&key].sighting);
            if let Some(entry) = st.sightings.get_mut(&key) {
                entry.resolved = resolved;
            }
        }
    }

    pub(crate) fn trust_of(&self, st: &State, id: &DeviceId) -> Trust {
        if st.group.as_ref().is_some_and(|group| group.is_member(id)) {
            Trust::Mine
        } else if st.known.contains_key(id) {
            Trust::Known
        } else {
            Trust::Stranger
        }
    }

    /// Best available description of a device.
    pub(crate) fn describe(&self, st: &State, id: &DeviceId) -> Device {
        let mut online = false;
        let mut claimed: Option<(String, DeviceKind)> = None;
        for entry in st.sightings.values() {
            if let Some(resolved) = &entry.resolved
                && resolved.id == *id
                && !resolved.former
            {
                online = true;
                // Backends without room for a name (Bluetooth LE) claim an
                // empty one; a named claim from another backend wins.
                if claimed.as_ref().is_none_or(|(name, _)| name.is_empty())
                    && resolved.claimed.is_some()
                {
                    claimed = resolved.claimed.clone();
                }
            }
        }
        // A nameless claim still tells the kind of device.
        let claimed_kind = claimed.as_ref().map(|(_, kind)| *kind);
        let claimed = claimed.filter(|(name, _)| !name.is_empty());
        let hint = st
            .group
            .as_ref()
            .filter(|group| group.is_member(id))
            .and_then(|group| group.hint(id))
            .map(|hint| (hint.name.clone(), hint.kind));
        let known = st
            .known
            .get(id)
            .map(|known| (known.name.clone(), known.kind));
        let (name, kind) = hint.or(claimed).or(known).unwrap_or_else(|| {
            (
                format!("Device {}", id.short()),
                claimed_kind.unwrap_or(DeviceKind::Unknown),
            )
        });
        Device::native(*id, name, kind, self.trust_of(st, id), online)
    }

    fn devices(&self, st: &State) -> Vec<Device> {
        let mut ids: BTreeSet<DeviceId> = st
            .sightings
            .values()
            .filter_map(|entry| entry.resolved.as_ref())
            .filter(|resolved| !resolved.former)
            .map(|resolved| resolved.id)
            .collect();
        if let Some(group) = &st.group {
            ids.extend(group.members().filter(|id| *id != self.me));
        }
        let mut devices: Vec<Device> = ids.iter().map(|id| self.describe(st, id)).collect();
        devices.sort_by(|a, b| {
            a.trust
                .cmp(&b.trust)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id))
        });
        // Other protocols' devices come last, grouped by protocol.
        devices.extend(st.ext.peers.devices());
        devices
    }

    /// Emit `devices_changed` if the device list differs from the last one.
    pub(crate) fn refresh_devices(&self) {
        let devices = {
            let mut st = self.lock();
            let devices = self.devices(&st);
            if devices == st.last_devices {
                return;
            }
            st.last_devices = devices.clone();
            devices
        };
        self.emit(Event::DevicesChanged(devices));
    }

    /// Ways to reach a device right now.
    pub(crate) fn routes_to(&self, st: &State, id: &DeviceId) -> Vec<Route> {
        self.routes_where(st, |resolved| resolved.id == *id && !resolved.former)
    }

    fn routes_where(&self, st: &State, wanted: impl Fn(&Resolved) -> bool) -> Vec<Route> {
        st.sightings
            .values()
            .filter_map(|entry| {
                let resolved = entry
                    .resolved
                    .as_ref()
                    .filter(|resolved| wanted(resolved))?;
                let id = &resolved.id;
                Some(Route {
                    key: entry.sighting.key.clone(),
                    addrs: entry.sighting.addrs.clone(),
                    expected: Some(*id),
                    knock: resolved.knock,
                    proto: entry.sighting.proto,
                })
            })
            .collect()
    }

    /// Routes to every device that currently announces the pairing flag.
    pub(crate) fn pairing_routes(&self, st: &State) -> Vec<(String, Route)> {
        st.sightings
            .values()
            .filter(|entry| entry.sighting.pairing)
            .map(|entry| {
                let expected = match &entry.sighting.identity {
                    AdIdentity::Public { id, .. } => Some(*id),
                    _ => None,
                };
                (
                    entry.sighting.key.clone(),
                    Route {
                        key: entry.sighting.key.clone(),
                        addrs: entry.sighting.addrs.clone(),
                        expected,
                        knock: None,
                        proto: entry.sighting.proto,
                    },
                )
            })
            .collect()
    }

    /// Record the name a peer told us about itself over an authenticated
    /// connection.
    pub(crate) fn note_peer(&self, id: &DeviceId, hello: &Hello) {
        let Ok(name) = clean_device_name(&hello.name) else {
            return;
        };
        let changed = {
            let mut st = self.lock();
            let mut changed = false;
            if let Some(group) = st.group.as_mut()
                && group.is_member(id)
            {
                changed |= group.set_hint(MemberHint {
                    id: *id,
                    name: name.clone(),
                    kind: hello.kind,
                });
            }
            if let Some(known) = st.known.get_mut(id)
                && (known.name != name || known.kind != hello.kind)
            {
                known.name = name;
                known.kind = hello.kind;
                changed = true;
            }
            if changed {
                self.persist(&st);
            }
            changed
        };
        if changed {
            self.refresh_devices();
        }
    }

    /// Remember a non-paired device after a successful exchange.
    pub(crate) fn remember_known(&self, id: &DeviceId, name: &str, kind: DeviceKind) {
        {
            let mut st = self.lock();
            if st.group.as_ref().is_some_and(|group| group.is_member(id)) {
                return;
            }
            st.known.insert(
                *id,
                KnownDevice {
                    name: name.to_string(),
                    kind,
                    last_seen: now_unix_ms(),
                },
            );
            self.persist(&st);
        }
        self.refresh_devices();
    }

    /// Housekeeping after the group replica changed (or was replaced).
    pub(crate) fn group_changed(self: &Arc<Self>) {
        {
            let mut st = self.lock();
            if st
                .group
                .as_ref()
                .is_some_and(|group| !group.is_member(&self.me))
            {
                debug!("this device is no longer a group member, dropping the group");
                st.group = None;
                st.sync_marks.clear();
            }
            // A change must reach the other members right away; the cooldown
            // only spaces out retries of failed attempts.
            for mark in st.sync_marks.values_mut() {
                mark.last_attempt = None;
            }
            self.touch_own_hint(&mut st);
            self.reresolve_all(&mut st);
            self.persist(&st);
        }
        self.refresh_devices();
        self.wake_announcer();
        self.schedule_syncs();
    }

    /// Start a sync with every reachable member whose replica may differ,
    /// and tell reachable former members that they were removed.
    pub(crate) fn schedule_syncs(self: &Arc<Self>) {
        let mut farewells: Vec<(Vec<Route>, crate::group::GroupBundle)> = Vec::new();
        let targets: Vec<DeviceId> = {
            let mut st = self.lock();
            let Some(group) = &st.group else { return };
            let digest = group.digest();
            let online: BTreeSet<DeviceId> = st
                .sightings
                .values()
                .filter_map(|entry| entry.resolved.as_ref())
                .filter(|resolved| !resolved.former)
                .map(|resolved| resolved.id)
                .filter(|id| group.is_member(id))
                .collect();
            let former: BTreeSet<DeviceId> = st
                .sightings
                .values()
                .filter_map(|entry| entry.resolved.as_ref())
                .filter(|resolved| resolved.former)
                .map(|resolved| resolved.id)
                .filter(|id| st.farewells.get(id) != Some(&digest))
                .collect();
            if !former.is_empty() {
                let bundle = group.bundle(false);
                for id in former {
                    let routes =
                        self.routes_where(&st, |resolved| resolved.id == id && resolved.former);
                    farewells.push((routes, bundle.clone()));
                    st.farewells.insert(id, digest);
                }
            }
            let now = Instant::now();
            let mut targets = Vec::new();
            for id in online {
                let mark = st.sync_marks.entry(id).or_default();
                if mark.digest == Some(digest) {
                    continue;
                }
                if mark
                    .last_attempt
                    .is_some_and(|at| now.duration_since(at) < SYNC_COOLDOWN)
                {
                    continue;
                }
                mark.last_attempt = Some(now);
                targets.push(id);
            }
            targets
        };
        for id in targets {
            let inner = self.clone();
            tokio::spawn(async move {
                if let Err(err) = sync::sync_with(&inner, id).await {
                    debug!("group sync with {} failed: {err}", id.short());
                }
            });
        }
        for (routes, bundle) in farewells {
            let inner = self.clone();
            tokio::spawn(async move { sync::push_public(&inner, routes, bundle).await });
        }
    }

    pub(crate) fn mark_synced(&self, st: &mut State, peer: &DeviceId) {
        let digest = st.group.as_ref().map(Group::digest);
        let mark = st.sync_marks.entry(*peer).or_default();
        mark.digest = digest;
        mark.last_attempt = Some(Instant::now());
    }

    // ------------------------------------------------- admission, announce

    /// Answer "how can I reach you?" (see [`intro`]). Whoever would be let
    /// in for a connection is told the endpoints; everybody else learns
    /// nothing.
    ///
    /// Askers that sent a sealing key (protocol version 2) get the answer
    /// sealed to it and signed with our device key. A refusal always goes
    /// out plain: signing it would show our identity to whoever asks.
    fn introduce_self(self: &Arc<Self>, request: &[u8]) -> Vec<u8> {
        let Ok(request) = intro::Request::decode(request) else {
            return intro::Response::Refused.encode();
        };
        let response = self.introduction(&request);
        match request.seal {
            Some(key) if response != intro::Response::Refused => {
                intro::seal_response(&response, &key, &self.identity).unwrap_or_else(|err| {
                    warn!("cannot seal an introduction: {err}");
                    intro::Response::Refused.encode()
                })
            }
            _ => response.encode(),
        }
    }

    fn introduction(self: &Arc<Self>, request: &intro::Request) -> intro::Response {
        if request.seal.is_none() && !self.lock().settings.allow_legacy_peers {
            debug!("refusing a plain introduction request (older FreeDrop)");
            return intro::Response::Refused;
        }
        let binding = request.binding();
        if !self.admit(request.knock.as_deref(), binding.as_deref()) {
            return intro::Response::Refused;
        }
        if let Some(offer) = &request.link
            && let Some(answer) = self.answer_link(offer)
        {
            return intro::Response::Link(answer);
        }
        let addrs = self
            .backends
            .transports
            .iter()
            .flat_map(|transport| transport.reachable_endpoints())
            .filter_map(|endpoint| match endpoint {
                PeerAddr::Quic(addr) if !addr.ip().is_unspecified() => Some(addr),
                _ => None,
            })
            .collect();
        intro::Response::Reachable(addrs)
    }

    /// May the bearer of `knock` connect (or be introduced)? `binding` is
    /// what the knock must be bound to, if anything (see
    /// [`intro::Request::binding`]); bound and plain knocks never stand in
    /// for each other.
    fn admit(&self, knock: Option<&[u8]>, binding: Option<&[u8]>) -> bool {
        let now = now_unix_ms();
        let mut st = self.lock();
        if st
            .hosting
            .as_ref()
            .is_some_and(|hosting| now < hosting.expires_at)
        {
            return true;
        }
        match st.visibility.current(now).mode {
            Visibility::Everyone => true,
            Visibility::Off => false,
            Visibility::Mine => {
                let Some(knock) = knock else { return false };
                let Some(slot) = &st.beacon else { return false };
                let Some(group) = &st.group else { return false };
                let nonces = [Some(slot.current.nonce), slot.previous];
                let mut hit = None;
                'search: for server_nonce in nonces.into_iter().flatten() {
                    for entry in group.secrets() {
                        let verified = match binding {
                            None => {
                                beacon::verify_knock(knock, &entry.secret, &self.me, &server_nonce)
                            }
                            Some(binding) => beacon::verify_bound_knock(
                                knock,
                                &entry.secret,
                                &self.me,
                                &server_nonce,
                                binding,
                            ),
                        };
                        if let Some(client_nonce) = verified {
                            hit = Some((server_nonce, client_nonce));
                            break 'search;
                        }
                    }
                }
                // A knock is good for one connection only.
                hit.is_some_and(|pair| st.knocks.insert(pair))
            }
        }
    }

    fn announcement(&self, st: &mut State, now: u64) -> Option<Announcement> {
        let mode = st.visibility.current(now).mode;
        let pairing = st.hosting.is_some();
        let secret = st
            .group
            .as_ref()
            .and_then(|group| group.current_secret())
            .map(|entry| entry.secret);
        let identity = match (mode, secret) {
            (Visibility::Everyone, _) => {
                st.beacon = None;
                Some(AdIdentity::Public {
                    id: self.me,
                    name: st.settings.device_name.clone(),
                    kind: self.kind,
                })
            }
            (Visibility::Mine, Some(secret)) => {
                let stale = st.beacon.as_ref().is_none_or(|slot| {
                    slot.secret != secret || slot.created.elapsed() >= BEACON_ROTATION
                });
                if stale {
                    let previous = st.beacon.take().map(|slot| slot.current.nonce);
                    let current = Beacon::new(&secret, &self.me);
                    st.knocks.retain(|(server, _)| {
                        Some(*server) == previous || *server == current.nonce
                    });
                    st.beacon = Some(BeaconSlot {
                        current,
                        secret,
                        created: Instant::now(),
                        previous,
                    });
                }
                st.beacon.as_ref().map(|slot| AdIdentity::Private {
                    beacon: slot.current.to_bytes().to_vec(),
                })
            }
            (Visibility::Mine, None) | (Visibility::Off, _) => {
                st.beacon = None;
                pairing.then_some(AdIdentity::Anonymous)
            }
        }?;
        let endpoints: Vec<PeerAddr> = self
            .backends
            .transports
            .iter()
            .flat_map(|transport| transport.local_endpoints())
            .collect();
        Some(Announcement {
            identity,
            pairing,
            proto: PROTOCOL_VERSION,
            endpoints,
        })
    }

    /// One round of time based housekeeping. Returns what to announce and
    /// how long to sleep at most.
    fn tick(&self) -> (Option<Announcement>, Duration) {
        let now = now_unix_ms();
        let mut events = Vec::new();
        let (announcement, wait) = {
            let mut st = self.lock();
            if st.visibility.expire(now) {
                events.push(Event::VisibilityChanged(st.visibility.current(now)));
                self.persist(&st);
            }
            if st
                .hosting
                .as_ref()
                .is_some_and(|hosting| now >= hosting.expires_at)
            {
                st.hosting = None;
                events.push(Event::PairingState(PairingState::Failed {
                    reason: "the pairing code expired".into(),
                }));
            }
            let announcement = self.announcement(&mut st, now);
            let mut wait = Duration::from_secs(60);
            let deadlines = [
                st.visibility.deadline(),
                st.hosting.as_ref().map(|hosting| hosting.expires_at),
            ];
            for deadline in deadlines.into_iter().flatten() {
                wait = wait.min(Duration::from_millis(deadline.saturating_sub(now)));
            }
            if let Some(slot) = &st.beacon {
                wait = wait.min(BEACON_ROTATION.saturating_sub(slot.created.elapsed()));
            }
            (announcement, wait.max(Duration::from_millis(50)))
        };
        for event in events {
            self.emit(event);
        }
        (announcement, wait)
    }

    async fn announcer(self: Arc<Self>) {
        let mut last: Option<Option<Announcement>> = None;
        loop {
            let (announcement, wait) = self.tick();
            // Visibility may have expired or the name changed.
            self.sync_presence();
            if last.as_ref() != Some(&announcement) {
                for discovery in &self.backends.discoveries {
                    if let Err(err) = discovery.announce(announcement.clone()).await {
                        warn!("{} announce failed: {err}", discovery.name());
                    }
                }
                last = Some(announcement);
            }
            self.schedule_syncs();
            clip::tick(&self);
            clip::announce_pending(&self);
            tokio::select! {
                _ = self.shutdown.cancelled() => break,
                _ = self.announce_wake.notified() => {}
                _ = tokio::time::sleep(wait) => {}
            }
        }
    }

    async fn discovery_loop(self: Arc<Self>, mut events: mpsc::Receiver<DiscoveryEvent>) {
        loop {
            let event = tokio::select! {
                _ = self.shutdown.cancelled() => break,
                event = events.recv() => match event {
                    Some(event) => event,
                    None => break,
                },
            };
            {
                let mut st = self.lock();
                match event {
                    DiscoveryEvent::Found(sighting) => {
                        let resolved = self.resolve(&st, &sighting);
                        debug!(
                            "sighting {} -> {:?}",
                            sighting.key,
                            resolved.as_ref().map(|resolved| resolved.id.short())
                        );
                        st.sightings
                            .insert(sighting.key.clone(), SightingEntry { sighting, resolved });
                    }
                    DiscoveryEvent::Lost(key) => {
                        st.sightings.remove(&key);
                    }
                }
            }
            self.refresh_devices();
            self.schedule_syncs();
            clip::announce_pending(&self);
        }
    }

    // ---------------------------------------------------------- transfers

    fn register_transfer(
        &self,
        transfer: Transfer,
        cancel: CancellationToken,
        decision: Option<oneshot::Sender<bool>>,
        resend: Option<Vec<PathBuf>>,
    ) {
        {
            let mut st = self.lock();
            st.transfer_order.push_back(transfer.id);
            st.transfers.insert(
                transfer.id,
                TransferSlot {
                    transfer: transfer.clone(),
                    cancel,
                    decision,
                    last_emit: Instant::now(),
                    resend,
                },
            );
            // Forget the oldest finished transfers.
            let finished: Vec<TransferId> = st
                .transfer_order
                .iter()
                .filter(|id| {
                    st.transfers
                        .get(id)
                        .is_some_and(|slot| slot.transfer.state.is_final())
                })
                .copied()
                .collect();
            if finished.len() > MAX_FINISHED_TRANSFERS {
                for id in &finished[..finished.len() - MAX_FINISHED_TRANSFERS] {
                    st.transfers.remove(id);
                    st.transfer_order.retain(|other| other != id);
                }
            }
        }
        self.emit(Event::TransferUpdated(transfer));
    }

    /// Change a transfer and tell subscribers.
    fn update_transfer(&self, id: &TransferId, change: impl FnOnce(&mut Transfer)) {
        let snapshot = {
            let mut st = self.lock();
            let Some(slot) = st.transfers.get_mut(id) else {
                return;
            };
            change(&mut slot.transfer);
            if slot.transfer.state.is_final() {
                slot.decision = None;
            }
            slot.last_emit = Instant::now();
            slot.transfer.clone()
        };
        self.emit(Event::TransferUpdated(snapshot));
    }

    /// Add transferred bytes; emits at most one event per
    /// [`PROGRESS_INTERVAL`].
    fn add_progress(&self, id: &TransferId, bytes: u64) {
        let snapshot = {
            let mut st = self.lock();
            let Some(slot) = st.transfers.get_mut(id) else {
                return;
            };
            slot.transfer.bytes_done = slot.transfer.bytes_done.saturating_add(bytes);
            if slot.last_emit.elapsed() < PROGRESS_INTERVAL {
                return;
            }
            slot.last_emit = Instant::now();
            slot.transfer.clone()
        };
        self.emit(Event::TransferUpdated(snapshot));
    }
}
