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
//!
//! An interrupted transfer can be resumed: the receiver keeps what arrived
//! (outside the download folder's visible names) and, when the same batch is
//! offered again, tells the sender which prefixes it holds. The sender
//! checks them against its files and only sends the rest.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data_encoding::HEXLOWER;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite, AsyncWriteExt, BufWriter};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::session::linger;
use super::{Inner, Session};
use crate::backend::{BiStream, Connection};
use crate::external::ProtocolId;
use crate::id::{DeviceId, TransferId};
use crate::model::{
    Device, Direction, Event, IncomingRequest, ItemKind, Thumbnail, Transfer, TransferItem,
    TransferState, Trust, Visibility,
};
use crate::proto::{
    self, EntryKind, Frame, OfferItem, ResumePoint, TransferAnswer, TransferEnd, TransferEntry,
    TransferOffer, TransferResult, close, kind,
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
    /// The paths the plan was made from, kept so that a failed transfer can
    /// be offered again. `None` for open handles and text.
    paths: Option<Vec<PathBuf>>,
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
        paths: Some(paths.to_vec()),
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
                    offset: None,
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
                    offset: None,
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
        paths: None,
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
                offset: None,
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
                    offset: None,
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
                    offset: None,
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
                offset: None,
            },
            source: Source::Text(Arc::from(text.into_bytes())),
        }],
        total: size,
        text_preview: Some(preview),
        thumbnail: None,
        paths: None,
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

// --------------------------------------------------------------- resume
//
// A receiver keeps the content of an interrupted transfer in a staging
// directory named after the sender and the batch. When the same batch is
// offered again it reports what it holds (`ResumePoint`s in the answer); the
// sender checks each reported prefix against its own file and continues
// after it only if they match. See PROTOCOL.md 7.6.

/// How long the part of an interrupted transfer is kept.
const PARTIAL_MAX_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Most interrupted transfers kept at the same time; the oldest go first.
const MAX_PARTIALS: usize = 16;
/// Most resume points in one answer; keeps the answer far below the frame
/// limit. Entries beyond it are simply sent again.
const MAX_RESUME_POINTS: usize = 8192;
/// Staging subdirectory with the file content, one file per entry key.
const FILES_DIR: &str = "files";
/// Marker in a resumable staging directory, rewritten on every attempt; its
/// age is the age of the leftovers.
const RESUME_MARKER: &str = "resume";
const STAGING_PREFIX: &str = ".freedrop-";
const STAGING_SUFFIX: &str = ".partial";

/// What the receiver holds, by entry key: length and BLAKE3 of that prefix.
type ResumeMap = HashMap<[u8; 16], (u64, [u8; 32])>;

fn hash_field(hasher: &mut blake3::Hasher, bytes: &[u8]) {
    hasher.update(&(bytes.len() as u32).to_be_bytes());
    hasher.update(bytes);
}

/// Resume key of an offer: names the batch by its top-level items.
fn resume_key(items: &[OfferItem]) -> [u8; 32] {
    let mut hasher = blake3::Hasher::new_derive_key("freedrop/resume/v1");
    hasher.update(&(items.len() as u32).to_be_bytes());
    for item in items {
        let kind = match item.kind {
            ItemKind::File => "file",
            ItemKind::Folder => "folder",
            ItemKind::Text => "text",
        };
        hash_field(&mut hasher, kind.as_bytes());
        hash_field(&mut hasher, item.name.as_bytes());
    }
    *hasher.finalize().as_bytes()
}

/// Entry key: names one file entry of a batch by item index and path.
fn entry_key(item: u32, path: &[String]) -> [u8; 16] {
    let mut hasher = blake3::Hasher::new_derive_key("freedrop/resume-entry/v1");
    hasher.update(&item.to_be_bytes());
    hasher.update(&(path.len() as u32).to_be_bytes());
    for component in path {
        hash_field(&mut hasher, component.as_bytes());
    }
    let mut key = [0u8; 16];
    key.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    key
}

/// Name of the resumable staging directory for a batch from `peer`. It is
/// bound to the authenticated device, so no other device can continue it.
fn resume_staging_name(peer: &DeviceId, key: &[u8; 32]) -> String {
    let mut hasher = blake3::Hasher::new_derive_key("freedrop/resume-staging/v1");
    hasher.update(peer.as_bytes());
    hasher.update(key);
    let digest = HEXLOWER.encode(&hasher.finalize().as_bytes()[..16]);
    format!("{STAGING_PREFIX}r{digest}{STAGING_SUFFIX}")
}

fn plain_staging_name(id: &TransferId) -> String {
    format!("{STAGING_PREFIX}{}{STAGING_SUFFIX}", id.short())
}

fn is_resumable_staging(name: &str) -> bool {
    name.len() == STAGING_PREFIX.len() + 33 + STAGING_SUFFIX.len()
        && name[STAGING_PREFIX.len()..].starts_with('r')
}

fn parse_key(name: &str) -> Option<[u8; 16]> {
    if name.len() != 32 {
        return None;
    }
    HEXLOWER.decode(name.as_bytes()).ok()?.try_into().ok()
}

/// BLAKE3 of the first `len` bytes of a file, or `None` if it is shorter.
fn hash_file_prefix(path: &Path, len: u64) -> std::io::Result<Option<[u8; 32]>> {
    use std::io::Read;
    let mut file = fs::File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(CHUNK as u64) as usize;
        let n = file.read(&mut buf[..want])?;
        if n == 0 {
            return Ok(None);
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(Some(*hasher.finalize().as_bytes()))
}

/// Like [`hash_file_prefix`] for an open file at its current position.
async fn hash_prefix(
    file: &mut tokio::fs::File,
    len: u64,
    buf: &mut [u8],
) -> Result<Option<[u8; 32]>> {
    let mut hasher = blake3::Hasher::new();
    let mut remaining = len;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = file.read(&mut buf[..want]).await?;
        if n == 0 {
            return Ok(None);
        }
        hasher.update(&buf[..n]);
        remaining -= n as u64;
    }
    Ok(Some(*hasher.finalize().as_bytes()))
}

/// Describe what an earlier attempt left in `staging`. Blocking: reads
/// everything that is there. Largest first, so the cap drops small files.
fn scan_partial(staging: &Path) -> Vec<ResumePoint> {
    let Ok(read) = fs::read_dir(staging.join(FILES_DIR)) else {
        return Vec::new();
    };
    let mut found: Vec<([u8; 16], PathBuf, u64)> = read
        .flatten()
        .filter_map(|entry| {
            let key = parse_key(entry.file_name().to_str()?)?;
            let meta = entry.metadata().ok()?; // does not follow links
            (meta.is_file() && meta.len() > 0).then(|| (key, entry.path(), meta.len()))
        })
        .collect();
    found.sort_by_key(|entry| std::cmp::Reverse(entry.2));
    found.truncate(MAX_RESUME_POINTS);
    found
        .into_iter()
        .filter_map(|(key, path, len)| {
            let hash = hash_file_prefix(&path, len).ok()??;
            Some(ResumePoint { key, len, hash })
        })
        .collect()
}

/// Set up the staging directory below an existing download directory. A
/// resumable one may hold content from an earlier attempt, which is
/// described for the answer; an ordinary one must not exist yet.
fn prepare_staging(staging: &Path, resumable: bool, peer: &DeviceId) -> Result<Vec<ResumePoint>> {
    if !resumable {
        fs::create_dir(staging)?;
        fs::create_dir(staging.join(FILES_DIR))?;
        return Ok(Vec::new());
    }
    fs::create_dir_all(staging.join(FILES_DIR))?;
    fs::write(staging.join(RESUME_MARKER), peer.to_string())?;
    Ok(scan_partial(staging))
}

/// Delete staging directories nobody is going to continue: anything older
/// than [`PARTIAL_MAX_AGE`] and the oldest resumable ones beyond
/// [`MAX_PARTIALS`]. `busy` names directories in use by running transfers.
pub(crate) fn prune_partials(download_dir: &Path, busy: &HashSet<String>) {
    let Ok(read) = fs::read_dir(download_dir) else {
        return;
    };
    let now = SystemTime::now();
    let mut kept = Vec::new();
    for entry in read.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if !name.starts_with(STAGING_PREFIX)
            || !name.ends_with(STAGING_SUFFIX)
            || busy.contains(&name)
        {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let path = entry.path();
        let resumable = is_resumable_staging(&name);
        let marker = resumable
            .then(|| fs::metadata(path.join(RESUME_MARKER)).and_then(|m| m.modified()))
            .and_then(|stamp| stamp.ok());
        let stamp = marker.or_else(|| meta.modified().ok()).unwrap_or(now);
        if now.duration_since(stamp).unwrap_or_default() > PARTIAL_MAX_AGE {
            debug!("removing abandoned {name}");
            let _ = fs::remove_dir_all(&path);
        } else if resumable {
            kept.push((stamp, path));
        }
    }
    if kept.len() > MAX_PARTIALS {
        kept.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        for (_, path) in &kept[MAX_PARTIALS..] {
            let _ = fs::remove_dir_all(path);
        }
    }
}

/// A staging directory name in use by a running transfer.
struct StagingClaim {
    inner: Arc<Inner>,
    name: String,
}

impl Drop for StagingClaim {
    fn drop(&mut self) {
        self.inner.lock().staging.remove(&self.name);
    }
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
    sink: &'a (dyn Fn(u64) + Sync),
    pending: u64,
    last: Instant,
}

impl<'a> Progress<'a> {
    fn new(sink: &'a (dyn Fn(u64) + Sync)) -> Self {
        Progress {
            sink,
            pending: 0,
            last: Instant::now(),
        }
    }

    fn add(&mut self, bytes: u64) {
        self.pending += bytes;
        if self.pending >= 4 * CHUNK as u64 || self.last.elapsed() >= Duration::from_millis(100) {
            self.flush();
        }
    }

    fn flush(&mut self) {
        if self.pending > 0 {
            (self.sink)(self.pending);
            self.pending = 0;
        }
        self.last = Instant::now();
    }
}

impl Inner {
    fn finish_transfer(&self, id: &TransferId, outcome: Outcome, resumable: bool) {
        self.update_transfer(id, |transfer| {
            transfer.resumable = resumable;
            match outcome {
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
            }
        });
    }

    /// Reserve a staging directory name; `None` if a running transfer uses it.
    fn claim_staging(self: &Arc<Self>, name: String) -> Option<StagingClaim> {
        self.lock()
            .staging
            .insert(name.clone())
            .then(|| StagingClaim {
                inner: self.clone(),
                name,
            })
    }

    /// Device and paths of a sent transfer that did not finish, to offer
    /// the same files again.
    pub(crate) fn resend_paths(&self, id: &TransferId) -> Result<(DeviceId, Vec<PathBuf>)> {
        let st = self.lock();
        let slot = st.transfers.get(id).ok_or(Error::TransferNotFound)?;
        let transfer = &slot.transfer;
        if transfer.direction != Direction::Send
            || !matches!(
                transfer.state,
                TransferState::Failed | TransferState::Cancelled
            )
        {
            return Err(Error::InvalidState(
                "only sent transfers that did not finish can be sent again".into(),
            ));
        }
        let paths = slot.resend.clone().ok_or_else(|| {
            Error::InvalidState("this transfer cannot be sent again; pick the files anew".into())
        })?;
        Ok((transfer.peer_id, paths))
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
            resumed_bytes: 0,
            resumable: false,
            protocol: ProtocolId::FreeDrop,
            verification_code: None,
            direct: false,
        };
        let cancel = CancellationToken::new();
        self.register_transfer(transfer, cancel.clone(), None, plan.paths.clone());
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
    let can_resend = plan.paths.is_some();
    let slot: ConnSlot = Arc::default();
    let outcome = tokio::select! {
        result = send_work(&inner, id, device, plan, &slot) => match result {
            Ok(outcome) => outcome,
            Err(err) => classify(slot_conn(&slot).as_ref(), err),
        },
        _ = cancel.cancelled() => Outcome::Cancelled,
        _ = inner.shutdown.cancelled() => Outcome::Cancelled,
    };
    // Quitting the app is an interruption, not a cancellation: the receiver
    // keeps what it has so that sending again later can continue.
    let stopping = inner.shutdown.is_cancelled();
    if let Some(conn) = slot_conn(&slot) {
        match outcome {
            Outcome::Cancelled if !stopping => conn.close(close::CANCELLED, "cancelled"),
            _ => conn.close(close::DONE, ""),
        }
    }
    if let Outcome::Failed(reason) = &outcome {
        debug!("sending {} failed: {reason}", id.short());
    }
    let resumable = can_resend && matches!(outcome, Outcome::Failed(_));
    inner.finish_transfer(&id, outcome, resumable);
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
    let direct = inner.over_link(&session.conn);
    inner.update_transfer(&id, |transfer| {
        transfer.peer_name = peer_name.clone();
        transfer.direct = direct;
    });

    let mut stream = session.conn.open_stream().await?;
    let has_files = plan
        .entries
        .iter()
        .any(|entry| entry.header.kind == EntryKind::File);
    let offer = TransferOffer {
        id: *id.as_bytes(),
        items: plan.items.clone(),
        total_size: plan.total,
        text_preview: plan.text_preview.clone(),
        thumbnail: plan.thumbnail.clone(),
        resume: has_files.then(|| resume_key(&plan.items)),
    };
    proto::send(&mut stream.send, &offer).await?;
    let answer: TransferAnswer = proto::recv(&mut stream.recv).await?;
    if !answer.accept {
        return Ok(Outcome::Declined(answer.reason));
    }
    inner.update_transfer(&id, |transfer| transfer.state = TransferState::Transferring);

    let resume: ResumeMap = if offer.resume.is_some() {
        answer
            .resume
            .iter()
            .map(|point| (point.key, (point.len, point.hash)))
            .collect()
    } else {
        ResumeMap::new()
    };
    let sink = |bytes: u64| inner.add_progress(&id, bytes);
    let mut progress = Progress::new(&sink);
    let resumed = send_data(&plan, &resume, &mut *stream.send, &mut progress).await?;
    if resumed > 0 {
        debug!("{}: {resumed} bytes were already there", id.short());
        inner.update_transfer(&id, |transfer| transfer.resumed_bytes = resumed);
    }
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

/// Open the content of a file entry; also returns a name for messages.
async fn open_source(plan: &SendPlan, entry: &PlanEntry) -> Result<(tokio::fs::File, String)> {
    match &entry.source {
        Source::File(path) => Ok((
            tokio::fs::File::open(path).await?,
            path.display().to_string(),
        )),
        Source::Opened(slot) => {
            let file = slot
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
                .ok_or_else(|| Error::InvalidState("a file handle was already used".into()))?;
            let name = plan.items[entry.header.item as usize].name.clone();
            Ok((tokio::fs::File::from_std(file), name))
        }
        Source::None | Source::Text(_) => Err(Error::InvalidState("not a file entry".into())),
    }
}

/// Write the data phase: every entry with its content, then `TransferEnd`.
/// A file whose first bytes the receiver already holds (per `resume`) is
/// continued after them, but only if they still match the file here.
/// Returns how many bytes did not have to be sent.
async fn send_data(
    plan: &SendPlan,
    resume: &ResumeMap,
    send: &mut (dyn AsyncWrite + Send + Unpin),
    progress: &mut Progress<'_>,
) -> Result<u64> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut bytes = 0u64;
    let mut skipped = 0u64;
    for entry in &plan.entries {
        let mut header = entry.header.clone();
        let mut content = None;
        if let Source::File(_) | Source::Opened(_) = &entry.source {
            let (mut file, label) = open_source(plan, entry).await?;
            if file.metadata().await?.len() != header.size {
                return Err(Error::InvalidState(format!(
                    "{label} changed while it was being sent"
                )));
            }
            let mut offset = 0;
            if let Some(&(len, hash)) = resume.get(&entry_key(header.item, &header.path))
                && len > 0
                && len <= header.size
            {
                if hash_prefix(&mut file, len, &mut buf).await? == Some(hash) {
                    offset = len;
                } else {
                    debug!("{label} changed since the interrupted attempt, sending all of it");
                    file.seek(SeekFrom::Start(0)).await?;
                }
            }
            header.offset = (offset > 0).then_some(offset);
            skipped += offset;
            progress.add(offset);
            content = Some((file, label, header.size - offset));
        }
        let wire = Frame::encode(&header)?.to_wire();
        hasher.update(&wire);
        send.write_all(&wire).await?;
        if let Source::Text(data) = &entry.source {
            hasher.update(data);
            send.write_all(data).await?;
            bytes += data.len() as u64;
            progress.add(data.len() as u64);
        }
        if let Some((mut file, label, mut remaining)) = content {
            while remaining > 0 {
                let want = remaining.min(CHUNK as u64) as usize;
                let n = file.read(&mut buf[..want]).await?;
                if n == 0 {
                    return Err(Error::InvalidState(format!(
                        "{label} shrank while it was being sent"
                    )));
                }
                hasher.update(&buf[..n]);
                send.write_all(&buf[..n]).await?;
                remaining -= n as u64;
                bytes += n as u64;
                progress.add(n as u64);
            }
        }
    }
    progress.flush();
    proto::send(
        send,
        &TransferEnd {
            hash: *hasher.finalize().as_bytes(),
            entries: plan.entries.len() as u64,
            bytes,
        },
    )
    .await?;
    Ok(skipped)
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
            resume: Vec::new(),
        },
    )
    .await;
    let _ = stream.send.shutdown().await;
    linger(conn).await;
}

/// Errors after which kept content must not be reused: the sender broke the
/// rules or the data did not verify.
fn poisons_partial(err: &Error) -> bool {
    matches!(
        err,
        Error::Protocol(_) | Error::Crypto(_) | Error::UnsafePath(_)
    )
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
        resumed_bytes: 0,
        resumable: false,
        direct: inner.over_link(&session.conn),
        protocol: ProtocolId::FreeDrop,
        verification_code: None,
    };
    let cancel = CancellationToken::new();
    let (decision_tx, decision_rx) = oneshot::channel();
    inner.register_transfer(
        transfer.clone(),
        cancel.clone(),
        (!auto_accept).then_some(decision_tx),
        None,
    );

    // Decision. Nothing is written before it, not even for a batch that
    // continues an earlier attempt.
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
            verification_code: None,
            identity_changed: false,
        }));
        tokio::select! {
            decision = decision_rx => decision.unwrap_or(false),
            _ = tokio::time::sleep(DECISION_TIMEOUT) => false,
            _ = cancel.cancelled() => false,
            _ = inner.shutdown.cancelled() => false,
            _ = conn.closed() => {
                // The sender gave up while we were still asking.
                inner.finish_transfer(&id, Outcome::Cancelled, false);
                return;
            }
        }
    };

    let needs_disk = offer.items.iter().any(|item| item.kind != ItemKind::Text);
    let download_dir = inner.download_dir();
    let resumable_name = offer
        .resume
        .filter(|_| needs_disk)
        .map(|key| resume_staging_name(&session.peer_id, &key));

    if !accepted {
        // A declined batch is not going to be continued either (quitting
        // while the user is still asked is not declining).
        if let Some(claim) = resumable_name
            .filter(|_| !inner.shutdown.is_cancelled())
            .and_then(|name| inner.claim_staging(name))
        {
            let path = download_dir.join(&claim.name);
            let _ = tokio::task::spawn_blocking(move || {
                let _ = fs::remove_dir_all(path);
                drop(claim);
            })
            .await;
        }
        inner.finish_transfer(&id, Outcome::Declined(None), false);
        refuse(&mut stream, conn.as_ref(), "declined").await;
        return;
    }

    // Staging area: the batch's own if it can be resumed and no other
    // transfer is using it, otherwise a fresh one for this transfer only.
    let (claim, resumable) = match resumable_name.and_then(|name| inner.claim_staging(name)) {
        Some(claim) => (claim, true),
        None => match inner.claim_staging(plain_staging_name(&id)) {
            Some(claim) => (claim, false),
            None => {
                inner.finish_transfer(&id, Outcome::Failed("staging area in use".into()), false);
                refuse(&mut stream, conn.as_ref(), "busy").await;
                return;
            }
        },
    };
    let staging = download_dir.join(&claim.name);
    let points = if needs_disk {
        let (dir, staging, peer) = (download_dir.clone(), staging.clone(), session.peer_id);
        let busy = inner.lock().staging.clone();
        let prepared = tokio::task::spawn_blocking(move || {
            fs::create_dir_all(&dir)?;
            if resumable {
                prune_partials(&dir, &busy);
            }
            prepare_staging(&staging, resumable, &peer)
        })
        .await
        .map_err(|e| Error::Storage(format!("preparing failed: {e}")))
        .and_then(|result| result);
        match prepared {
            Ok(points) => points,
            Err(err) => {
                warn!("cannot receive {}: {err}", id.short());
                inner.finish_transfer(&id, Outcome::Failed(err.to_string()), false);
                refuse(&mut stream, conn.as_ref(), "cannot store files").await;
                return;
            }
        }
    } else {
        Vec::new()
    };
    let reported: HashMap<[u8; 16], u64> =
        points.iter().map(|point| (point.key, point.len)).collect();
    if !points.is_empty() {
        debug!(
            "{}: continuing an earlier attempt, {} files kept",
            id.short(),
            points.len()
        );
    }

    if proto::send(
        &mut stream.send,
        &TransferAnswer {
            accept: true,
            reason: None,
            resume: points,
        },
    )
    .await
    .is_err()
    {
        // Lost before anything new arrived; what an earlier attempt left
        // stays for the next one.
        let keep = resumable && needs_disk;
        if !keep {
            let cleanup = staging.clone();
            let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(cleanup)).await;
        }
        inner.finish_transfer(&id, Outcome::Cancelled, keep);
        return;
    }
    inner.update_transfer(&id, |transfer| transfer.state = TransferState::Transferring);

    // Data phase.
    let sink = |bytes: u64| inner.add_progress(&id, bytes);
    let mut progress = Progress::new(&sink);
    let work = async {
        let received = receive_data(
            &offer,
            &reported,
            &mut *stream.recv,
            &staging,
            &mut progress,
        )
        .await?;
        let saved = if needs_disk {
            let (dir, staging) = (download_dir.clone(), staging.clone());
            let items = received.items;
            tokio::task::spawn_blocking(move || {
                let saved = finalize(&dir, items)?;
                let _ = fs::remove_dir_all(&staging);
                Ok::<_, Error>(saved)
            })
            .await
            .map_err(|e| Error::Storage(format!("finalising failed: {e}")))??
        } else {
            Vec::new()
        };
        let text = (!received.texts.is_empty()).then(|| received.texts.join("\n"));
        Ok::<_, Error>((text, saved, received.resumed))
    };
    let result = tokio::select! {
        result = work => result,
        _ = cancel.cancelled() => Err(Error::Cancelled),
        _ = inner.shutdown.cancelled() => Err(Error::Cancelled),
    };
    match result {
        Ok((text, saved, resumed)) => {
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
            inner.update_transfer(&id, |transfer| transfer.resumed_bytes = resumed);
            inner.finish_transfer(&id, Outcome::Done { text, saved }, false);
            drop(claim);
            linger(conn.as_ref()).await;
        }
        Err(err) => {
            // Quitting the app or losing the connection keeps what arrived
            // (if the batch can be resumed); a cancel by either side, a
            // protocol violation or a failed check throws it away.
            let stopping = inner.shutdown.is_cancelled();
            let poisoned = poisons_partial(&err);
            let outcome = if stopping {
                Outcome::Cancelled
            } else {
                classify(Some(&conn), err)
            };
            let keep = resumable
                && needs_disk
                && !poisoned
                && (stopping || !matches!(outcome, Outcome::Cancelled));
            match &outcome {
                Outcome::Cancelled if stopping => conn.close(close::DONE, ""),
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
            if keep {
                debug!("{}: keeping what arrived for resuming", id.short());
            } else {
                let cleanup = staging.clone();
                let _ = tokio::task::spawn_blocking(move || fs::remove_dir_all(cleanup)).await;
            }
            drop(claim);
            let failed = matches!(outcome, Outcome::Failed(_));
            inner.finish_transfer(&id, outcome, keep);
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
    mapper: PathMapper,
    received: bool,
    /// Directories to create, relative to the item root.
    dirs: Vec<PathBuf>,
    /// Files: path relative to the item root and where the content waits.
    files: Vec<(PathBuf, PathBuf)>,
}

/// A verified data phase, ready for [`finalize`].
struct Received {
    items: Vec<ItemState>,
    texts: Vec<String>,
    /// Bytes kept from an earlier attempt.
    resumed: u64,
}

/// Where the content of a file entry is staged. Resumable content lives
/// under the entry key; a resumed entry must continue exactly what this
/// receiver reported.
fn staged_path(
    files: &Path,
    key: [u8; 16],
    offset: u64,
    reported: &HashMap<[u8; 16], u64>,
    used: &mut HashSet<[u8; 16]>,
    extra: &mut u32,
) -> Result<PathBuf> {
    if used.insert(key) {
        if offset > 0 && reported.get(&key) != Some(&offset) {
            return Err(Error::protocol(
                "the sender resumes a file from a point this device did not offer",
            ));
        }
        Ok(files.join(HEXLOWER.encode(&key)))
    } else if offset > 0 {
        Err(Error::protocol("the sender resumes a file twice"))
    } else {
        // A repeated path gets its own content (and later its own name).
        *extra += 1;
        Ok(files.join(format!("extra-{extra}")))
    }
}

/// Receive and verify the data phase into `staging`, which must exist
/// (with its files subdirectory) unless the offer is text only.
async fn receive_data(
    offer: &TransferOffer,
    reported: &HashMap<[u8; 16], u64>,
    recv: &mut (dyn AsyncRead + Send + Unpin),
    staging: &Path,
    progress: &mut Progress<'_>,
) -> Result<Received> {
    let mut items = Vec::with_capacity(offer.items.len());
    for item in &offer.items {
        items.push(ItemState {
            kind: item.kind,
            name: sanitize::sanitize_component(&item.name)?,
            mapper: PathMapper::new(),
            received: false,
            dirs: Vec::new(),
            files: Vec::new(),
        });
    }
    let files = staging.join(FILES_DIR);

    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; CHUNK];
    let mut announced = 0u64; // sizes of all entries so far
    let mut bytes = 0u64; // content bytes on the stream
    let mut resumed = 0u64;
    let mut entries = 0u64;
    let mut texts: Vec<String> = Vec::new();
    let mut used = HashSet::new();
    let mut extra = 0u32;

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
                let offset = entry.offset.unwrap_or(0);
                if offset > 0 && (entry.kind != EntryKind::File || offset > size) {
                    return Err(Error::protocol("invalid resume offset"));
                }
                announced = announced
                    .checked_add(size)
                    .filter(|sum| *sum <= offer.total_size)
                    .ok_or_else(|| {
                        Error::protocol("the sender delivers more data than it offered")
                    })?;
                match (item.kind, entry.kind) {
                    (ItemKind::Text, EntryKind::Text) => {
                        if item.received || !entry.path.is_empty() || size > MAX_TEXT_BYTES {
                            return Err(Error::protocol("invalid text entry"));
                        }
                        let mut data = vec![0u8; size as usize];
                        recv.read_exact(&mut data).await?;
                        hasher.update(&data);
                        progress.add(size);
                        texts.push(
                            String::from_utf8(data)
                                .map_err(|_| Error::protocol("text is not valid UTF-8"))?,
                        );
                        item.received = true;
                    }
                    (ItemKind::Folder, EntryKind::Dir) => {
                        let relative = item.mapper.map_dir(&entry.path)?;
                        sanitize::safe_join(staging, &relative)?;
                        item.dirs.push(relative);
                    }
                    (ItemKind::File | ItemKind::Folder, EntryKind::File) => {
                        let relative = if item.kind == ItemKind::File {
                            if item.received || !entry.path.is_empty() {
                                return Err(Error::protocol("invalid file entry"));
                            }
                            PathBuf::from(&item.name)
                        } else {
                            item.mapper.map_file(&entry.path)?
                        };
                        sanitize::safe_join(staging, &relative)?;
                        let key = entry_key(entry.item, &entry.path);
                        let target =
                            staged_path(&files, key, offset, reported, &mut used, &mut extra)?;
                        progress.add(offset);
                        resumed += offset;
                        receive_file(
                            recv,
                            &target,
                            size,
                            offset,
                            entry.mtime,
                            &mut hasher,
                            &mut buf,
                            progress,
                        )
                        .await?;
                        item.files.push((relative, target));
                        item.received = true;
                    }
                    _ => return Err(Error::protocol("entry does not fit its item")),
                }
                bytes += size - offset;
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
    Ok(Received {
        items,
        texts,
        resumed,
    })
}

/// Stream the rest of a file into `target`: all `size` bytes into a new
/// file, or, when resuming, the bytes after the kept first `offset`.
#[allow(clippy::too_many_arguments)]
async fn receive_file(
    recv: &mut (dyn AsyncRead + Send + Unpin),
    target: &Path,
    size: u64,
    offset: u64,
    mtime: Option<i64>,
    hasher: &mut blake3::Hasher,
    buf: &mut [u8],
    progress: &mut Progress<'_>,
) -> Result<()> {
    let file = if offset == 0 {
        match tokio::fs::remove_file(target).await {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
        tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target)
            .await?
    } else {
        let meta = tokio::fs::symlink_metadata(target).await?;
        if !meta.is_file() || meta.len() != offset {
            return Err(Error::Storage(
                "the part kept from an earlier attempt changed".into(),
            ));
        }
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(target)
            .await?;
        file.seek(SeekFrom::Start(offset)).await?;
        file
    };
    let mut writer = BufWriter::with_capacity(CHUNK, file);
    let mut remaining = size - offset;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        let n = match recv.read(&mut buf[..want]).await {
            Ok(0) => Err(Error::Io(std::io::ErrorKind::UnexpectedEof.into())),
            Ok(n) => Ok(n),
            Err(err) => Err(err.into()),
        };
        let n = match n {
            Ok(n) => n,
            Err(err) => {
                // Keep everything that did arrive, for resuming.
                let _ = writer.flush().await;
                return Err(err);
            }
        };
        hasher.update(&buf[..n]);
        writer.write_all(&buf[..n]).await?;
        remaining -= n as u64;
        progress.add(n as u64);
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
fn finalize(download_dir: &Path, items: Vec<ItemState>) -> Result<Vec<PathBuf>> {
    let mut saved = Vec::new();
    for item in items {
        match item.kind {
            ItemKind::Text => {}
            ItemKind::File => {
                let (_, staged) = item
                    .files
                    .into_iter()
                    .next()
                    .ok_or_else(|| Error::protocol("the sender left out an offered item"))?;
                let target = sanitize::reserve_unique(download_dir, &item.name, Slot::File)?;
                fs::rename(staged, &target)?;
                saved.push(target);
            }
            ItemKind::Folder => {
                let target = sanitize::reserve_unique(download_dir, &item.name, Slot::Dir)?;
                for dir in &item.dirs {
                    fs::create_dir_all(sanitize::safe_join(&target, dir)?)?;
                }
                for (relative, staged) in &item.files {
                    let path = sanitize::safe_join(&target, relative)?;
                    if let Some(parent) = path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(staged, &path)?;
                }
                saved.push(target);
            }
        }
    }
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
            resume: None,
        }
    }

    // ----------------------------------------------------- resume helpers

    fn peer() -> DeviceId {
        DeviceId::from_bytes([7; DeviceId::LEN])
    }

    fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state as u8
            })
            .collect()
    }

    /// The offer a current sender makes for `plan`.
    fn offer_for(plan: &SendPlan) -> TransferOffer {
        TransferOffer {
            id: [2; 16],
            items: plan.items.clone(),
            total_size: plan.total,
            text_preview: None,
            thumbnail: None,
            resume: Some(resume_key(&plan.items)),
        }
    }

    /// The sender's data phase as raw stream bytes, and the bytes skipped.
    async fn sent(plan: &SendPlan, points: &[ResumePoint]) -> (Vec<u8>, u64) {
        let resume: ResumeMap = points
            .iter()
            .map(|point| (point.key, (point.len, point.hash)))
            .collect();
        let sink = |_: u64| {};
        let mut progress = Progress::new(&sink);
        let mut out = Vec::new();
        let skipped = send_data(plan, &resume, &mut out, &mut progress)
            .await
            .unwrap();
        (out, skipped)
    }

    /// The receiver's data phase over `stream`.
    async fn received(
        offer: &TransferOffer,
        points: &[ResumePoint],
        mut stream: &[u8],
        staging: &Path,
    ) -> Result<Received> {
        let reported = points.iter().map(|point| (point.key, point.len)).collect();
        let sink = |_: u64| {};
        let mut progress = Progress::new(&sink);
        receive_data(offer, &reported, &mut stream, staging, &mut progress).await
    }

    /// Every file and directory below `root` with its content.
    fn snapshot(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
        fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/");
                if path.is_dir() {
                    out.push((name, None));
                    walk(root, &path, out);
                } else {
                    out.push((name, Some(fs::read(&path).unwrap())));
                }
            }
        }
        let mut out = Vec::new();
        walk(root, root, &mut out);
        out.sort();
        out
    }

    fn visible(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with(STAGING_PREFIX))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn interrupted_transfer_resumes_where_it_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let album = dir.path().join("src").join("Album");
        fs::create_dir_all(album.join("b")).unwrap();
        fs::create_dir_all(album.join("empty")).unwrap();
        fs::write(album.join("a.bin"), pseudo_random(300 * 1024, 1)).unwrap();
        fs::write(album.join("b").join("big.bin"), pseudo_random(3 << 20, 2)).unwrap();
        let movie = dir.path().join("src").join("movie.bin");
        fs::write(&movie, pseudo_random(2 << 20, 3)).unwrap();
        let paths = vec![album.clone(), movie.clone()];
        let downloads = dir.path().join("downloads");
        fs::create_dir(&downloads).unwrap();

        let plan = plan_files(&paths).unwrap();
        let offer = offer_for(&plan);
        let staging = downloads.join(resume_staging_name(&peer(), &offer.resume.unwrap()));

        // First attempt: the connection drops in the middle of big.bin.
        assert!(prepare_staging(&staging, true, &peer()).unwrap().is_empty());
        let (full, skipped) = sent(&plan, &[]).await;
        assert_eq!(skipped, 0);
        let cut = full.len() / 2;
        let err = received(&offer, &[], &full[..cut], &staging)
            .await
            .err()
            .expect("a cut stream fails");
        assert!(!poisons_partial(&err), "{err}");
        assert!(visible(&downloads).is_empty(), "nothing may be visible yet");

        // Second attempt: the receiver reports what it has, the sender
        // checks it and only sends the rest.
        let points = prepare_staging(&staging, true, &peer()).unwrap();
        assert_eq!(points.len(), 2, "a.bin complete and part of big.bin");
        let kept: u64 = points.iter().map(|point| point.len).sum();
        assert!(
            kept > cut as u64 - 4096 && kept < cut as u64,
            "{kept} of {cut}"
        );
        let plan = plan_files(&paths).unwrap();
        assert_eq!(offer_for(&plan).resume, offer.resume);
        let (rest, skipped) = sent(&plan, &points).await;
        assert_eq!(skipped, kept);
        assert!(rest.len() as u64 <= full.len() as u64 - kept + 64);

        let got = received(&offer, &points, &rest, &staging).await.unwrap();
        assert_eq!(got.resumed, kept);
        let saved = finalize(&downloads, got.items).unwrap();
        assert_eq!(
            saved,
            vec![downloads.join("Album"), downloads.join("movie.bin")]
        );
        assert_eq!(snapshot(&downloads.join("Album")), snapshot(&album));
        assert_eq!(
            fs::read(downloads.join("movie.bin")).unwrap(),
            fs::read(&movie).unwrap()
        );
    }

    #[tokio::test]
    async fn a_file_changed_in_between_is_sent_again_in_full() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("report.bin");
        let original = pseudo_random(2 << 20, 4);
        fs::write(&source, &original).unwrap();
        let downloads = dir.path().join("downloads");
        fs::create_dir(&downloads).unwrap();

        // Interrupt, change the file, resume; three kinds of change.
        let mut changed = original.clone();
        changed[10] ^= 0xFF; // same size, different start
        let shrunk = original[..1000].to_vec(); // shorter than the kept part
        let mut grown = original.clone(); // appended: the kept part still matches
        grown.extend_from_slice(&pseudo_random(5000, 5));
        for (case, new, resumes) in [
            ("changed", changed, false),
            ("shrunk", shrunk, false),
            ("grown", grown, true),
        ] {
            fs::write(&source, &original).unwrap();
            let plan = plan_files(std::slice::from_ref(&source)).unwrap();
            let offer = offer_for(&plan);
            let staging = downloads.join(resume_staging_name(&peer(), &offer.resume.unwrap()));
            prepare_staging(&staging, true, &peer()).unwrap();
            let (full, _) = sent(&plan, &[]).await;
            assert!(
                received(&offer, &[], &full[..full.len() / 2], &staging)
                    .await
                    .is_err()
            );

            fs::write(&source, &new).unwrap();
            let points = prepare_staging(&staging, true, &peer()).unwrap();
            assert_eq!(points.len(), 1, "{case}");
            let plan = plan_files(std::slice::from_ref(&source)).unwrap();
            let offer = offer_for(&plan);
            let (rest, skipped) = sent(&plan, &points).await;
            assert_eq!(skipped > 0, resumes, "{case}");
            if !resumes {
                assert!(rest.len() > new.len(), "{case}");
            }
            let got = received(&offer, &points, &rest, &staging).await.unwrap();
            let saved = finalize(&downloads, got.items).unwrap();
            fs::remove_dir_all(&staging).unwrap();
            assert_eq!(fs::read(&saved[0]).unwrap(), new, "{case}");
            fs::remove_file(&saved[0]).unwrap();
        }
    }

    /// What a version 1 peer sends or expects: entries without offsets and
    /// a hash over everything.
    fn version_1_stream(plan: &SendPlan) -> Vec<u8> {
        let mut out = Vec::new();
        let mut hasher = blake3::Hasher::new();
        let mut bytes = 0;
        for entry in &plan.entries {
            let wire = Frame::encode(&entry.header).unwrap().to_wire();
            let data = match &entry.source {
                Source::File(path) => fs::read(path).unwrap(),
                _ => Vec::new(),
            };
            hasher.update(&wire);
            hasher.update(&data);
            out.extend_from_slice(&wire);
            out.extend_from_slice(&data);
            bytes += data.len() as u64;
        }
        let end = TransferEnd {
            hash: *hasher.finalize().as_bytes(),
            entries: plan.entries.len() as u64,
            bytes,
        };
        out.extend_from_slice(&Frame::encode(&end).unwrap().to_wire());
        out
    }

    #[tokio::test]
    async fn version_1_peers_still_transfer_everything() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("photo.jpg");
        fs::write(&source, pseudo_random(700 * 1024, 6)).unwrap();
        let downloads = dir.path().join("downloads");
        fs::create_dir(&downloads).unwrap();
        let plan = plan_files(std::slice::from_ref(&source)).unwrap();

        // A version 1 receiver reports nothing; it gets exactly the version
        // 1 stream.
        let (stream, _) = sent(&plan, &[]).await;
        assert_eq!(stream, version_1_stream(&plan));

        // A version 1 sender offers no resume key, so the receiver uses a
        // fresh staging area that is not kept.
        let mut old_offer = offer_for(&plan);
        old_offer.resume = None;
        let staging = downloads.join(plain_staging_name(&TransferId::from_bytes(old_offer.id)));
        assert!(
            prepare_staging(&staging, false, &peer())
                .unwrap()
                .is_empty()
        );
        let got = received(&old_offer, &[], &stream, &staging).await.unwrap();
        let saved = finalize(&downloads, got.items).unwrap();
        fs::remove_dir_all(&staging).unwrap();
        assert_eq!(fs::read(&saved[0]).unwrap(), fs::read(&source).unwrap());

        // A version 1 sender ignores what the receiver reported and sends
        // everything; the kept part is simply replaced.
        let offer = offer_for(&plan);
        let staging = downloads.join(resume_staging_name(&peer(), &offer.resume.unwrap()));
        prepare_staging(&staging, true, &peer()).unwrap();
        assert!(
            received(&offer, &[], &stream[..stream.len() / 3], &staging)
                .await
                .is_err()
        );
        let points = prepare_staging(&staging, true, &peer()).unwrap();
        assert_eq!(points.len(), 1);
        let got = received(&offer, &points, &stream, &staging).await.unwrap();
        assert_eq!(got.resumed, 0);
        let saved = finalize(&downloads, got.items).unwrap();
        assert_eq!(fs::read(&saved[0]).unwrap(), fs::read(&source).unwrap());
    }

    #[tokio::test]
    async fn offsets_the_receiver_did_not_offer_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join(".freedrop-test.partial");
        prepare_staging(&staging, false, &peer()).unwrap();
        let offer = offer(vec![item("f.bin", ItemKind::File, 10)], 10);
        let point = ResumePoint {
            key: entry_key(0, &[]),
            len: 4,
            hash: [0; 32],
        };
        for (offset, points) in [
            (5, vec![point.clone()]),  // not the reported length
            (4, vec![]),               // nothing was reported
            (11, vec![point.clone()]), // beyond the file
        ] {
            let header = TransferEntry {
                item: 0,
                path: Vec::new(),
                kind: EntryKind::File,
                size: 10,
                mtime: None,
                offset: Some(offset),
            };
            let mut stream = Frame::encode(&header).unwrap().to_wire();
            stream.extend_from_slice(&[0u8; 10][..(10u64.saturating_sub(offset)) as usize]);
            let err = received(&offer, &points, &stream, &staging)
                .await
                .err()
                .expect("rejected");
            assert!(poisons_partial(&err), "{offset}: {err}");
        }
    }

    #[test]
    fn keys_name_the_batch_and_the_entry() {
        let a = vec![item("a", ItemKind::File, 3), item("d", ItemKind::Folder, 4)];
        let mut resized = a.clone();
        resized[0].size = 99;
        assert_eq!(resume_key(&a), resume_key(&resized), "sizes may change");
        let mut renamed = a.clone();
        renamed[0].name = "b".into();
        assert_ne!(resume_key(&a), resume_key(&renamed));
        let mut rekinded = a.clone();
        rekinded[0].kind = ItemKind::Folder;
        assert_ne!(resume_key(&a), resume_key(&rekinded));

        let path = |parts: &[&str]| parts.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_ne!(
            entry_key(0, &path(&["ab"])),
            entry_key(0, &path(&["a", "b"]))
        );
        assert_ne!(entry_key(0, &path(&["a"])), entry_key(1, &path(&["a"])));

        let other = DeviceId::from_bytes([8; DeviceId::LEN]);
        let key = resume_key(&a);
        let name = resume_staging_name(&peer(), &key);
        assert!(is_resumable_staging(&name));
        assert_ne!(name, resume_staging_name(&other, &key));
        assert!(!is_resumable_staging(&plain_staging_name(
            &TransferId::random()
        )));
    }

    #[test]
    fn only_kept_content_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        prepare_staging(&staging, true, &peer()).unwrap();
        let files = staging.join(FILES_DIR);
        let key = entry_key(0, &[]);
        fs::write(files.join(HEXLOWER.encode(&key)), b"hello").unwrap();
        fs::write(files.join(HEXLOWER.encode(&[1; 16])), b"").unwrap(); // empty
        fs::write(files.join("extra-1"), b"repeated path").unwrap();
        fs::write(files.join("notes.txt"), b"not ours").unwrap();
        fs::create_dir(files.join(HEXLOWER.encode(&[2; 16]))).unwrap();
        let points = prepare_staging(&staging, true, &peer()).unwrap();
        assert_eq!(
            points,
            vec![ResumePoint {
                key,
                len: 5,
                hash: *blake3::hash(b"hello").as_bytes(),
            }]
        );
    }

    #[test]
    fn abandoned_partials_are_pruned() {
        let dir = tempfile::tempdir().unwrap();
        let downloads = dir.path();
        let make = |seed: u8, age_days: u64| {
            let name = resume_staging_name(&peer(), &[seed; 32]);
            let staging = downloads.join(&name);
            prepare_staging(&staging, true, &peer()).unwrap();
            let marker = fs::File::options()
                .write(true)
                .open(staging.join(RESUME_MARKER))
                .unwrap();
            marker
                .set_modified(SystemTime::now() - Duration::from_secs(age_days * 86_400 + 60))
                .unwrap();
            name
        };
        let old = make(1, 8);
        let old_but_busy = make(2, 8);
        let recent = make(3, 6);
        fs::create_dir(downloads.join("Photos")).unwrap();
        fs::create_dir(downloads.join(".freedrop-notes")).unwrap();

        prune_partials(downloads, &HashSet::from([old_but_busy.clone()]));
        assert!(!downloads.join(&old).exists());
        assert!(downloads.join(&old_but_busy).exists());
        assert!(downloads.join(&recent).exists());
        assert!(downloads.join("Photos").exists());
        assert!(downloads.join(".freedrop-notes").exists());

        // Beyond the limit the oldest go.
        let many: Vec<String> = (10..10 + MAX_PARTIALS as u8 + 2)
            .map(|seed| make(seed, 1))
            .collect();
        prune_partials(downloads, &HashSet::new());
        assert!(!downloads.join(&recent).exists(), "the oldest went first");
        assert!(
            !downloads.join(&old_but_busy).exists(),
            "no longer busy and old"
        );
        let left = many
            .iter()
            .filter(|name| downloads.join(name).exists())
            .count();
        assert_eq!(left, MAX_PARTIALS);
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
