//! Sending and receiving files, folders and text.
//!
//! One transfer uses one connection and one stream:
//!
//! ```text
//! sender                         receiver
//!   | TransferOffer  ------------->  |   (user or trust policy decides)
//!   | <------------- TransferAnswer  |
//!   | TransferEntry + raw bytes -->  |   repeated for every file
//!   | TransferEnd (BLAKE3) ------->  |   (verify, move into place)
//!   | <------------- TransferResult  |
//! ```
//!
//! Cancelling closes the connection with [`close::CANCELLED`].

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufWriter};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::session::linger;
use super::{Inner, Session};
use crate::backend::{BiStream, Connection};
use crate::id::{DeviceId, TransferId};
use crate::model::{
    Device, Direction, Event, IncomingRequest, ItemKind, Thumbnail, Transfer, TransferItem,
    TransferState, Trust, Visibility,
};
use crate::proto::{
    self, EntryKind, Frame, OfferItem, TransferAnswer, TransferEnd, TransferEntry, TransferOffer,
    TransferResult, close, kind,
};
use crate::sanitize::{self, MAX_DEPTH, PathMapper, Slot};
use crate::util::now_unix_ms;
use crate::{Error, Result};

/// Read/write unit for file content.
const CHUNK: usize = 1024 * 1024;
/// Most top-level items in one offer.
const MAX_ITEMS: usize = 10_000;
/// Largest text snippet.
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// Characters of a text snippet shown in the request.
const TEXT_PREVIEW_CHARS: usize = 280;
/// Largest accepted preview image.
const MAX_THUMBNAIL_BYTES: usize = 64 * 1024;
/// How long an incoming request waits for the user.
const DECISION_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Most requests from non-paired devices that may wait at the same time.
const MAX_PENDING_REQUESTS: usize = 8;

// ------------------------------------------------------------------ plan

enum Source {
    None,
    File(PathBuf),
    /// A file the caller opened itself (see [`SendFile`]); taken when sent.
    Opened(Mutex<Option<fs::File>>),
    Text(Arc<[u8]>),
}

/// A file to send that is identified by an open handle instead of a path.
///
/// This is how content that has no path travels, for example a document an
/// Android app was granted through a `content://` URI: the platform layer
/// opens it and passes the handle on. The content is streamed from the
/// handle exactly like a file opened by path.
#[derive(Debug)]
pub struct SendFile {
    /// Name the receiver sees (and stores the file under, after sanitising).
    pub name: String,
    /// A regular file opened for reading, positioned at the start.
    pub file: fs::File,
    /// Modification time, seconds since the Unix epoch.
    pub mtime: Option<i64>,
}

struct PlanEntry {
    header: TransferEntry,
    source: Source,
}

/// Everything a sender needs: the offer and the ordered list of entries.
pub(crate) struct SendPlan {
    items: Vec<OfferItem>,
    entries: Vec<PlanEntry>,
    total: u64,
    text_preview: Option<String>,
    thumbnail: Option<Thumbnail>,
}

fn file_name_of(path: &Path) -> Result<String> {
    // Resolve things like "." or "dir/.." to a real name.
    let resolved;
    let named = if path.file_name().is_some() {
        path
    } else {
        resolved = path.canonicalize()?;
        resolved.as_path()
    };
    named
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .ok_or_else(|| {
            Error::InvalidInput(format!("{} has no name to send it under", path.display()))
        })
}

fn mtime_of(meta: &fs::Metadata) -> Option<i64> {
    let modified = meta.modified().ok()?;
    let secs = modified.duration_since(UNIX_EPOCH).ok()?.as_secs();
    i64::try_from(secs).ok()
}

/// Inspect the paths and build the plan. Blocking (walks directories).
pub(crate) fn plan_files(paths: &[PathBuf]) -> Result<SendPlan> {
    if paths.len() > MAX_ITEMS {
        return Err(Error::InvalidInput(format!(
            "at most {MAX_ITEMS} items per transfer"
        )));
    }
    let mut plan = SendPlan {
        items: Vec::new(),
        entries: Vec::new(),
        total: 0,
        text_preview: None,
        thumbnail: None,
    };
    for path in paths {
        let meta = fs::metadata(path)
            .map_err(|e| Error::InvalidInput(format!("cannot read {}: {e}", path.display())))?;
        let index = plan.items.len() as u32;
        let name = file_name_of(path)?;
        if meta.is_dir() {
            let first = plan.entries.len();
            plan.entries.push(PlanEntry {
                header: TransferEntry {
                    item: index,
                    path: Vec::new(),
                    kind: EntryKind::Dir,
                    size: 0,
                    mtime: None,
                },
                source: Source::None,
            });
            walk_dir(path, index, &mut Vec::new(), &mut plan.entries)?;
            let (size, files) = plan.entries[first..]
                .iter()
                .filter(|entry| entry.header.kind == EntryKind::File)
                .fold((0u64, 0u64), |(size, files), entry| {
                    (size.saturating_add(entry.header.size), files + 1)
                });
            plan.items.push(OfferItem {
                name,
                kind: ItemKind::Folder,
                size,
                files,
            });
        } else if meta.is_file() {
            plan.entries.push(PlanEntry {
                header: TransferEntry {
                    item: index,
                    path: Vec::new(),
                    kind: EntryKind::File,
                    size: meta.len(),
                    mtime: mtime_of(&meta),
                },
                source: Source::File(path.clone()),
            });
            plan.items.push(OfferItem {
                name,
                kind: ItemKind::File,
                size: meta.len(),
                files: 1,
            });
        } else {
            return Err(Error::InvalidInput(format!(
                "{} is neither a file nor a folder",
                path.display()
            )));
        }
    }
    plan.total = plan
        .items
        .iter()
        .try_fold(0u64, |sum, item| sum.checked_add(item.size))
        .ok_or_else(|| Error::InvalidInput("transfer is too large".into()))?;
    if let [only] = paths
        && plan.items[0].kind == ItemKind::File
    {
        plan.thumbnail = make_thumbnail(only);
    }
    Ok(plan)
}

/// Build the plan for files given as open handles. Blocking (reads metadata).
pub(crate) fn plan_open_files(files: Vec<SendFile>) -> Result<SendPlan> {
    if files.len() > MAX_ITEMS {
        return Err(Error::InvalidInput(format!(
            "at most {MAX_ITEMS} items per transfer"
        )));
    }
    let mut plan = SendPlan {
        items: Vec::new(),
        entries: Vec::new(),
        total: 0,
        text_preview: None,
        thumbnail: None,
    };
    for (index, source) in files.into_iter().enumerate() {
        let meta = source
            .file
            .metadata()
            .map_err(|e| Error::InvalidInput(format!("cannot read {}: {e}", source.name)))?;
        if !meta.is_file() {
            // Pipes and sockets have no size to announce.
            return Err(Error::InvalidInput(format!(
                "{} is not a regular file",
                source.name
            )));
        }
        if source.name.is_empty() {
            return Err(Error::InvalidInput("a file has no name".into()));
        }
        plan.entries.push(PlanEntry {
            header: TransferEntry {
                item: index as u32,
                path: Vec::new(),
                kind: EntryKind::File,
                size: meta.len(),
                mtime: source.mtime.or_else(|| mtime_of(&meta)),
            },
            source: Source::Opened(Mutex::new(Some(source.file))),
        });
        plan.items.push(OfferItem {
            name: source.name,
            kind: ItemKind::File,
            size: meta.len(),
            files: 1,
        });
    }
    plan.total = plan
        .items
        .iter()
        .try_fold(0u64, |sum, item| sum.checked_add(item.size))
        .ok_or_else(|| Error::InvalidInput("transfer is too large".into()))?;
    Ok(plan)
}

/// Depth-first walk in name order. Symbolic links and special files are
/// skipped: following links could leak files outside the chosen folder.
fn walk_dir(
    dir: &Path,
    item: u32,
    prefix: &mut Vec<String>,
    out: &mut Vec<PlanEntry>,
) -> Result<()> {
    if prefix.len() >= MAX_DEPTH {
        return Err(Error::InvalidInput(format!(
            "{} is nested deeper than {MAX_DEPTH} levels",
            dir.display()
        )));
    }
    let mut children: Vec<fs::DirEntry> = fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
    children.sort_by_key(|child| child.file_name());
    for child in children {
        let meta = child.metadata()?; // does not follow links
        let name = child.file_name().to_string_lossy().into_owned();
        prefix.push(name);
        if meta.is_dir() {
            out.push(PlanEntry {
                header: TransferEntry {
                    item,
                    path: prefix.clone(),
                    kind: EntryKind::Dir,
                    size: 0,
                    mtime: None,
                },
                source: Source::None,
            });
            walk_dir(&child.path(), item, prefix, out)?;
        } else if meta.is_file() {
            out.push(PlanEntry {
                header: TransferEntry {
                    item,
                    path: prefix.clone(),
                    kind: EntryKind::File,
                    size: meta.len(),
                    mtime: mtime_of(&meta),
                },
                source: Source::File(child.path()),
            });
        } else {
            debug!("skipping {} (not a regular file)", child.path().display());
        }
        prefix.pop();
    }
    Ok(())
}

pub(crate) fn plan_text(text: String) -> Result<SendPlan> {
    if text.is_empty() {
        return Err(Error::InvalidInput("nothing to send".into()));
    }
    let size = text.len() as u64;
    if size > MAX_TEXT_BYTES {
        return Err(Error::InvalidInput(format!(
            "text is limited to {} MiB; send it as a file instead",
            MAX_TEXT_BYTES / (1024 * 1024)
        )));
    }
    let preview: String = text.chars().take(TEXT_PREVIEW_CHARS).collect();
    Ok(SendPlan {
        items: vec![OfferItem {
            name: "Text".into(),
            kind: ItemKind::Text,
            size,
            files: 1,
        }],
        entries: vec![PlanEntry {
            header: TransferEntry {
                item: 0,
                path: Vec::new(),
                kind: EntryKind::Text,
                size,
                mtime: None,
            },
            source: Source::Text(Arc::from(text.into_bytes())),
        }],
        total: size,
        text_preview: Some(preview),
        thumbnail: None,
    })
}

/// Small JPEG preview for a single image file.
#[cfg(feature = "thumbnails")]
fn make_thumbnail(path: &Path) -> Option<Thumbnail> {
    use image::codecs::jpeg::JpegEncoder;

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
        return None;
    }
    if fs::metadata(path).ok()?.len() > 48 * 1024 * 1024 {
        return None;
    }
    let mut reader = image::ImageReader::open(path)
        .ok()?
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let small = image.thumbnail(160, 160).to_rgb8();
    let mut data = Vec::new();
    JpegEncoder::new_with_quality(&mut data, 70)
        .encode_image(&small)
        .ok()?;
    (data.len() <= MAX_THUMBNAIL_BYTES).then(|| Thumbnail {
        mime: "image/jpeg".into(),
        data,
    })
}

#[cfg(not(feature = "thumbnails"))]
fn make_thumbnail(_path: &Path) -> Option<Thumbnail> {
    None
}

// --------------------------------------------------------------- shared

enum Outcome {
    Done {
        text: Option<String>,
        saved: Vec<PathBuf>,
    },
    Declined(Option<String>),
    Cancelled,
    Failed(String),
}

type ConnSlot = Arc<Mutex<Option<Arc<dyn Connection>>>>;

fn slot_conn(slot: &ConnSlot) -> Option<Arc<dyn Connection>> {
    slot.lock().unwrap_or_else(|p| p.into_inner()).clone()
}

/// An I/O failure caused by the peer cancelling is a cancellation.
fn classify(conn: Option<&Arc<dyn Connection>>, err: Error) -> Outcome {
    if matches!(err, Error::Cancelled)
        || conn.is_some_and(|conn| conn.peer_close_code() == Some(close::CANCELLED))
    {
        Outcome::Cancelled
    } else {
        Outcome::Failed(err.to_string())
    }
}

/// Batches progress updates so the hot loop rarely takes the state lock.
struct Progress<'a> {
    inner: &'a Inner,
    id: TransferId,
    pending: u64,
    last: Instant,
}

impl<'a> Progress<'a> {
    fn new(inner: &'a Inner, id: TransferId) -> Self {
        Progress {
            inner,
            id,
            pending: 0,
            last: Instant::now(),
        }
    }

    fn add(&mut self, bytes: usize) {
        self.pending += bytes as u64;
        if self.pending >= 4 * CHUNK as u64 || self.last.elapsed() >= Duration::from_millis(100) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending > 0 {
            self.inner.add_progress(&self.id, self.pending);
            self.pending = 0;
        }
        self.last = Instant::now();
    }
}

impl Inner {
    fn finish_transfer(&self, id: &TransferId, outcome: Outcome) {
        self.update_transfer(id, |transfer| match outcome {
            Outcome::Done { text, saved } => {
                transfer.state = TransferState::Done;
                transfer.bytes_done = transfer.bytes_total;
                transfer.text = text;
                transfer.saved_paths = saved;
            }
            Outcome::Declined(reason) => {
                transfer.state = TransferState::Declined;
                transfer.error = reason;
            }
            Outcome::Cancelled => transfer.state = TransferState::Cancelled,
            Outcome::Failed(reason) => {
                transfer.state = TransferState::Failed;
                transfer.error = Some(reason);
            }
        });
    }

    // ------------------------------------------------------------- send

    pub(crate) fn start_send(
        self: &Arc<Self>,
        device: DeviceId,
        plan: SendPlan,
    ) -> Result<TransferId> {
        if device == self.me {
            return Err(Error::InvalidInput(
                "cannot send to this device itself".into(),
            ));
        }
        let peer = {
            let st = self.lock();
            if self.routes_to(&st, &device).is_empty() {
                return Err(Error::Offline);
            }
            self.describe(&st, &device)
        };
        let id = TransferId::random();
        let transfer = Transfer {
            id,
            direction: Direction::Send,
            peer_id: device,
            peer_name: peer.name,
            items: plan
                .items
                .iter()
                .map(|item| TransferItem {
                    name: item.name.clone(),
                    size: item.size,
                    kind: item.kind,
                    file_count: item.files,
                })
                .collect(),
            state: TransferState::Waiting,
            bytes_done: 0,
            bytes_total: plan.total,
            error: None,
            text: None,
            saved_paths: Vec::new(),
            created_at: now_unix_ms(),
        };
        let cancel = CancellationToken::new();
        self.register_transfer(transfer, cancel.clone(), None);
        tokio::spawn(run_send(self.clone(), id, device, plan, cancel));
        Ok(id)
    }
}

async fn run_send(
    inner: Arc<Inner>,
    id: TransferId,
    device: DeviceId,
    plan: SendPlan,
    cancel: CancellationToken,
) {
    let slot: ConnSlot = Arc::default();
    let outcome = tokio::select! {
        result = send_work(&inner, id, device, plan, &slot) => match result {
            Ok(outcome) => outcome,
            Err(err) => classify(slot_conn(&slot).as_ref(), err),
        },
        _ = cancel.cancelled() => Outcome::Cancelled,
        _ = inner.shutdown.cancelled() => Outcome::Cancelled,
    };
    if let Some(conn) = slot_conn(&slot) {
        match outcome {
            Outcome::Cancelled => conn.close(close::CANCELLED, "cancelled"),
            _ => conn.close(close::DONE, ""),
        }
    }
    if let Outcome::Failed(reason) = &outcome {
        debug!("sending {} failed: {reason}", id.short());
    }
    inner.finish_transfer(&id, outcome);
}

async fn send_work(
    inner: &Arc<Inner>,
    id: TransferId,
    device: DeviceId,
    plan: SendPlan,
    slot: &ConnSlot,
) -> Result<Outcome> {
    let session = inner.connect_device(&device).await?;
    *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(session.conn.clone());
    let peer_name = session.display_name();
    inner.update_transfer(&id, |transfer| transfer.peer_name = peer_name.clone());

    let mut stream = session.conn.open_stream().await?;
    let offer = TransferOffer {
        id: *id.as_bytes(),
        items: plan.items.clone(),
        total_size: plan.total,
        text_preview: plan.text_preview.clone(),
        thumbnail: plan.thumbnail.clone(),
    };
    proto::send(&mut stream.send, &offer).await?;
    let answer: TransferAnswer = proto::recv(&mut stream.recv).await?;
    if !answer.accept {
        return Ok(Outcome::Declined(answer.reason));
    }
    inner.update_transfer(&id, |transfer| transfer.state = TransferState::Transferring);

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut bytes = 0u64;
    let mut progress = Progress::new(inner, id);
    for entry in &plan.entries {
        let wire = Frame::encode(&entry.header)?.to_wire();
        hasher.update(&wire);
        stream.send.write_all(&wire).await?;
        match &entry.source {
            Source::None => {}
            Source::Text(data) => {
                hasher.update(data);
                stream.send.write_all(data).await?;
                bytes += data.len() as u64;
                progress.add(data.len());
            }
            Source::File(_) | Source::Opened(_) => {
                let (mut file, label) = match &entry.source {
                    Source::File(path) => (
                        tokio::fs::File::open(path).await?,
                        path.display().to_string(),
                    ),
                    Source::Opened(slot) => {
                        let file = slot
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .take()
                            .ok_or_else(|| {
                                Error::InvalidState("a file handle was already used".into())
                            })?;
                        let name = plan.items[entry.header.item as usize].name.clone();
                        (tokio::fs::File::from_std(file), name)
                    }
                    _ => unreachable!(),
                };
                let mut remaining = entry.header.size;
                if file.metadata().await?.len() != remaining {
                    return Err(Error::InvalidState(format!(
                        "{label} changed while it was being sent"
                    )));
                }
                while remaining > 0 {
                    let want = remaining.min(CHUNK as u64) as usize;
                    let n = file.read(&mut buf[..want]).await?;
                    if n == 0 {
                        return Err(Error::InvalidState(format!(
                            "{label} shrank while it was being sent"
                        )));
                    }
                    hasher.update(&buf[..n]);
                    stream.send.write_all(&buf[..n]).await?;
                    remaining -= n as u64;
                    bytes += n as u64;
                    progress.add(n);
                }
            }
        }
    }
    progress.flush();
    proto::send(
        &mut stream.send,
        &TransferEnd {
            hash: *hasher.finalize().as_bytes(),
            entries: plan.entries.len() as u64,
            bytes,
        },
    )
    .await?;
    stream.send.shutdown().await?;

    let result: TransferResult = proto::recv(&mut stream.recv).await?;
    if !result.ok {
        return Ok(Outcome::Failed(result.error.unwrap_or_else(|| {
            "the receiver could not store the data".into()
        })));
    }
    inner.remember_known(&device, &peer_name, session.hello.kind);
    Ok(Outcome::Done {
        text: None,
        saved: Vec::new(),
    })
}

// -------------------------------------------------------------- receive

/// Offer checks that do not depend on local state.
fn validate_offer(offer: &TransferOffer) -> Result<Vec<TransferItem>> {
    if offer.items.is_empty() || offer.items.len() > MAX_ITEMS {
        return Err(Error::protocol("offer has an invalid number of items"));
    }
    let mut total = 0u64;
    let mut items = Vec::with_capacity(offer.items.len());
    for item in &offer.items {
        total = total
            .checked_add(item.size)
            .ok_or_else(|| Error::protocol("offer size overflows"))?;
        if item.kind == ItemKind::Text && item.size > MAX_TEXT_BYTES {
            return Err(Error::protocol("text item is too large"));
        }
        items.push(TransferItem {
            name: sanitize::sanitize_component(&item.name)?,
            size: item.size,
            kind: item.kind,
            file_count: item.files,
        });
    }
    if total != offer.total_size {
        return Err(Error::protocol("offer total does not match its items"));
    }
    Ok(items)
}

async fn refuse(stream: &mut BiStream, conn: &dyn Connection, reason: &str) {
    let _ = proto::send(
        &mut stream.send,
        &TransferAnswer {
            accept: false,
            reason: Some(reason.to_string()),
        },
    )
    .await;
    let _ = stream.send.shutdown().await;
    linger(conn).await;
}

/// Handle a `TransferOffer` from a peer.
pub(crate) async fn receive(
    inner: Arc<Inner>,
    session: Arc<Session>,
    mut stream: BiStream,
    offer: TransferOffer,
) {
    let conn = session.conn.clone();
    let items = match validate_offer(&offer) {
        Ok(items) => items,
        Err(err) => {
            debug!("invalid offer from {}: {err}", session.peer_id.short());
            refuse(&mut stream, conn.as_ref(), "invalid offer").await;
            return;
        }
    };

    // Policy: who may send to us right now?
    let id = TransferId::from_bytes(offer.id);
    let (peer, allowed, pending, duplicate) = {
        let st = inner.lock();
        let peer = inner.describe(&st, &session.peer_id);
        let allowed = match st.visibility.current(now_unix_ms()).mode {
            Visibility::Off => false,
            Visibility::Mine => peer.trust == Trust::Mine,
            Visibility::Everyone => true,
        };
        let pending = st
            .transfers
            .values()
            .filter(|slot| slot.decision.is_some())
            .count();
        (peer, allowed, pending, st.transfers.contains_key(&id))
    };
    let auto_accept = peer.trust == Trust::Mine;
    if !allowed || duplicate || (!auto_accept && pending >= MAX_PENDING_REQUESTS) {
        refuse(&mut stream, conn.as_ref(), "not accepting transfers").await;
        return;
    }

    let peer_name = session.display_name();
    let transfer = Transfer {
        id,
        direction: Direction::Receive,
        peer_id: session.peer_id,
        peer_name: peer_name.clone(),
        items,
        state: TransferState::Waiting,
        bytes_done: 0,
        bytes_total: offer.total_size,
        error: None,
        text: None,
        saved_paths: Vec::new(),
        created_at: now_unix_ms(),
    };
    let cancel = CancellationToken::new();
    let (decision_tx, decision_rx) = oneshot::channel();
    inner.register_transfer(
        transfer.clone(),
        cancel.clone(),
        (!auto_accept).then_some(decision_tx),
    );

    // Decision.
    let accepted = if auto_accept {
        true
    } else {
        let thumbnail = offer.thumbnail.clone().filter(|thumbnail| {
            thumbnail.data.len() <= MAX_THUMBNAIL_BYTES
                && matches!(thumbnail.mime.as_str(), "image/jpeg" | "image/png")
        });
        inner.emit(Event::IncomingRequest(IncomingRequest {
            transfer,
            peer: Device {
                name: peer_name.clone(),
                ..peer
            },
            text_preview: offer
                .text_preview
                .as_ref()
                .map(|text| text.chars().take(TEXT_PREVIEW_CHARS).collect()),
            thumbnail,
        }));
        tokio::select! {
            decision = decision_rx => decision.unwrap_or(false),
            _ = tokio::time::sleep(DECISION_TIMEOUT) => false,
            _ = cancel.cancelled() => false,
            _ = inner.shutdown.cancelled() => false,
            _ = conn.closed() => {
                // The sender gave up while we were still asking.
                inner.finish_transfer(&id, Outcome::Cancelled);
                return;
            }
        }
    };
    if !accepted {
        inner.finish_transfer(&id, Outcome::Declined(None));
        refuse(&mut stream, conn.as_ref(), "declined").await;
        return;
    }
    if proto::send(
        &mut stream.send,
        &TransferAnswer {
            accept: true,
            reason: None,
        },
    )
    .await
    .is_err()
    {
        inner.finish_transfer(&id, Outcome::Cancelled);
        return;
    }
    inner.update_transfer(&id, |transfer| transfer.state = TransferState::Transferring);

    // Data phase.
    let download_dir = inner.download_dir();
    let staging = download_dir.join(format!(".freedrop-{}.partial", id.short()));
    let work = receive_work(
        &inner,
        id,
        &offer,
        &mut stream.recv,
        &download_dir,
        &staging,
    );
    let result = tokio::select! {
        result = work => result,
        _ = cancel.cancelled() => Err(Error::Cancelled),
        _ = inner.shutdown.cancelled() => Err(Error::Cancelled),
    };
    match result {
        Ok((text, saved)) => {
            let _ = proto::send(
                &mut stream.send,
                &TransferResult {
                    ok: true,
                    error: None,
                },
            )
            .await;
            let _ = stream.send.shutdown().await;
            if !auto_accept {
                inner.remember_known(&session.peer_id, &peer_name, session.hello.kind);
            }
            inner.finish_transfer(&id, Outcome::Done { text, saved });
            linger(conn.as_ref()).await;
        }
        Err(err) => {
            let outcome = classify(Some(&conn), err);
            match &outcome {
                Outcome::Cancelled => conn.close(close::CANCELLED, "cancelled"),
                Outcome::Failed(reason) => {
                    warn!("receiving {} failed: {reason}", id.short());
                    let _ = proto::send(
                        &mut stream.send,
                        &TransferResult {
                            ok: false,
                            error: Some(reason.clone()),
                        },
                    )
                    .await;
                    let _ = stream.send.shutdown().await;
                }
                _ => {}
            }
            let cleanup = staging.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(cleanup)).await;
            let failed = matches!(outcome, Outcome::Failed(_));
            inner.finish_transfer(&id, outcome);
            if failed {
                linger(conn.as_ref()).await;
            }
        }
    }
}

/// Per-item bookkeeping while receiving.
struct ItemState {
    kind: ItemKind,
    /// Cleaned top-level name.
    name: String,
    /// Staging directory of this item.
    root: PathBuf,
    mapper: PathMapper,
    received: bool,
}

async fn receive_work(
    inner: &Arc<Inner>,
    id: TransferId,
    offer: &TransferOffer,
    recv: &mut (dyn tokio::io::AsyncRead + Send + Unpin),
    download_dir: &Path,
    staging: &Path,
) -> Result<(Option<String>, Vec<PathBuf>)> {
    let needs_disk = offer.items.iter().any(|item| item.kind != ItemKind::Text);
    if needs_disk {
        tokio::fs::create_dir_all(download_dir).await?;
        tokio::fs::create_dir(staging).await?;
    }
    let mut items = Vec::with_capacity(offer.items.len());
    for (index, item) in offer.items.iter().enumerate() {
        let root = staging.join(index.to_string());
        if item.kind != ItemKind::Text {
            tokio::fs::create_dir(&root).await?;
        }
        items.push(ItemState {
            kind: item.kind,
            name: sanitize::sanitize_component(&item.name)?,
            root,
            mapper: PathMapper::new(),
            received: false,
        });
    }

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut bytes = 0u64;
    let mut entries = 0u64;
    let mut texts: Vec<String> = Vec::new();
    let mut progress = Progress::new(inner, id);

    loop {
        let frame = proto::read_frame(recv).await?;
        match frame.kind {
            kind::TRANSFER_ENTRY => {
                hasher.update(&frame.to_wire());
                let entry: TransferEntry = frame.decode()?;
                entries += 1;
                let item = items
                    .get_mut(entry.item as usize)
                    .ok_or_else(|| Error::protocol("entry refers to an unknown item"))?;
                let is_data = entry.kind != EntryKind::Dir;
                let size = if is_data { entry.size } else { 0 };
                if bytes
                    .checked_add(size)
                    .is_none_or(|sum| sum > offer.total_size)
                {
                    return Err(Error::protocol(
                        "the sender delivers more data than it offered",
                    ));
                }
                match (item.kind, entry.kind) {
                    (ItemKind::Text, EntryKind::Text) => {
                        if item.received || !entry.path.is_empty() || size > MAX_TEXT_BYTES {
                            return Err(Error::protocol("invalid text entry"));
                        }
                        let mut data = vec![0u8; size as usize];
                        recv.read_exact(&mut data).await?;
                        hasher.update(&data);
                        progress.add(data.len());
                        texts.push(
                            String::from_utf8(data)
                                .map_err(|_| Error::protocol("text is not valid UTF-8"))?,
                        );
                        item.received = true;
                    }
                    (ItemKind::File, EntryKind::File) => {
                        if item.received || !entry.path.is_empty() {
                            return Err(Error::protocol("invalid file entry"));
                        }
                        let target = sanitize::safe_join(&item.root, Path::new(&item.name))?;
                        receive_file(
                            recv,
                            &target,
                            size,
                            entry.mtime,
                            &mut hasher,
                            &mut buf,
                            &mut progress,
                        )
                        .await?;
                        item.received = true;
                    }
                    (ItemKind::Folder, EntryKind::Dir) => {
                        let relative = item.mapper.map_dir(&entry.path)?;
                        let target = sanitize::safe_join(&item.root, &relative)?;
                        tokio::fs::create_dir_all(&target).await?;
                    }
                    (ItemKind::Folder, EntryKind::File) => {
                        let relative = item.mapper.map_file(&entry.path)?;
                        let target = sanitize::safe_join(&item.root, &relative)?;
                        if let Some(parent) = target.parent() {
                            tokio::fs::create_dir_all(parent).await?;
                        }
                        receive_file(
                            recv,
                            &target,
                            size,
                            entry.mtime,
                            &mut hasher,
                            &mut buf,
                            &mut progress,
                        )
                        .await?;
                    }
                    _ => return Err(Error::protocol("entry does not fit its item")),
                }
                bytes += size;
            }
            kind::TRANSFER_END => {
                let end: TransferEnd = frame.decode()?;
                progress.flush();
                if end.entries != entries
                    || end.bytes != bytes
                    || end.hash != *hasher.finalize().as_bytes()
                {
                    return Err(Error::Crypto("integrity check failed".into()));
                }
                break;
            }
            other => {
                return Err(Error::protocol(format!(
                    "unexpected message 0x{other:04x} in transfer"
                )));
            }
        }
    }

    if items
        .iter()
        .any(|item| item.kind != ItemKind::Folder && !item.received)
    {
        return Err(Error::protocol("the sender left out an offered item"));
    }

    let saved = if needs_disk {
        let download_dir = download_dir.to_path_buf();
        let staging = staging.to_path_buf();
        let moves: Vec<(ItemKind, String, PathBuf)> = items
            .into_iter()
            .map(|item| (item.kind, item.name, item.root))
            .collect();
        tokio::task::spawn_blocking(move || finalize(&download_dir, &staging, moves))
            .await
            .map_err(|e| Error::Storage(format!("finalising failed: {e}")))??
    } else {
        Vec::new()
    };
    let text = (!texts.is_empty()).then(|| texts.join("\n"));
    Ok((text, saved))
}

/// Stream exactly `size` bytes into a new file at `target`.
async fn receive_file(
    recv: &mut (dyn tokio::io::AsyncRead + Send + Unpin),
    target: &Path,
    size: u64,
    mtime: Option<i64>,
    hasher: &mut blake3::Hasher,
    buf: &mut [u8],
    progress: &mut Progress<'_>,
) -> Result<()> {
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)
        .await?;
    let mut writer = BufWriter::with_capacity(CHUNK, file);
    let mut remaining = size;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = recv.read(&mut buf[..want]).await?;
        if n == 0 {
            return Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n]).await?;
        remaining -= n as u64;
        progress.add(n);
    }
    writer.flush().await?;
    let file = writer.into_inner().into_std().await;
    if let Some(secs) = mtime.and_then(|secs| u64::try_from(secs).ok()) {
        let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(secs));
    }
    Ok(())
}

/// Move verified items from the staging area into the download directory
/// under names that do not clash with anything already there.
fn finalize(
    download_dir: &Path,
    staging: &Path,
    items: Vec<(ItemKind, String, PathBuf)>,
) -> Result<Vec<PathBuf>> {
    let mut saved = Vec::new();
    for (kind, name, root) in items {
        match kind {
            ItemKind::Text => {}
            ItemKind::File => {
                let target = sanitize::reserve_unique(download_dir, &name, Slot::File)?;
                fs::rename(root.join(&name), &target)?;
                saved.push(target);
            }
            ItemKind::Folder => {
                let target = sanitize::reserve_unique(download_dir, &name, Slot::Dir)?;
                for child in fs::read_dir(&root)? {
                    let child = child?;
                    fs::rename(child.path(), target.join(child.file_name()))?;
                }
                saved.push(target);
            }
        }
    }
    let _ = fs::remove_dir_all(staging);
    Ok(saved)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn offer(items: Vec<OfferItem>, total_size: u64) -> TransferOffer {
        TransferOffer {
            id: [1; 16],
            items,
            total_size,
            text_preview: None,
            thumbnail: None,
        }
    }

    fn item(name: &str, kind: ItemKind, size: u64) -> OfferItem {
        OfferItem {
            name: name.into(),
            kind,
            size,
            files: 1,
        }
    }

    #[test]
    fn folders_are_walked_in_name_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Album");
        fs::create_dir_all(root.join("b/deep")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("z.txt"), b"zz").unwrap();
        fs::write(root.join("a.txt"), b"a").unwrap();
        fs::write(root.join("b/deep/c.bin"), [0u8; 10]).unwrap();
        let single = dir.path().join("single.bin");
        fs::write(&single, [0u8; 5]).unwrap();

        let plan = plan_files(&[root, single]).unwrap();
        assert_eq!(plan.total, 18);
        assert_eq!(plan.items.len(), 2);
        assert_eq!(plan.items[0].name, "Album");
        assert_eq!(plan.items[0].kind, ItemKind::Folder);
        assert_eq!((plan.items[0].size, plan.items[0].files), (13, 3));
        assert_eq!(plan.items[1].kind, ItemKind::File);

        let listing: Vec<(u32, String, EntryKind, u64)> = plan
            .entries
            .iter()
            .map(|entry| {
                (
                    entry.header.item,
                    entry.header.path.join("/"),
                    entry.header.kind,
                    entry.header.size,
                )
            })
            .collect();
        assert_eq!(
            listing,
            vec![
                (0, "".to_string(), EntryKind::Dir, 0),
                (0, "a.txt".to_string(), EntryKind::File, 1),
                (0, "b".to_string(), EntryKind::Dir, 0),
                (0, "b/deep".to_string(), EntryKind::Dir, 0),
                (0, "b/deep/c.bin".to_string(), EntryKind::File, 10),
                (0, "empty".to_string(), EntryKind::Dir, 0),
                (0, "z.txt".to_string(), EntryKind::File, 2),
                (1, "".to_string(), EntryKind::File, 5),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_inside_folders_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let secret = dir.path().join("secret.txt");
        fs::write(&secret, b"do not leak").unwrap();
        let root = dir.path().join("share");
        fs::create_dir(&root).unwrap();
        fs::write(root.join("ok.txt"), b"ok").unwrap();
        std::os::unix::fs::symlink(&secret, root.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("loop")).unwrap();

        let plan = plan_files(&[root]).unwrap();
        let paths: Vec<String> = plan
            .entries
            .iter()
            .map(|e| e.header.path.join("/"))
            .collect();
        assert_eq!(paths, ["", "ok.txt"]);
        assert_eq!(plan.total, 2);
    }

    #[test]
    fn missing_paths_and_empty_text_are_rejected() {
        assert!(plan_files(&[PathBuf::from("/definitely/not/here.bin")]).is_err());
        assert!(plan_text(String::new()).is_err());
        assert!(plan_text("x".repeat(MAX_TEXT_BYTES as usize + 1)).is_err());
    }

    #[test]
    fn text_plan_carries_a_preview() {
        let text = "é".repeat(1000);
        let plan = plan_text(text.clone()).unwrap();
        assert_eq!(plan.total, 2000);
        assert_eq!(plan.items[0].kind, ItemKind::Text);
        assert_eq!(
            plan.text_preview.as_ref().unwrap().chars().count(),
            TEXT_PREVIEW_CHARS
        );
        assert!(text.starts_with(plan.text_preview.as_deref().unwrap()));
    }

    #[cfg(feature = "thumbnails")]
    #[test]
    fn a_single_image_gets_a_small_jpeg_thumbnail() {
        let dir = tempfile::tempdir().unwrap();
        let picture = dir.path().join("photo.png");
        let image = image::RgbImage::from_fn(800, 600, |x, y| {
            image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
        });
        image.save(&picture).unwrap();
        let note = dir.path().join("note.txt");
        fs::write(&note, b"not an image").unwrap();

        let plan = plan_files(std::slice::from_ref(&picture)).unwrap();
        let thumbnail = plan.thumbnail.expect("thumbnail");
        assert_eq!(thumbnail.mime, "image/jpeg");
        assert_eq!(&thumbnail.data[..2], &[0xFF, 0xD8]);
        assert!(thumbnail.data.len() <= MAX_THUMBNAIL_BYTES);
        let decoded = image::load_from_memory(&thumbnail.data).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (160, 120));

        assert!(
            plan_files(std::slice::from_ref(&note))
                .unwrap()
                .thumbnail
                .is_none()
        );
        // Only single-file offers carry one.
        assert!(plan_files(&[picture, note]).unwrap().thumbnail.is_none());
    }

    #[test]
    fn offers_are_validated() {
        let good = offer(
            vec![
                item("a.txt", ItemKind::File, 3),
                item("d", ItemKind::Folder, 4),
            ],
            7,
        );
        assert_eq!(validate_offer(&good).unwrap().len(), 2);

        assert!(validate_offer(&offer(vec![], 0)).is_err());
        assert!(validate_offer(&offer(vec![item("a", ItemKind::File, 3)], 4)).is_err());
        assert!(validate_offer(&offer(vec![item("..", ItemKind::Folder, 0)], 0)).is_err());
        assert!(
            validate_offer(&offer(
                vec![
                    item("a", ItemKind::File, u64::MAX),
                    item("b", ItemKind::File, 1)
                ],
                0
            ))
            .is_err()
        );
        assert!(
            validate_offer(&offer(
                vec![item("t", ItemKind::Text, MAX_TEXT_BYTES + 1)],
                MAX_TEXT_BYTES + 1
            ))
            .is_err()
        );

        // Names are cleaned for display and storage.
        let odd = offer(vec![item("../../etc/passwd", ItemKind::File, 0)], 0);
        assert_eq!(validate_offer(&odd).unwrap()[0].name, ".._.._etc_passwd");
    }
}
