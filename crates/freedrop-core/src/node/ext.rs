//! The host side of external protocols (`docs/EXTERNAL-PROTOCOLS.md`):
//! the peer table, routing sends to adapters, the confirmation prompt for
//! incoming offers and writing what arrives.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::AsyncWrite;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::{Inner, PROGRESS_INTERVAL};
use crate::external::{
    ExternalHost, ExternalIncoming, ExternalPeer, ExternalPeers, ExternalProtocol, IncomingSink,
    LOST_PEER_GRACE, OutgoingItem, OutgoingOffer, Presence, ProtocolId, ProtocolState,
    ProtocolStatus, SendOutcome, TransferCtl, external_device_id,
};
use crate::id::{DeviceId, TransferId};
use crate::model::{
    Device, Direction, Event, IncomingRequest, ItemKind, Thumbnail, Transfer, TransferItem,
    TransferState, Visibility,
};
use crate::sanitize::{self, MAX_DEPTH, PathMapper, Slot};
use crate::util::now_unix_ms;
use crate::{Error, Result};

/// How long an external offer waits for the user before it counts as
/// declined (design document, section 7.5).
const DECISION_TIMEOUT: Duration = Duration::from_secs(60);
/// Offers from one external peer waiting at the same time.
const MAX_PENDING_PER_PEER: usize = 1;
/// External offers waiting at the same time, all peers together.
const MAX_PENDING: usize = 3;
const MAX_THUMBNAIL_BYTES: usize = 64 * 1024;
const TEXT_PREVIEW_CHARS: usize = 200;
/// Files gathered when a folder is expanded for a peer that takes none.
const MAX_EXPANDED_FILES: usize = 1000;
/// Suffix of files still being written.
const PART_SUFFIX: &str = ".freedrop-part";

/// External protocol state kept inside the node's [`super::State`].
#[derive(Default)]
pub(crate) struct ExtState {
    pub(crate) peers: ExternalPeers,
    states: BTreeMap<ProtocolId, ProtocolState>,
    pending: HashMap<DeviceId, usize>,
    last_presence: Option<Presence>,
}

/// What adapters hold to reach the node.
pub(crate) struct Host(pub(crate) Weak<Inner>);

#[async_trait]
impl ExternalHost for Host {
    fn peer_found(&self, peer: ExternalPeer) {
        let Some(inner) = self.0.upgrade() else {
            return;
        };
        inner.lock().ext.peers.found(peer);
        inner.refresh_devices();
    }

    fn peer_lost(&self, protocol: ProtocolId, key: &str) {
        let Some(inner) = self.0.upgrade() else {
            return;
        };
        if inner
            .lock()
            .ext
            .peers
            .lost(protocol, key, Instant::now())
            .is_none()
        {
            return;
        }
        inner.refresh_devices();
        inner.prune_external_later();
    }

    fn state(&self, protocol: ProtocolId, state: ProtocolState) {
        let Some(inner) = self.0.upgrade() else {
            return;
        };
        let changed = {
            let mut st = inner.lock();
            st.ext.states.insert(protocol, state.clone()) != Some(state)
        };
        if changed {
            inner.emit(Event::ProtocolsChanged(inner.protocol_statuses()));
        }
    }

    async fn incoming(&self, request: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
        let inner = self.0.upgrade()?;
        inner.external_incoming(request).await
    }
}

/// Marks a waiting incoming transfer cancelled if its offer is dropped
/// before the user answered.
struct Abandoned {
    inner: Arc<Inner>,
    id: TransferId,
    armed: bool,
}

impl Abandoned {
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for Abandoned {
    fn drop(&mut self) {
        if self.armed {
            self.inner.update_transfer(&self.id, |transfer| {
                if !transfer.state.is_final() {
                    transfer.state = TransferState::Cancelled;
                    transfer.error = Some("the sender withdrew the offer".into());
                }
            });
        }
    }
}

/// Decrements the pending count of a peer when an offer stops waiting.
struct PendingGuard {
    inner: Arc<Inner>,
    peer: DeviceId,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut st = self.inner.lock();
        if let Some(count) = st.ext.pending.get_mut(&self.peer) {
            *count -= 1;
            if *count == 0 {
                st.ext.pending.remove(&self.peer);
            }
        }
    }
}

impl Inner {
    /// Start every external adapter. Failures leave the protocol unavailable.
    pub(crate) async fn start_external(self: &Arc<Self>) {
        for adapter in &self.backends.external {
            let host: Arc<dyn ExternalHost> = Arc::new(Host(Arc::downgrade(self)));
            if let Err(err) = adapter.start(host).await {
                warn!(
                    "external protocol {} did not start: {err}",
                    adapter.id().as_str()
                );
                self.lock().ext.states.insert(
                    adapter.id(),
                    ProtocolState::Unavailable {
                        reason: err.to_string(),
                    },
                );
            }
        }
        self.sync_presence();
    }

    pub(crate) async fn shutdown_external(&self) {
        for adapter in &self.backends.external {
            adapter.shutdown().await;
        }
    }

    pub(crate) fn protocol_statuses(&self) -> Vec<ProtocolStatus> {
        let st = self.lock();
        let discoverable = matches!(st.last_presence_mode(), Some(true));
        self.backends
            .external
            .iter()
            .map(|adapter| {
                let state = st
                    .ext
                    .states
                    .get(&adapter.id())
                    .cloned()
                    .unwrap_or(ProtocolState::Starting);
                let ready = matches!(state, ProtocolState::Ready | ProtocolState::Degraded { .. });
                ProtocolStatus {
                    protocol: adapter.id(),
                    discoverable: discoverable && ready,
                    state,
                }
            })
            .collect()
    }

    /// Tell adapters the current presence if it changed since last time.
    pub(crate) fn sync_presence(self: &Arc<Self>) {
        if self.backends.external.is_empty() {
            return;
        }
        let presence = {
            let mut st = self.lock();
            let now = now_unix_ms();
            let visibility = st.visibility.current(now);
            let presence = match visibility.mode {
                Visibility::Everyone => Presence::Everyone {
                    name: st.settings.device_name.clone(),
                    kind: self.kind,
                    until: visibility.everyone_until,
                },
                _ => Presence::Hidden,
            };
            if st.ext.last_presence.as_ref() == Some(&presence) {
                return;
            }
            st.ext.last_presence = Some(presence.clone());
            presence
        };
        for adapter in &self.backends.external {
            let adapter = adapter.clone();
            let presence = presence.clone();
            self.rt
                .spawn(async move { adapter.set_presence(presence).await });
        }
        self.emit(Event::ProtocolsChanged(self.protocol_statuses()));
    }

    pub(crate) async fn set_browsing(&self, on: bool) {
        for adapter in &self.backends.external {
            adapter.set_browsing(on).await;
        }
    }

    /// Drop lost peers once their grace period is over.
    fn prune_external_later(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        self.rt.spawn(async move {
            tokio::time::sleep(LOST_PEER_GRACE + Duration::from_millis(100)).await;
            if let Some(inner) = weak.upgrade()
                && inner.lock().ext.peers.prune(Instant::now())
            {
                inner.refresh_devices();
            }
        });
    }

    pub(crate) fn is_external(&self, device: &DeviceId) -> bool {
        self.lock().ext.peers.get(device).is_some()
    }

    fn adapter(&self, protocol: ProtocolId) -> Result<Arc<dyn ExternalProtocol>> {
        self.backends
            .external
            .iter()
            .find(|adapter| adapter.id() == protocol)
            .cloned()
            .ok_or_else(|| Error::InvalidState(format!("{} is not running", protocol.as_str())))
    }

    /// The online peer behind `device`: protocol, key, name and caps.
    fn external_target(&self, device: &DeviceId) -> Result<(ExternalPeer, Device)> {
        let st = self.lock();
        let peer = st
            .ext
            .peers
            .get(device)
            .cloned()
            .ok_or_else(|| Error::DeviceNotFound(device.to_string()))?;
        let described = st
            .ext
            .peers
            .devices()
            .into_iter()
            .find(|d| d.id == *device)
            .ok_or_else(|| Error::DeviceNotFound(device.to_string()))?;
        if !described.online {
            return Err(Error::Offline);
        }
        Ok((peer, described))
    }

    // ------------------------------------------------------------- send

    pub(crate) async fn external_send_paths(
        self: &Arc<Self>,
        device: DeviceId,
        paths: Vec<PathBuf>,
    ) -> Result<TransferId> {
        let (peer, _) = self.external_target(&device)?;
        if !peer.caps.files {
            return Err(Error::InvalidInput(format!(
                "{} does not take files over {}",
                peer.name,
                peer.protocol.as_str()
            )));
        }
        let folders = peer.caps.folders;
        let planned = paths.clone();
        let (items, summary) =
            tokio::task::spawn_blocking(move || outgoing_from_paths(&planned, folders))
                .await
                .map_err(|e| Error::InvalidState(format!("planning task failed: {e}")))??;
        self.start_external_send(peer, device, items, summary, Some(paths))
    }

    pub(crate) fn external_send_text(
        self: &Arc<Self>,
        device: DeviceId,
        text: String,
    ) -> Result<TransferId> {
        let (peer, _) = self.external_target(&device)?;
        let item = if peer.caps.links && looks_like_link(&text) {
            OutgoingItem::Link(text.trim().to_string())
        } else if peer.caps.text {
            OutgoingItem::Text(text.clone())
        } else {
            return Err(Error::InvalidInput(format!(
                "{} does not take text over {}",
                peer.name,
                peer.protocol.as_str()
            )));
        };
        let summary = vec![TransferItem {
            name: text.chars().take(40).collect(),
            size: text.len() as u64,
            kind: ItemKind::Text,
            file_count: 1,
        }];
        self.start_external_send(peer, device, vec![item], summary, None)
    }

    fn start_external_send(
        self: &Arc<Self>,
        peer: ExternalPeer,
        device: DeviceId,
        items: Vec<OutgoingItem>,
        summary: Vec<TransferItem>,
        resend: Option<Vec<PathBuf>>,
    ) -> Result<TransferId> {
        let adapter = self.adapter(peer.protocol)?;
        let id = TransferId::random();
        let total = summary.iter().map(|item| item.size).sum();
        let transfer = new_transfer(
            id,
            Direction::Send,
            device,
            &peer.name,
            summary,
            total,
            peer.protocol,
        );
        let cancel = CancellationToken::new();
        self.register_transfer(transfer, cancel.clone(), None, resend);
        let inner = self.clone();
        self.rt.spawn(async move {
            let ctl = Arc::new(Ctl {
                inner: Arc::downgrade(&inner),
                id,
                cancel: cancel.clone(),
            });
            let offer = OutgoingOffer {
                items,
                thumbnail: None,
            };
            let result = adapter.send(&peer.key, offer, ctl).await;
            inner.update_transfer(&id, |transfer| match result {
                Ok(SendOutcome::Done) => {
                    transfer.state = TransferState::Done;
                    transfer.bytes_done = transfer.bytes_total;
                }
                Ok(SendOutcome::Declined) => transfer.state = TransferState::Declined,
                Ok(SendOutcome::Cancelled) => transfer.state = TransferState::Cancelled,
                Err(_) if cancel.is_cancelled() => transfer.state = TransferState::Cancelled,
                Err(err) => {
                    transfer.state = TransferState::Failed;
                    transfer.error = Some(err.to_string());
                }
            });
        });
        Ok(id)
    }

    // ---------------------------------------------------------- receive

    async fn external_incoming(
        self: &Arc<Self>,
        request: ExternalIncoming,
    ) -> Option<Box<dyn IncomingSink>> {
        let device = external_device_id(request.protocol, &request.key);
        let mut peer = {
            let mut st = self.lock();
            // Strangers may only send while this device is visible to everyone.
            if st.visibility.current(now_unix_ms()).mode != Visibility::Everyone {
                debug!("refused an external offer: not visible to everyone");
                return None;
            }
            let peer = st
                .ext
                .peers
                .devices()
                .into_iter()
                .find(|d| d.id == device)?;
            let waiting_here = st.ext.pending.get(&device).copied().unwrap_or(0);
            let waiting_all: usize = st.ext.pending.values().sum();
            if waiting_here >= MAX_PENDING_PER_PEER || waiting_all >= MAX_PENDING {
                debug!("refused an external offer: too many waiting");
                return None;
            }
            *st.ext.pending.entry(device).or_default() += 1;
            peer
        };
        // The offer may prove less than discovery did (e.g. no certificate).
        peer.auth = Some(request.auth);
        let _pending = PendingGuard {
            inner: self.clone(),
            peer: device,
        };

        let id = TransferId::random();
        let total = request.items.iter().map(|item| item.size).sum();
        let mut transfer = new_transfer(
            id,
            Direction::Receive,
            device,
            &peer.name,
            request.items.clone(),
            total,
            request.protocol,
        );
        // Kept on the transfer so that every later update still shows it.
        transfer.verification_code = request.verification_code.clone();
        let cancel = CancellationToken::new();
        let (decision_tx, decision_rx) = oneshot::channel();
        self.register_transfer(transfer.clone(), cancel.clone(), Some(decision_tx), None);
        let thumbnail = request.thumbnail.filter(acceptable_thumbnail);
        self.emit(Event::IncomingRequest(IncomingRequest {
            transfer,
            peer: peer.clone(),
            text_preview: request
                .text_preview
                .map(|text| text.chars().take(TEXT_PREVIEW_CHARS).collect()),
            thumbnail,
            verification_code: request.verification_code,
            identity_changed: request.identity_changed,
        }));

        // The adapter may drop this future (the sender gave up): the
        // transfer must not stay waiting.
        let abandoned = Abandoned {
            inner: self.clone(),
            id,
            armed: true,
        };
        let accepted = tokio::select! {
            decision = decision_rx => decision.unwrap_or(false),
            _ = tokio::time::sleep(DECISION_TIMEOUT) => false,
            _ = cancel.cancelled() => false,
            _ = self.shutdown.cancelled() => false,
        };
        abandoned.disarm();
        if !accepted {
            self.update_transfer(&id, |transfer| {
                if !transfer.state.is_final() {
                    transfer.state = if cancel.is_cancelled() {
                        TransferState::Cancelled
                    } else {
                        TransferState::Declined
                    };
                }
            });
            return None;
        }
        self.update_transfer(&id, |transfer| transfer.state = TransferState::Transferring);
        Some(Box::new(ExtSink::new(
            self.clone(),
            id,
            self.download_dir(),
            total,
            cancel,
        )))
    }

    /// Set the absolute progress of a transfer; one event per
    /// [`PROGRESS_INTERVAL`] at most.
    fn set_progress(&self, id: &TransferId, done: u64) {
        let snapshot = {
            let mut st = self.lock();
            let Some(slot) = st.transfers.get_mut(id) else {
                return;
            };
            slot.transfer.bytes_done = done;
            let started = slot.transfer.state == TransferState::Waiting;
            if started {
                slot.transfer.state = TransferState::Transferring;
            }
            if !started && slot.last_emit.elapsed() < PROGRESS_INTERVAL {
                return;
            }
            slot.last_emit = Instant::now();
            slot.transfer.clone()
        };
        self.emit(Event::TransferUpdated(snapshot));
    }
}

impl super::State {
    /// Whether adapters were last told the device is visible to everyone.
    fn last_presence_mode(&self) -> Option<bool> {
        self.ext
            .last_presence
            .as_ref()
            .map(|presence| matches!(presence, Presence::Everyone { .. }))
    }
}

fn new_transfer(
    id: TransferId,
    direction: Direction,
    peer: DeviceId,
    peer_name: &str,
    items: Vec<TransferItem>,
    total: u64,
    protocol: ProtocolId,
) -> Transfer {
    Transfer {
        id,
        direction,
        peer_id: peer,
        peer_name: peer_name.to_string(),
        items,
        state: TransferState::Waiting,
        bytes_done: 0,
        bytes_total: total,
        error: None,
        text: None,
        saved_paths: Vec::new(),
        created_at: now_unix_ms(),
        resumed_bytes: 0,
        resumable: false,
        direct: false,
        protocol,
        verification_code: None,
    }
}

fn acceptable_thumbnail(thumbnail: &Thumbnail) -> bool {
    thumbnail.data.len() <= MAX_THUMBNAIL_BYTES
        && matches!(thumbnail.mime.as_str(), "image/jpeg" | "image/png")
}

/// A single http(s) URL and nothing else.
fn looks_like_link(text: &str) -> bool {
    let text = text.trim();
    (text.starts_with("https://") || text.starts_with("http://"))
        && !text.chars().any(char::is_whitespace)
}

/// Turn paths into adapter items and the summary shown in the transfer list.
/// Blocking (walks folders).
fn outgoing_from_paths(
    paths: &[PathBuf],
    folders: bool,
) -> Result<(Vec<OutgoingItem>, Vec<TransferItem>)> {
    let mut items = Vec::new();
    let mut summary = Vec::new();
    for path in paths {
        let meta = fs::metadata(path)?;
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .ok_or_else(|| Error::InvalidInput(format!("{} has no name", path.display())))?;
        if meta.is_file() {
            items.push(OutgoingItem::File {
                path: path.clone(),
                name: name.clone(),
                size: meta.len(),
                mime: None,
            });
            summary.push(TransferItem {
                name,
                size: meta.len(),
                kind: ItemKind::File,
                file_count: 1,
            });
        } else if meta.is_dir() {
            let mut files = Vec::new();
            walk(path, 0, &mut files)?;
            let size = files.iter().map(|(_, size)| size).sum();
            summary.push(TransferItem {
                name: name.clone(),
                size,
                kind: ItemKind::Folder,
                file_count: files.len() as u64,
            });
            if folders {
                items.push(OutgoingItem::Folder {
                    path: path.clone(),
                    name,
                });
            } else {
                for (file, size) in files {
                    let name = file
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    items.push(OutgoingItem::File {
                        path: file,
                        name,
                        size,
                        mime: None,
                    });
                }
            }
        } else {
            return Err(Error::InvalidInput(format!(
                "{} is neither a file nor a folder",
                path.display()
            )));
        }
    }
    Ok((items, summary))
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, u64)>) -> Result<()> {
    if depth >= MAX_DEPTH {
        return Err(Error::InvalidInput(format!(
            "{} is nested too deeply",
            dir.display()
        )));
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.collect::<io::Result<_>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let kind = entry.file_type()?;
        // Links are skipped: they could point anywhere.
        if kind.is_dir() {
            walk(&entry.path(), depth + 1, out)?;
        } else if kind.is_file() {
            out.push((entry.path(), entry.metadata()?.len()));
            if out.len() > MAX_EXPANDED_FILES {
                return Err(Error::InvalidInput("too many files in the folder".into()));
            }
        }
    }
    Ok(())
}

/// Progress of an outgoing external transfer.
struct Ctl {
    inner: Weak<Inner>,
    id: TransferId,
    cancel: CancellationToken,
}

impl TransferCtl for Ctl {
    fn waiting(&self) {
        if let Some(inner) = self.inner.upgrade() {
            inner.update_transfer(&self.id, |transfer| transfer.state = TransferState::Waiting);
        }
    }

    fn progress(&self, bytes_done: u64) {
        if let Some(inner) = self.inner.upgrade() {
            inner.set_progress(&self.id, bytes_done);
        }
    }

    fn cancelled(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn verification_code(&self, code: &str) {
        if let Some(inner) = self.inner.upgrade() {
            let code = code.to_string();
            inner.update_transfer(&self.id, |transfer| transfer.verification_code = Some(code));
        }
    }
}

/// Writes an accepted external transfer into the download folder.
///
/// Every name goes through [`sanitize`]: top-level names are reserved with
/// [`sanitize::reserve_unique`] (never overwriting anything), nested paths
/// are mapped by a [`PathMapper`]. Data goes to `.freedrop-part` files that
/// are renamed when the transfer finishes and removed if it does not.
struct ExtSink {
    inner: Arc<Inner>,
    id: TransferId,
    root: PathBuf,
    /// Most bytes accepted: the declared total, or unlimited if none.
    limit: u64,
    written: Arc<AtomicU64>,
    /// Sender's top-level folder name → the folder reserved for it.
    tops: HashMap<String, (PathBuf, PathMapper)>,
    /// (part file, final path) of every file.
    parts: Vec<(PathBuf, PathBuf)>,
    /// Reserved names (empty files and folders) to remove on failure.
    reserved: Vec<(PathBuf, Slot)>,
    saved: Vec<PathBuf>,
    texts: Vec<String>,
    cancel: CancellationToken,
    finished: bool,
}

impl ExtSink {
    fn new(
        inner: Arc<Inner>,
        id: TransferId,
        root: PathBuf,
        declared: u64,
        cancel: CancellationToken,
    ) -> Self {
        ExtSink {
            inner,
            id,
            root,
            limit: if declared == 0 { u64::MAX } else { declared },
            written: Arc::new(AtomicU64::new(0)),
            tops: HashMap::new(),
            parts: Vec::new(),
            reserved: Vec::new(),
            saved: Vec::new(),
            texts: Vec::new(),
            cancel,
            finished: false,
        }
    }

    fn target_for(&mut self, path: &[String]) -> Result<PathBuf> {
        fs::create_dir_all(&self.root)?;
        match path {
            [] => Err(Error::Protocol("file without a name".into())),
            [name] => {
                let target = sanitize::reserve_unique(&self.root, name, Slot::File)?;
                self.reserved.push((target.clone(), Slot::File));
                self.saved.push(target.clone());
                Ok(target)
            }
            [top, rest @ ..] => {
                if !self.tops.contains_key(top) {
                    let dir = sanitize::reserve_unique(&self.root, top, Slot::Dir)?;
                    self.reserved.push((dir.clone(), Slot::Dir));
                    self.saved.push(dir.clone());
                    self.tops.insert(top.clone(), (dir, PathMapper::new()));
                }
                let (dir, mapper) = self.tops.get_mut(top).expect("inserted above");
                let relative = mapper.map_file(rest)?;
                let target = sanitize::safe_join(dir, &relative)?;
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                Ok(target)
            }
        }
    }

    fn cleanup(&mut self) {
        for (part, _) in &self.parts {
            let _ = fs::remove_file(part);
        }
        for (path, slot) in self.reserved.iter().rev() {
            let _ = match slot {
                Slot::File => fs::remove_file(path),
                Slot::Dir => fs::remove_dir_all(path),
            };
        }
    }

    fn end(&mut self, state: TransferState, error: Option<String>) {
        self.finished = true;
        self.inner.update_transfer(&self.id, |transfer| {
            transfer.state = state;
            transfer.error = error;
        });
    }
}

#[async_trait]
impl IncomingSink for ExtSink {
    async fn file(
        &mut self,
        path: &[String],
        _size: Option<u64>,
    ) -> Result<Box<dyn AsyncWrite + Send + Unpin>> {
        if self.cancel.is_cancelled() {
            return Err(Error::InvalidState("cancelled".into()));
        }
        let target = self.target_for(path)?;
        let mut part = target.clone().into_os_string();
        part.push(PART_SUFFIX);
        let part = PathBuf::from(part);
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&part)
            .await?;
        self.parts.push((part, target));
        Ok(Box::new(CountingWriter {
            file,
            inner: Arc::downgrade(&self.inner),
            id: self.id,
            written: self.written.clone(),
            limit: self.limit,
        }))
    }

    async fn text(&mut self, text: String) -> Result<()> {
        self.texts.push(text);
        Ok(())
    }

    async fn link(&mut self, url: String) -> Result<()> {
        self.texts.push(url);
        Ok(())
    }

    async fn finish(mut self: Box<Self>) -> Result<()> {
        for (part, target) in std::mem::take(&mut self.parts) {
            if let Err(err) = tokio::fs::rename(&part, &target).await {
                self.parts.push((part, target));
                self.cleanup();
                let reason = format!("could not store a received file: {err}");
                self.end(TransferState::Failed, Some(reason.clone()));
                return Err(Error::Storage(reason));
            }
        }
        self.finished = true;
        let saved = std::mem::take(&mut self.saved);
        let text = (!self.texts.is_empty()).then(|| self.texts.join("\n"));
        let written = self.written.load(Ordering::Relaxed);
        self.inner.update_transfer(&self.id, |transfer| {
            transfer.state = TransferState::Done;
            transfer.bytes_done = transfer.bytes_total.max(written);
            transfer.saved_paths = saved;
            transfer.text = text;
        });
        Ok(())
    }

    async fn fail(mut self: Box<Self>, reason: &str) {
        self.cleanup();
        let state = if self.cancel.is_cancelled() {
            TransferState::Cancelled
        } else {
            TransferState::Failed
        };
        self.end(state, Some(reason.to_string()));
    }

    fn cancelled(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

impl Drop for ExtSink {
    fn drop(&mut self) {
        if !self.finished {
            // The adapter dropped the sink without finishing: treat as failed.
            self.cleanup();
            self.end(
                TransferState::Failed,
                Some("the transfer ended unexpectedly".into()),
            );
        }
    }
}

/// Counts written bytes into the transfer's progress and stops at the limit.
struct CountingWriter {
    file: tokio::fs::File,
    inner: Weak<Inner>,
    id: TransferId,
    written: Arc<AtomicU64>,
    limit: u64,
}

impl AsyncWrite for CountingWriter {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let so_far = self.written.load(Ordering::Relaxed);
        if so_far.saturating_add(buf.len() as u64) > self.limit {
            return Poll::Ready(Err(io::Error::other(
                "the sender sent more than it announced",
            )));
        }
        let poll = Pin::new(&mut self.file).poll_write(cx, buf);
        if let Poll::Ready(Ok(n)) = &poll {
            let done = self.written.fetch_add(*n as u64, Ordering::Relaxed) + *n as u64;
            if let Some(inner) = self.inner.upgrade() {
                inner.set_progress(&self.id, done);
            }
        }
        poll
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.file).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.file).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_single_urls() {
        assert!(looks_like_link(" https://example.com/a?b=c "));
        assert!(!looks_like_link("see https://example.com"));
        assert!(!looks_like_link("ftp://example.com"));
    }

    #[test]
    fn folders_expand_for_peers_without_folder_support() {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path().join("photos");
        fs::create_dir_all(top.join("2026")).unwrap();
        fs::write(top.join("a.jpg"), b"aaaa").unwrap();
        fs::write(top.join("2026").join("b.jpg"), b"bb").unwrap();

        let (items, summary) = outgoing_from_paths(std::slice::from_ref(&top), false).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].kind, ItemKind::Folder);
        assert_eq!(summary[0].size, 6);
        assert_eq!(summary[0].file_count, 2);

        let (items, _) = outgoing_from_paths(&[top], true).unwrap();
        assert!(matches!(items.as_slice(), [OutgoingItem::Folder { .. }]));
    }
}
