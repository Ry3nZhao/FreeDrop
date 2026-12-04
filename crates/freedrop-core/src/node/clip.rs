//! Clipboard sync engine.
//!
//! ```text
//! copier                                      paster
//!   | (user copies)                              |
//!   | dial, Hello ... ClipboardAnnounce  ----->  |  claims its clipboard with
//!   |   {id, kinds:[mime,size], time, ttl}       |  promises, no data yet
//!   |                                            | (user pastes)
//!   | <-----  ClipboardFetch {id, mime}          |  new stream on the paster's
//!   | ClipboardData {size, hash} + bytes  ---->  |  own connection
//! ```
//!
//! Connections are opened on demand and kept for a little longer than an
//! offer lives ("warm links"); while nobody copies anything there is no
//! connection and no keep-alive traffic at all.
//!
//! Only current group members are ever told about clipboard content or
//! served any: announcements go out over connections pinned to a member's
//! device ID, incoming announcements and fetches are checked against the
//! authenticated peer ID.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};

use super::{Inner, Session};
use crate::backend::BiStream;
use crate::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, ClipboardState, ClipboardStatus, LocalChange,
    OFFER_TTL, OfferId, OfferedKind, RemoteOffer, SUPPORTED_MIMES, SkipReason,
};
use crate::id::DeviceId;
use crate::model::Visibility;
use crate::proto::{
    self, ClipboardAnnounce, ClipboardData, ClipboardFetch, ErrorMsg, caps, close, errcode,
};
use crate::util::{now_unix_ms, random_bytes};
use crate::{Error, Result};

/// Longest a paste waits for the other device.
const FETCH_TIMEOUT: Duration = Duration::from_secs(15);
/// Links unused for this long are closed.
const LINK_IDLE: Duration = Duration::from_secs(OFFER_TTL.as_secs() + 30);
/// How long content received from another device is remembered so that a
/// clipboard manager re-publishing it is not mistaken for a new local copy.
const ECHO_MEMORY: Duration = Duration::from_secs(5 * 60);

/// What this device currently offers to the others.
struct Outgoing {
    id: [u8; 16],
    items: Arc<Vec<ClipboardItem>>,
    created: Instant,
    /// How long the content may be fetched.
    ttl: Duration,
    /// Copy time, milliseconds since the Unix epoch.
    time: u64,
    announced: HashSet<DeviceId>,
}

/// What another device currently offers to this one.
struct Incoming {
    id: OfferId,
    from: DeviceId,
    kinds: Vec<OfferedKind>,
    expires: Instant,
    /// Representations fetched so far.
    cache: HashMap<String, Arc<Vec<u8>>>,
}

/// A connection this device dialled for clipboard traffic.
struct Link {
    session: Arc<Session>,
    last_used: Instant,
}

#[derive(Default)]
pub(crate) struct ClipState {
    backend: Option<Arc<dyn ClipboardBackend>>,
    unsupported: Option<String>,
    outgoing: Option<Outgoing>,
    incoming: Option<Incoming>,
    /// Digests of content recently received from other devices.
    recent: VecDeque<([u8; 32], Instant)>,
    last_sync_at: Option<u64>,
    links: HashMap<DeviceId, Link>,
}

fn item_digest(mime: &str, data: &[u8]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new();
    hasher.update(mime.as_bytes());
    hasher.update(&[0]);
    hasher.update(data);
    *hasher.finalize().as_bytes()
}

/// The engine as handed to backends.
struct Host {
    inner: Weak<Inner>,
    runtime: tokio::runtime::Handle,
}

impl ClipboardHost for Host {
    fn local_change(&self, change: LocalChange) {
        if let Some(inner) = self.inner.upgrade() {
            self.runtime
                .spawn(async move { local_change(&inner, change).await });
        }
    }

    fn fetch(&self, offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
        let inner = self
            .inner
            .upgrade()
            .ok_or_else(|| Error::InvalidState("the node is gone".into()))?;
        let (offer, mime) = (*offer, mime.to_string());
        self.runtime.block_on(async move {
            tokio::time::timeout(FETCH_TIMEOUT, fetch(&inner, offer, &mime))
                .await
                .unwrap_or(Err(Error::Timeout))
        })
    }

    fn max_bytes(&self) -> u64 {
        self.inner
            .upgrade()
            .map_or(0, |inner| inner.lock().clipboard_config.max_bytes)
    }
}

impl Inner {
    fn clip_lock(&self) -> std::sync::MutexGuard<'_, ClipState> {
        self.clip.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A backend is attached and the user's switch is on.
    pub(crate) fn clip_enabled(&self) -> bool {
        let switched_on = self.lock().settings.clipboard_sync;
        switched_on && self.clip_lock().backend.is_some()
    }

    /// Enabled and reachable: with visibility `off` nothing can connect to
    /// this device, so announcing would only promise content nobody can get.
    fn clip_active(&self) -> bool {
        self.clip_enabled() && self.lock().visibility.current(now_unix_ms()).mode != Visibility::Off
    }
}

// ------------------------------------------------------------- lifecycle

pub(crate) fn start(inner: &Arc<Inner>, backend: Arc<dyn ClipboardBackend>) -> Result<()> {
    let runtime = tokio::runtime::Handle::try_current().map_err(|_| {
        Error::InvalidState("clipboard_start must be called inside the async runtime".into())
    })?;
    if inner.clip_lock().backend.is_some() {
        return Err(Error::InvalidState(
            "clipboard sync is already running".into(),
        ));
    }
    backend.start(Arc::new(Host {
        inner: Arc::downgrade(inner),
        runtime,
    }))?;
    info!("clipboard sync started with the {} backend", backend.name());
    let mut clip = inner.clip_lock();
    clip.backend = Some(backend);
    clip.unsupported = None;
    Ok(())
}

pub(crate) fn stop(inner: &Arc<Inner>) {
    let (backend, links) = {
        let mut clip = inner.clip_lock();
        clip.outgoing = None;
        clip.incoming = None;
        (clip.backend.take(), std::mem::take(&mut clip.links))
    };
    for link in links.into_values() {
        link.session.conn.close(close::DONE, "");
    }
    if let Some(backend) = backend {
        backend.stop();
    }
}

pub(crate) fn mark_unsupported(inner: &Arc<Inner>, reason: String) {
    inner.clip_lock().unsupported = Some(reason);
}

pub(crate) fn status(inner: &Arc<Inner>) -> ClipboardStatus {
    let (enabled, max_bytes) = {
        let st = inner.lock();
        (st.settings.clipboard_sync, st.clipboard_config.max_bytes)
    };
    let clip = inner.clip_lock();
    let state = if clip.backend.is_some() {
        ClipboardState::Running
    } else if clip.unsupported.is_some() {
        ClipboardState::Unsupported
    } else {
        ClipboardState::Stopped
    };
    ClipboardStatus {
        state,
        supported: state != ClipboardState::Unsupported,
        enabled,
        backend: clip
            .backend
            .as_ref()
            .map(|backend| backend.name().to_string()),
        reason: clip.unsupported.clone(),
        last_sync_at: clip.last_sync_at,
        max_bytes,
    }
}

/// The user flipped the switch (or changed the limit): if sync is now off,
/// take back whatever is currently shared.
pub(crate) fn settings_changed(inner: &Arc<Inner>) {
    if inner.clip_enabled() {
        return;
    }
    let (backend, incoming, outgoing) = {
        let mut clip = inner.clip_lock();
        (
            clip.backend.clone(),
            clip.incoming.take(),
            clip.outgoing.take(),
        )
    };
    if let (Some(backend), Some(incoming)) = (backend, incoming) {
        tokio::task::spawn_blocking(move || {
            let _ = backend.withdraw(&incoming.id);
        });
    }
    if let Some(outgoing) = outgoing {
        send_withdrawal(inner, outgoing);
    }
}

/// Periodic housekeeping: close links nobody used for a while.
pub(crate) fn tick(inner: &Arc<Inner>) {
    let idle: Vec<Link> = {
        let mut clip = inner.clip_lock();
        let peers: Vec<DeviceId> = clip
            .links
            .iter()
            .filter(|(_, link)| link.last_used.elapsed() >= LINK_IDLE)
            .map(|(peer, _)| *peer)
            .collect();
        peers
            .iter()
            .filter_map(|peer| clip.links.remove(peer))
            .collect()
    };
    for link in idle {
        link.session.conn.close(close::DONE, "idle");
    }
}

// ------------------------------------------------------------------ links

/// The warm connection to `peer`, dialling if there is none.
async fn link(inner: &Arc<Inner>, peer: DeviceId) -> Result<Arc<Session>> {
    if let Some(link) = inner.clip_lock().links.get_mut(&peer) {
        link.last_used = Instant::now();
        return Ok(link.session.clone());
    }
    let session = Arc::new(inner.connect_device(&peer).await?);
    inner.clip_lock().links.insert(
        peer,
        Link {
            session: session.clone(),
            last_used: Instant::now(),
        },
    );
    Ok(session)
}

fn drop_link(inner: &Arc<Inner>, peer: &DeviceId) {
    if let Some(link) = inner.clip_lock().links.remove(peer) {
        link.session.conn.close(close::DONE, "");
    }
}

// ------------------------------------------------------------- announcing

/// Keep only what can be synced and apply the size limit.
fn normalise(change: LocalChange, max_bytes: u64) -> LocalChange {
    let LocalChange::Content(items) = change else {
        return change;
    };
    let mut kept: Vec<ClipboardItem> = Vec::new();
    for item in items {
        let supported = SUPPORTED_MIMES.contains(&item.mime.as_str());
        if supported && !item.data.is_empty() && !kept.iter().any(|other| other.mime == item.mime) {
            kept.push(item);
        }
    }
    if kept.is_empty() {
        return LocalChange::Skipped(SkipReason::Unsupported);
    }
    let total: u64 = kept.iter().map(|item| item.data.len() as u64).sum();
    if total > max_bytes {
        return LocalChange::Skipped(SkipReason::TooLarge);
    }
    LocalChange::Content(kept)
}

/// The user copied something on this device.
async fn local_change(inner: &Arc<Inner>, change: LocalChange) {
    if !inner.clip_enabled() {
        return;
    }
    let config = inner.lock().clipboard_config;
    let ttl = Duration::from_secs(config.ttl_secs).min(OFFER_TTL);
    match normalise(change, config.max_bytes) {
        LocalChange::Content(items) => {
            let digests: Vec<[u8; 32]> = items
                .iter()
                .map(|item| item_digest(&item.mime, &item.data))
                .collect();
            let id: [u8; 16] = random_bytes();
            {
                let mut clip = inner.clip_lock();
                clip.recent.retain(|(_, at)| at.elapsed() < ECHO_MEMORY);
                let echo = digests
                    .iter()
                    .all(|digest| clip.recent.iter().any(|(known, _)| known == digest));
                if echo {
                    debug!("clipboard change is content we received ourselves, not announcing");
                    return;
                }
                debug!(
                    "local clipboard change {:?}: {items:?}, announcing to my devices",
                    OfferId(id)
                );
                // A local copy replaces whatever another device offered.
                clip.incoming = None;
                clip.outgoing = Some(Outgoing {
                    id,
                    items: Arc::new(items),
                    created: Instant::now(),
                    ttl,
                    time: now_unix_ms(),
                    announced: HashSet::new(),
                });
            }
            announce_pending(inner);
            let inner = inner.clone();
            tokio::spawn(async move {
                tokio::time::sleep(ttl).await;
                let mut clip = inner.clip_lock();
                if clip.outgoing.as_ref().is_some_and(|out| out.id == id) {
                    clip.outgoing = None;
                }
            });
        }
        LocalChange::Skipped(reason) => {
            debug!("local clipboard change is not synced: {reason:?}");
            let outgoing = {
                let mut clip = inner.clip_lock();
                clip.incoming = None;
                clip.outgoing.take()
            };
            // The earlier content is no longer what this device holds.
            if let Some(outgoing) = outgoing {
                send_withdrawal(inner, outgoing);
            }
        }
    }
}

fn send_withdrawal(inner: &Arc<Inner>, outgoing: Outgoing) {
    let message = ClipboardAnnounce {
        id: outgoing.id,
        kinds: Vec::new(),
        time: now_unix_ms(),
        ttl_ms: 0,
    };
    for peer in outgoing.announced {
        let inner = inner.clone();
        let message = message.clone();
        tokio::spawn(async move {
            if let Err(err) = send_announce(&inner, peer, &message).await {
                debug!(
                    "could not withdraw clipboard offer at {}: {err}",
                    peer.short()
                );
            }
        });
    }
}

/// Announce the current offer to every paired device that is online and
/// has not been told yet. Called after a copy and whenever devices appear.
pub(crate) fn announce_pending(inner: &Arc<Inner>) {
    if inner.clip_lock().outgoing.is_none() || !inner.clip_active() {
        return;
    }
    let online = inner.online_members();
    let targets: Vec<(DeviceId, ClipboardAnnounce)> = {
        let mut clip = inner.clip_lock();
        let Some(outgoing) = clip.outgoing.as_mut() else {
            return;
        };
        let remaining = outgoing.ttl.saturating_sub(outgoing.created.elapsed());
        if remaining.is_zero() {
            return;
        }
        let message = ClipboardAnnounce {
            id: outgoing.id,
            kinds: outgoing
                .items
                .iter()
                .map(|item| OfferedKind {
                    mime: item.mime.clone(),
                    size: item.data.len() as u64,
                })
                .collect(),
            time: outgoing.time,
            ttl_ms: remaining.as_millis() as u64,
        };
        online
            .into_iter()
            .filter(|peer| outgoing.announced.insert(*peer))
            .map(|peer| (peer, message.clone()))
            .collect()
    };
    for (peer, message) in targets {
        let inner = inner.clone();
        tokio::spawn(async move {
            match send_announce(&inner, peer, &message).await {
                Ok(()) => debug!(
                    "announced clipboard {:?} to {}",
                    OfferId(message.id),
                    peer.short()
                ),
                Err(err) => {
                    debug!(
                        "clipboard announcement {:?} to {} failed: {err}",
                        OfferId(message.id),
                        peer.short()
                    );
                    // Let a later sighting of the device try again.
                    let mut clip = inner.clip_lock();
                    if let Some(outgoing) = clip.outgoing.as_mut()
                        && outgoing.id == message.id
                    {
                        outgoing.announced.remove(&peer);
                    }
                }
            }
        });
    }
}

async fn send_announce(
    inner: &Arc<Inner>,
    peer: DeviceId,
    message: &ClipboardAnnounce,
) -> Result<()> {
    for attempt in 0..2 {
        let session = link(inner, peer).await?;
        if !session.has_cap(caps::CLIPBOARD) {
            // The peer does not run clipboard sync right now; do not keep a
            // connection (and its stale capability list) around.
            debug!("{} does not sync the clipboard right now", peer.short());
            drop_link(inner, &peer);
            return Ok(());
        }
        match session.send_control(message).await {
            Ok(()) => return Ok(()),
            // A cached link may have died; retry once on a fresh one.
            Err(err) if attempt == 0 => {
                debug!(
                    "clipboard link to {} is stale ({err}), reconnecting",
                    peer.short()
                );
                drop_link(inner, &peer);
            }
            Err(err) => return Err(err),
        }
    }
    Err(Error::Offline)
}

// -------------------------------------------------------------- receiving

/// A peer told us about clipboard content (control stream).
pub(crate) async fn on_announce(inner: &Arc<Inner>, peer: DeviceId, message: ClipboardAnnounce) {
    if !inner.clip_enabled() {
        return;
    }
    if !inner.is_member(&peer) {
        debug!(
            "ignoring clipboard announcement from non-member {}",
            peer.short()
        );
        return;
    }
    let max_bytes = inner.lock().clipboard_config.max_bytes;
    let mut kinds: Vec<OfferedKind> = Vec::new();
    for kind in &message.kinds {
        let supported = SUPPORTED_MIMES.contains(&kind.mime.as_str());
        if supported && kind.size > 0 && !kinds.iter().any(|other| other.mime == kind.mime) {
            kinds.push(kind.clone());
        }
    }
    let total = kinds
        .iter()
        .fold(0u64, |sum, kind| sum.saturating_add(kind.size));
    if total > max_bytes {
        debug!(
            "clipboard content of {} exceeds the size limit",
            peer.short()
        );
        kinds.clear();
    }
    let ttl = Duration::from_millis(message.ttl_ms).min(OFFER_TTL);
    let id = OfferId(message.id);

    enum Action {
        Offer(RemoteOffer),
        Withdraw(OfferId),
    }
    let (backend, action) = {
        let mut clip = inner.clip_lock();
        let Some(backend) = clip.backend.clone() else {
            return;
        };
        if kinds.is_empty() || ttl.is_zero() {
            // Withdrawal, or nothing we can use: the peer's earlier offer is void.
            match clip.incoming.take_if(|incoming| incoming.from == peer) {
                Some(old) => (backend, Action::Withdraw(old.id)),
                None => return,
            }
        } else {
            if clip
                .incoming
                .as_ref()
                .is_some_and(|incoming| incoming.id == id)
            {
                return;
            }
            clip.incoming = Some(Incoming {
                id,
                from: peer,
                kinds: kinds.clone(),
                expires: Instant::now() + ttl,
                cache: HashMap::new(),
            });
            // Our own older content is no longer the newest clipboard.
            clip.outgoing = None;
            (
                backend,
                Action::Offer(RemoteOffer {
                    id,
                    from: peer,
                    kinds,
                }),
            )
        }
    };

    match action {
        Action::Withdraw(old) => {
            debug!("clipboard offer {old:?} withdrawn by {}", peer.short());
            let _ = tokio::task::spawn_blocking(move || backend.withdraw(&old)).await;
        }
        Action::Offer(offer) => {
            debug!(
                "clipboard offer {:?} from {}: {:?}",
                offer.id,
                peer.short(),
                offer.kinds
            );
            let placed = tokio::task::spawn_blocking(move || backend.offer(offer)).await;
            if !matches!(placed, Ok(Ok(()))) {
                warn!("the clipboard backend could not take the remote offer");
                inner
                    .clip_lock()
                    .incoming
                    .take_if(|incoming| incoming.id == id);
                return;
            }
            let expiry = inner.clone();
            tokio::spawn(async move {
                tokio::time::sleep(ttl).await;
                expire(&expiry, id).await;
            });
            // Connect now so that a paste does not have to wait for a
            // handshake.
            let warm = inner.clone();
            tokio::spawn(async move {
                let _ = link(&warm, peer).await;
            });
        }
    }
}

/// An incoming offer ran out: put the local clipboard back.
async fn expire(inner: &Arc<Inner>, id: OfferId) {
    let backend = {
        let mut clip = inner.clip_lock();
        if clip
            .incoming
            .take_if(|incoming| incoming.id == id)
            .is_none()
        {
            return;
        }
        clip.backend.clone()
    };
    if let Some(backend) = backend {
        let _ = tokio::task::spawn_blocking(move || backend.withdraw(&id)).await;
    }
}

/// Something is being pasted: get the content from the announcing device.
async fn fetch(inner: &Arc<Inner>, id: OfferId, mime: &str) -> Result<Vec<u8>> {
    let gone = || Error::InvalidState("the clipboard content is no longer available".into());
    if !inner.clip_enabled() {
        return Err(gone());
    }
    let (from, announced) = {
        let clip = inner.clip_lock();
        let incoming = clip
            .incoming
            .as_ref()
            .filter(|incoming| incoming.id == id && Instant::now() < incoming.expires)
            .ok_or_else(gone)?;
        if let Some(cached) = incoming.cache.get(mime) {
            return Ok(cached.as_ref().clone());
        }
        let kind = incoming
            .kinds
            .iter()
            .find(|kind| kind.mime == mime)
            .ok_or_else(gone)?;
        (incoming.from, kind.size)
    };

    let started = Instant::now();
    let mut result = fetch_once(inner, from, id, mime, announced).await;
    if matches!(result, Err(Error::Transport(_) | Error::Io(_))) {
        // The warm link may have died; try once more on a fresh connection.
        drop_link(inner, &from);
        result = fetch_once(inner, from, id, mime, announced).await;
    }
    let data = result?;
    debug!(
        "fetched clipboard {id:?}: {} bytes of {mime} from {} in {:?}",
        data.len(),
        from.short(),
        started.elapsed()
    );

    let mut clip = inner.clip_lock();
    clip.last_sync_at = Some(now_unix_ms());
    clip.recent
        .push_back((item_digest(mime, &data), Instant::now()));
    if let Some(incoming) = clip.incoming.as_mut()
        && incoming.id == id
    {
        incoming
            .cache
            .insert(mime.to_string(), Arc::new(data.clone()));
    }
    Ok(data)
}

async fn fetch_once(
    inner: &Arc<Inner>,
    from: DeviceId,
    id: OfferId,
    mime: &str,
    announced: u64,
) -> Result<Vec<u8>> {
    let session = link(inner, from).await?;
    let mut stream = session.conn.open_stream().await?;
    proto::send(
        &mut stream.send,
        &ClipboardFetch {
            id: id.0,
            mime: mime.to_string(),
        },
    )
    .await?;
    let header: ClipboardData = proto::recv(&mut stream.recv).await?;
    if header.id != id.0 || header.mime != mime || header.size > announced {
        return Err(Error::protocol(
            "clipboard data does not match the announcement",
        ));
    }
    let mut data = vec![0u8; header.size as usize];
    stream.recv.read_exact(&mut data).await?;
    if *blake3::hash(&data).as_bytes() != header.hash {
        return Err(Error::Crypto(
            "clipboard content failed its integrity check".into(),
        ));
    }
    Ok(data)
}

/// A peer asks for content we announced (first frame of a new stream).
pub(crate) async fn serve_fetch(
    inner: Arc<Inner>,
    session: Arc<Session>,
    mut stream: BiStream,
    request: ClipboardFetch,
) {
    let allowed = inner.clip_enabled() && inner.is_member(&session.peer_id);
    let found: Option<(Arc<Vec<ClipboardItem>>, usize)> = if allowed {
        let clip = inner.clip_lock();
        clip.outgoing
            .as_ref()
            .filter(|outgoing| {
                outgoing.id == request.id && outgoing.created.elapsed() < outgoing.ttl
            })
            .and_then(|outgoing| {
                outgoing
                    .items
                    .iter()
                    .position(|item| item.mime == request.mime)
                    .map(|index| (outgoing.items.clone(), index))
            })
    } else {
        None
    };
    let Some((items, index)) = found else {
        let reply = if allowed {
            ErrorMsg::new(
                errcode::GONE,
                "that clipboard content is no longer available",
            )
        } else {
            debug!("refusing clipboard fetch from {}", session.peer_id.short());
            ErrorMsg::new(errcode::NOT_ACCEPTING, "clipboard sync is not available")
        };
        let _ = proto::send(&mut stream.send, &reply).await;
        let _ = stream.send.shutdown().await;
        return;
    };
    let item = &items[index];
    let header = ClipboardData {
        id: request.id,
        mime: item.mime.clone(),
        size: item.data.len() as u64,
        hash: *blake3::hash(&item.data).as_bytes(),
    };
    let sent = async {
        proto::send(&mut stream.send, &header).await?;
        stream.send.write_all(&item.data).await?;
        stream.send.shutdown().await?;
        Ok::<(), Error>(())
    };
    match sent.await {
        Ok(()) => {
            debug!(
                "served {} bytes of {} to {}",
                item.data.len(),
                item.mime,
                session.peer_id.short()
            );
            inner.clip_lock().last_sync_at = Some(now_unix_ms());
        }
        Err(err) => debug!(
            "clipboard fetch by {} failed: {err}",
            session.peer_id.short()
        ),
    }
}
