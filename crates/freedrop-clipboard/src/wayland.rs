//! Wayland clipboard backend built on the data-control protocols.
//!
//! Regular Wayland clients only see the clipboard while they have keyboard
//! focus, which is useless for a background service. Clipboard managers use a
//! data-control protocol instead: `ext-data-control-v1` (the standardised
//! one, preferred) or its predecessor `wlr-data-control-unstable-v1`. Both
//! are structurally identical, so everything below is written once against
//! the small `Manager`/`Device`/`Source`/`Offer` wrapper enums. A
//! compositor that offers neither (GNOME) cannot be supported and
//! [`WaylandClipboard::new`] says so.
//!
//! Threads:
//!
//! * the **event thread** owns the Wayland event queue. It never blocks on
//!   anything but the compositor: commands from other threads arrive through
//!   a channel and the thread is woken up with a `wl_display.sync` request
//!   (the compositor's answer ends its blocking read);
//! * the **reader thread** reads what other applications copied, one
//!   selection at a time and always the newest one;
//! * short lived **helper threads** serve paste requests (which may have to
//!   wait for another device) and pump pipes, so that a slow peer, a slow
//!   reader or a stuck source can only ever block itself.
//!
//! Our own data sources advertise the private MIME type
//! [`MIME_OWN_SOURCE`]; a selection carrying it is never reported as a local
//! copy, which is what keeps content from echoing between devices.
//!
//! Only the regular clipboard is handled. The primary selection (middle
//! click) is deliberately left alone; its offers are destroyed unread.
//!
//! Things Wayland does not let a client do better:
//!
//! * a selection lives in the application that set it. Local content that was
//!   put back after an offer is therefore served by this backend and gone
//!   when it stops, unless a clipboard manager keeps a copy;
//! * a clipboard manager that reads every new selection right away makes an
//!   offer fetch its content immediately instead of at the first paste;
//! * writing to a paste target that went away raises `SIGPIPE`. Rust programs
//!   ignore it; a host with another runtime has to do the same.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    RemoteOffer, SkipReason,
};
use freedrop_core::{Error, Result};
use tracing::{debug, warn};
use wayland_client::backend::WaylandError;
use wayland_client::globals::{Global, GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_seat::{self, WlSeat};
use wayland_client::{
    ConnectError, Connection, Dispatch, EventQueue, Proxy, QueueHandle, event_created_child,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_device_v1::{
    self, ExtDataControlDeviceV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_manager_v1::ExtDataControlManagerV1;
use wayland_protocols::ext::data_control::v1::client::ext_data_control_offer_v1::{
    self, ExtDataControlOfferV1,
};
use wayland_protocols::ext::data_control::v1::client::ext_data_control_source_v1::{
    self, ExtDataControlSourceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_device_v1::{
    self, ZwlrDataControlDeviceV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1;
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_offer_v1::{
    self, ZwlrDataControlOfferV1,
};
use wayland_protocols_wlr::data_control::v1::client::zwlr_data_control_source_v1::{
    self, ZwlrDataControlSourceV1,
};

use crate::SetupError;

// ------------------------------------------------------------ MIME types

const MIME_TEXT_PLAIN: &str = "text/plain";
const MIME_UTF8_STRING: &str = "UTF8_STRING";
/// Every target under which text is offered to other applications. All of
/// them are served with the same UTF-8 bytes.
const TEXT_TARGETS: [&str; 5] = [
    MIME_TEXT,
    MIME_TEXT_PLAIN,
    MIME_UTF8_STRING,
    "STRING",
    "TEXT",
];

/// Password managers (KeePassXC, Plasma's own tools, ...) add this type with
/// the content `secret` to ask clipboard managers not to record a copy.
const MIME_PASSWORD_HINT: &str = "x-kde-passwordManagerHint";
const PASSWORD_HINT_SECRET: &[u8] = b"secret";
/// The hint is a single word; nothing longer is worth reading.
const PASSWORD_HINT_LIMIT: u64 = 256;

/// Marks the data sources of this backend. The compositor announces our own
/// selection back to us like any other one; this type is how it is told
/// apart from something the user copied. Requests for it get no data.
pub const MIME_OWN_SOURCE: &str = "application/x-freedrop-clipboard-source";

// ---------------------------------------------------------------- limits

/// A source that delivers nothing for this long is given up on.
const READ_IDLE_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for reading one representation, however lively the source.
const READ_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
/// How often a read in progress looks whether it is still wanted.
const READ_POLL: Duration = Duration::from_millis(25);
const READ_CHUNK: usize = 64 * 1024;
/// Patience with a paste target whose pipe is non-blocking and full.
const WRITE_STALL_TIMEOUT: Duration = Duration::from_secs(30);
/// How long `offer`/`withdraw`/`stop` wait for the event thread.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// Upper bound for concurrently running helper threads. Each one is blocked
/// on a different application at worst, so the bound is only ever reached
/// when applications misbehave.
const MAX_HELPERS: usize = 32;

const NO_DATA_CONTROL: &str = "the compositor offers neither ext-data-control-v1 nor \
    wlr-data-control-unstable-v1 (GNOME does not; KDE Plasma, Sway and other wlroots based \
    compositors do), and without one of them a background application cannot access the Wayland clipboard";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn backend_error(context: &str, err: impl std::fmt::Display) -> Error {
    Error::Io(io::Error::other(format!(
        "Wayland clipboard: {context}: {err}"
    )))
}

fn not_running() -> Error {
    Error::InvalidState("the Wayland clipboard is not running".into())
}

// ------------------------------------------------- pure selection logic

/// The canonical type behind a target another application asks our source
/// for, or `None` if we do not serve it.
fn canonical_mime(target: &str) -> Option<&'static str> {
    if TEXT_TARGETS.contains(&target) {
        Some(MIME_TEXT)
    } else if target == MIME_PNG {
        Some(MIME_PNG)
    } else {
        None
    }
}

/// The targets a source advertises for content of the given canonical
/// types (without [`MIME_OWN_SOURCE`], which every source gets on top).
fn source_targets<'a>(kinds: impl IntoIterator<Item = &'a str>) -> Vec<&'static str> {
    let (mut text, mut png) = (false, false);
    for kind in kinds {
        text |= kind == MIME_TEXT;
        png |= kind == MIME_PNG;
    }
    let mut targets = Vec::new();
    if text {
        targets.extend(TEXT_TARGETS);
    }
    if png {
        targets.push(MIME_PNG);
    }
    targets
}

/// `text/plain` with an explicit UTF-8 charset, in any spelling
/// (`text/plain; charset=UTF-8`, ...).
fn is_utf8_text_plain(mime: &str) -> bool {
    let mut parts = mime.split(';');
    let essence = parts.next().unwrap_or_default().trim();
    essence.eq_ignore_ascii_case(MIME_TEXT_PLAIN)
        && parts.any(|parameter| {
            let parameter: String = parameter.chars().filter(|c| !c.is_whitespace()).collect();
            parameter.eq_ignore_ascii_case("charset=utf-8")
        })
}

/// The best text representation among the offered types: explicit UTF-8
/// first, then `UTF8_STRING`, then plain `text/plain`.
fn pick_text_mime(offered: &[String]) -> Option<&str> {
    let find = |wanted: &dyn Fn(&str) -> bool| {
        offered.iter().map(String::as_str).find(|mime| wanted(mime))
    };
    find(&|mime| mime == MIME_TEXT)
        .or_else(|| find(&is_utf8_text_plain))
        .or_else(|| find(&|mime| mime == MIME_UTF8_STRING))
        .or_else(|| find(&|mime| mime.trim().eq_ignore_ascii_case(MIME_TEXT_PLAIN)))
}

/// Whether a selection with these types is one of our own data sources (an
/// offer or restored content) rather than something the user copied.
fn is_own_source(offered: &[String]) -> bool {
    offered.iter().any(|mime| mime == MIME_OWN_SOURCE)
}

/// What to read from a selection, judging by the types it offers.
#[derive(Debug, PartialEq, Eq)]
struct ReadPlan {
    /// The password manager hint is present and has to be read first.
    hint: bool,
    /// The offered type to read text from.
    text: Option<String>,
    png: bool,
}

impl ReadPlan {
    fn new(offered: &[String]) -> Self {
        ReadPlan {
            hint: offered.iter().any(|mime| mime == MIME_PASSWORD_HINT),
            text: pick_text_mime(offered).map(str::to_string),
            png: offered.iter().any(|mime| mime == MIME_PNG),
        }
    }
}

fn is_secret_hint(data: &[u8]) -> bool {
    data.trim_ascii() == PASSWORD_HINT_SECRET
}

/// Text as valid UTF-8. Sources of plain `text/plain` do not promise an
/// encoding; whatever is not UTF-8 is replaced rather than passed on.
fn into_utf8(data: Vec<u8>) -> Vec<u8> {
    match String::from_utf8(data) {
        Ok(text) => text.into_bytes(),
        Err(err) => String::from_utf8_lossy(err.as_bytes())
            .into_owned()
            .into_bytes(),
    }
}

/// Result of reading one representation from a pipe.
#[derive(Debug, PartialEq, Eq)]
enum ReadOutcome {
    Data(Vec<u8>),
    /// More than the allowed number of bytes.
    TooLarge,
    /// The source did not deliver in time.
    TimedOut,
    /// The pipe could not be set up or read.
    Failed,
    /// Nobody is interested any more (newer selection, backend stopped).
    Superseded,
}

/// Work out what a selection made by another application means.
///
/// `receive(mime, limit)` reads one of the offered types, giving up beyond
/// `limit` bytes. Returns `None` if the selection was superseded while it was
/// being read. Nothing but the hint is read from a selection marked secret,
/// and all content together may take up at most `max_bytes`.
fn read_selection(
    offered: &[String],
    max_bytes: u64,
    mut receive: impl FnMut(&str, u64) -> ReadOutcome,
) -> Option<LocalChange> {
    let plan = ReadPlan::new(offered);
    if plan.hint {
        match receive(MIME_PASSWORD_HINT, PASSWORD_HINT_LIMIT) {
            ReadOutcome::Data(hint) if !is_secret_hint(&hint) => {}
            ReadOutcome::TooLarge => {}
            ReadOutcome::Superseded => return None,
            // "secret" - or a hint that cannot be read, in which case the
            // content is better treated as private than leaked.
            _ => return Some(LocalChange::Skipped(SkipReason::Sensitive)),
        }
    }
    if plan.text.is_none() && !plan.png {
        return Some(LocalChange::Skipped(SkipReason::Unsupported));
    }

    let mut items = Vec::new();
    let mut used = 0u64;
    let mut failed = false;
    if let Some(mime) = &plan.text {
        match receive(mime, max_bytes) {
            ReadOutcome::Data(data) => {
                let data = into_utf8(data);
                used = data.len() as u64;
                if !data.is_empty() {
                    items.push(ClipboardItem {
                        mime: MIME_TEXT.to_string(),
                        data,
                    });
                }
            }
            ReadOutcome::TooLarge => return Some(LocalChange::Skipped(SkipReason::TooLarge)),
            ReadOutcome::Superseded => return None,
            ReadOutcome::TimedOut | ReadOutcome::Failed => failed = true,
        }
    }
    // Replacing invalid sequences can make text grow.
    if used > max_bytes {
        return Some(LocalChange::Skipped(SkipReason::TooLarge));
    }
    if plan.png {
        match receive(MIME_PNG, max_bytes - used) {
            ReadOutcome::Data(data) => {
                if !data.is_empty() {
                    items.push(ClipboardItem::png(data));
                }
            }
            ReadOutcome::TooLarge => return Some(LocalChange::Skipped(SkipReason::TooLarge)),
            ReadOutcome::Superseded => return None,
            ReadOutcome::TimedOut | ReadOutcome::Failed => failed = true,
        }
    }

    Some(if !items.is_empty() {
        LocalChange::Content(items)
    } else if failed {
        LocalChange::Skipped(SkipReason::Unsupported)
    } else {
        LocalChange::Skipped(SkipReason::Empty)
    })
}

// --------------------------------------------------------- pipes, threads

/// Budget for helper threads; see [`MAX_HELPERS`].
struct Helpers {
    live: AtomicUsize,
    max: usize,
}

struct HelperSlot(Arc<Helpers>);

impl Drop for HelperSlot {
    fn drop(&mut self) {
        self.0.live.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Helpers {
    fn new(max: usize) -> Arc<Self> {
        Arc::new(Helpers {
            live: AtomicUsize::new(0),
            max,
        })
    }

    /// Run `work` on its own thread. Returns false (and drops `work`, closing
    /// whatever it owns) if the budget is used up or no thread can be made.
    fn spawn(self: &Arc<Self>, name: &str, work: impl FnOnce() + Send + 'static) -> bool {
        if self.live.fetch_add(1, Ordering::SeqCst) >= self.max {
            self.live.fetch_sub(1, Ordering::SeqCst);
            return false;
        }
        let slot = HelperSlot(self.clone());
        thread::Builder::new()
            .name(name.to_string())
            .spawn(move || {
                let _slot = slot;
                work();
            })
            .is_ok()
    }
}

#[derive(Clone, Copy)]
struct ReadTimeouts {
    idle: Duration,
    total: Duration,
}

/// Read `reader` to its end without trusting the other side: at most `limit`
/// bytes, within `timeouts`, and only as long as `cancelled` stays false.
///
/// Pipes cannot be read with a timeout in safe Rust, so a helper thread does
/// the blocking reads and hands the chunks over. When this function gives up,
/// that thread stays behind until the source writes or closes its end.
fn read_capped<R: Read + Send + 'static>(
    reader: R,
    limit: u64,
    timeouts: ReadTimeouts,
    helpers: &Arc<Helpers>,
    cancelled: &dyn Fn() -> bool,
) -> ReadOutcome {
    let (chunks, incoming) = mpsc::sync_channel::<io::Result<Vec<u8>>>(4);
    let spawned = helpers.spawn("freedrop-wayland-pipe", move || {
        let mut reader = reader;
        let mut total = 0u64;
        loop {
            let mut chunk = vec![0u8; READ_CHUNK];
            match reader.read(&mut chunk) {
                // End of data: dropping the sender tells the consumer.
                Ok(0) => return,
                Ok(n) => {
                    chunk.truncate(n);
                    total += n as u64;
                    // Past the limit the rest is of no interest.
                    if chunks.send(Ok(chunk)).is_err() || total > limit {
                        return;
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
                Err(err) => {
                    let _ = chunks.send(Err(err));
                    return;
                }
            }
        }
    });
    if !spawned {
        warn!("too many clipboard transfers are stuck; not reading the selection");
        return ReadOutcome::Failed;
    }

    let started = Instant::now();
    let mut last_progress = started;
    let mut data = Vec::new();
    loop {
        match incoming.recv_timeout(READ_POLL) {
            Ok(Ok(chunk)) => {
                data.extend_from_slice(&chunk);
                last_progress = Instant::now();
                if data.len() as u64 > limit {
                    return ReadOutcome::TooLarge;
                }
            }
            Ok(Err(err)) => {
                debug!("reading the selection failed: {err}");
                return ReadOutcome::Failed;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return ReadOutcome::Data(data),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        if cancelled() {
            return ReadOutcome::Superseded;
        }
        if last_progress.elapsed() > timeouts.idle || started.elapsed() > timeouts.total {
            return ReadOutcome::TimedOut;
        }
    }
}

/// `write_all` that also copes with a non-blocking descriptor: a full pipe
/// is retried until nothing moved for `stall`.
fn write_all_patiently(
    writer: &mut impl Write,
    mut data: &[u8],
    stall: Duration,
) -> io::Result<()> {
    let mut stalled_since: Option<Instant> = None;
    while !data.is_empty() {
        match writer.write(data) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                data = &data[n..];
                stalled_since = None;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if stalled_since.get_or_insert_with(Instant::now).elapsed() > stall {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                thread::sleep(Duration::from_millis(5));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

// ------------------------------------------------------- source contents

enum Fetched {
    No,
    Ready(Arc<Vec<u8>>),
    /// The last fetch failed at this time.
    Failed(Instant),
}

/// Content of another device, fetched when first pasted and kept for as long
/// as the offer is on the clipboard.
struct RemoteContent {
    id: OfferId,
    text: Option<Mutex<Fetched>>,
    png: Option<Mutex<Fetched>>,
}

impl RemoteContent {
    /// `None` if the offer has no type this backend can put on the clipboard.
    fn new(offer: &RemoteOffer) -> Option<Self> {
        let has = |mime: &str| offer.kinds.iter().any(|kind| kind.mime == mime);
        let slot = |mime: &str| has(mime).then(|| Mutex::new(Fetched::No));
        let content = RemoteContent {
            id: offer.id,
            text: slot(MIME_TEXT),
            png: slot(MIME_PNG),
        };
        (content.text.is_some() || content.png.is_some()).then_some(content)
    }

    /// The bytes of `canonical`, calling `fetch` unless they are cached.
    ///
    /// Requests for the same type wait for each other, so an application
    /// asking for several text targets at once causes a single fetch, and a
    /// failure is shared by everyone who was already waiting for it.
    fn get(
        &self,
        canonical: &str,
        fetch: impl FnOnce() -> Result<Vec<u8>>,
    ) -> Option<Arc<Vec<u8>>> {
        let slot = match canonical {
            MIME_TEXT => self.text.as_ref()?,
            MIME_PNG => self.png.as_ref()?,
            _ => return None,
        };
        let asked = Instant::now();
        let mut fetched = lock(slot);
        match &*fetched {
            Fetched::Ready(data) => return Some(data.clone()),
            Fetched::Failed(at) if *at >= asked => return None,
            _ => {}
        }
        match fetch() {
            Ok(data) => {
                debug!(
                    "fetched {canonical} of {:?} ({} bytes)",
                    self.id,
                    data.len()
                );
                let data = Arc::new(data);
                *fetched = Fetched::Ready(data.clone());
                Some(data)
            }
            Err(err) => {
                warn!("fetching {canonical} of {:?} failed: {err}", self.id);
                *fetched = Fetched::Failed(Instant::now());
                None
            }
        }
    }
}

/// What one of our data sources serves.
enum Payload {
    /// Content of another device.
    Remote(RemoteContent),
    /// The previous local content, put back after an offer ended.
    Local(Arc<Vec<ClipboardItem>>),
}

impl Payload {
    fn targets(&self) -> Vec<&'static str> {
        match self {
            Payload::Remote(remote) => source_targets(
                [
                    remote.text.as_ref().map(|_| MIME_TEXT),
                    remote.png.as_ref().map(|_| MIME_PNG),
                ]
                .into_iter()
                .flatten(),
            ),
            Payload::Local(items) => source_targets(items.iter().map(|item| item.mime.as_str())),
        }
    }
}

// ----------------------------------------------------------------- shared

/// State shared by the event thread, the reader thread and the helpers.
struct Shared {
    host: Arc<dyn ClipboardHost>,
    conn: Connection,
    stopped: AtomicBool,
    /// Counts selection events; a read belongs to the generation it started in.
    generation: AtomicU64,
    /// What the user last copied on this device, as far as it could be read.
    last_local: Mutex<Arc<Vec<ClipboardItem>>>,
    helpers: Arc<Helpers>,
}

impl Shared {
    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::SeqCst)
    }

    fn is_stale(&self, generation: u64) -> bool {
        self.stopped() || self.generation.load(Ordering::SeqCst) != generation
    }

    /// Flush requests to the compositor. A full socket is not an error; the
    /// event thread flushes again before it waits.
    fn flush(&self) -> Result<()> {
        match self.conn.flush() {
            Ok(()) => Ok(()),
            Err(WaylandError::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => Ok(()),
            Err(err) => Err(backend_error(
                "the connection to the compositor failed",
                err,
            )),
        }
    }
}

// ------------------------------------------------------ protocol wrappers

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Protocol {
    Ext,
    Wlr,
}

/// Run the same expression on whichever protocol's proxy a wrapper holds.
macro_rules! either {
    ($wrapper:expr, $proxy:ident => $body:expr) => {
        match $wrapper {
            Self::Ext($proxy) => $body,
            Self::Wlr($proxy) => $body,
        }
    };
}

enum Manager {
    Ext(ExtDataControlManagerV1),
    Wlr(ZwlrDataControlManagerV1),
}

enum Device {
    Ext(ExtDataControlDeviceV1),
    Wlr(ZwlrDataControlDeviceV1),
}

#[derive(PartialEq, Eq)]
enum Source {
    Ext(ExtDataControlSourceV1),
    Wlr(ZwlrDataControlSourceV1),
}

enum Offer {
    Ext(ExtDataControlOfferV1),
    Wlr(ZwlrDataControlOfferV1),
}

impl Manager {
    fn bind(protocol: Protocol, globals: &GlobalList, qh: &QueueHandle<State>) -> Result<Self> {
        let failed = |err| backend_error("cannot bind the data-control manager", err);
        Ok(match protocol {
            Protocol::Ext => Manager::Ext(globals.bind(qh, 1..=1, ()).map_err(failed)?),
            // Version 2 added the primary selection, which is not used here,
            // so version 1 is just as good.
            Protocol::Wlr => Manager::Wlr(globals.bind(qh, 1..=2, ()).map_err(failed)?),
        })
    }

    fn data_device(&self, seat: &WlSeat, qh: &QueueHandle<State>) -> Device {
        match self {
            Manager::Ext(manager) => Device::Ext(manager.get_data_device(seat, qh, ())),
            Manager::Wlr(manager) => Device::Wlr(manager.get_data_device(seat, qh, ())),
        }
    }

    fn create_source(&self, qh: &QueueHandle<State>, payload: Arc<Payload>) -> Source {
        match self {
            Manager::Ext(manager) => Source::Ext(manager.create_data_source(qh, payload)),
            Manager::Wlr(manager) => Source::Wlr(manager.create_data_source(qh, payload)),
        }
    }

    fn destroy(&self) {
        either!(self, manager => manager.destroy())
    }
}

impl Device {
    fn set_selection(&self, source: Option<&Source>) {
        match (self, source) {
            (Device::Ext(device), Some(Source::Ext(source))) => device.set_selection(Some(source)),
            (Device::Ext(device), None) => device.set_selection(None),
            (Device::Wlr(device), Some(Source::Wlr(source))) => device.set_selection(Some(source)),
            (Device::Wlr(device), None) => device.set_selection(None),
            // Device and sources come from the same manager.
            _ => warn!("data source and data device belong to different protocols"),
        }
    }

    fn destroy(&self) {
        either!(self, device => device.destroy())
    }
}

impl Source {
    fn offer(&self, mime: &str) {
        either!(self, source => source.offer(mime.to_string()))
    }

    fn destroy(&self) {
        either!(self, source => source.destroy())
    }
}

/// MIME types of an offer, collected from its `offer` events.
#[derive(Default)]
struct OfferData {
    mimes: Mutex<Vec<String>>,
}

impl Offer {
    fn mimes(&self) -> Vec<String> {
        let data: Option<&OfferData> = either!(self, offer => offer.data());
        data.map(|data| lock(&data.mimes).clone())
            .unwrap_or_default()
    }

    fn receive(&self, mime: &str, fd: BorrowedFd<'_>) {
        either!(self, offer => offer.receive(mime.to_string(), fd))
    }

    fn destroy(&self) {
        either!(self, offer => offer.destroy())
    }
}

// ----------------------------------------------------------- event thread

type Reply = mpsc::SyncSender<Result<()>>;

enum Command {
    Offer(RemoteOffer, Reply),
    Withdraw(OfferId, Reply),
    Stop(Reply),
}

/// Purpose of a `wl_display.sync` request.
enum SyncKind {
    /// Only there to end the event thread's blocking read.
    Wake,
    /// Sent right after we cleared the selection ourselves: the `selection`
    /// event caused by that arrives before this callback is done.
    ClearBarrier,
}

/// Work for the reader thread.
enum Job {
    /// Another application set the selection.
    Read {
        offer: Offer,
        mimes: Vec<String>,
        generation: u64,
        /// False for the content found when the backend started: it is
        /// remembered for restoring, but it is not a new copy.
        report: bool,
    },
    /// Another application cleared the selection.
    Cleared { generation: u64 },
}

/// Our data source while it is the selection.
struct Current {
    source: Source,
    /// The remote offer it stands for; `None` for restored local content.
    offer: Option<OfferId>,
}

/// Everything the event thread owns; the target of all Wayland events.
struct State {
    shared: Arc<Shared>,
    qh: QueueHandle<State>,
    manager: Manager,
    /// `None` once the compositor declared the device finished.
    device: Option<Device>,
    current: Option<Current>,
    jobs: mpsc::Sender<Job>,
    commands: mpsc::Receiver<Command>,
    /// True while the events sent in response to creating the device arrive.
    initial: bool,
    /// Number of [`SyncKind::ClearBarrier`] callbacks still outstanding.
    pending_clears: u32,
    running: bool,
}

impl State {
    fn run_commands(&mut self) {
        while let Ok(command) = self.commands.try_recv() {
            match command {
                Command::Offer(offer, reply) => {
                    let _ = reply.send(self.offer(offer));
                }
                Command::Withdraw(id, reply) => {
                    let _ = reply.send(self.withdraw(id));
                }
                Command::Stop(reply) => {
                    self.shutdown();
                    let _ = reply.send(Ok(()));
                    return;
                }
            }
        }
    }

    /// Make `payload` the selection, replacing our previous source if any.
    fn set_source(&mut self, payload: Payload, offer: Option<OfferId>) -> Result<()> {
        let Some(device) = &self.device else {
            return Err(Error::InvalidState(
                "the compositor removed the seat's data device".into(),
            ));
        };
        let targets = payload.targets();
        let source = self.manager.create_source(&self.qh, Arc::new(payload));
        for target in targets.into_iter().chain([MIME_OWN_SOURCE]) {
            source.offer(target);
        }
        device.set_selection(Some(&source));
        // Only now: destroying the source that is the selection would clear
        // the clipboard for a moment.
        if let Some(previous) = self.current.replace(Current { source, offer }) {
            previous.source.destroy();
        }
        self.shared.flush()
    }

    fn offer(&mut self, offer: RemoteOffer) -> Result<()> {
        let Some(content) = RemoteContent::new(&offer) else {
            return Err(Error::InvalidInput(
                "the offer has no content type the Wayland clipboard can hold".into(),
            ));
        };
        debug!(
            "offering {:?} from {} ({} types)",
            offer.id,
            offer.from,
            offer.kinds.len()
        );
        self.set_source(Payload::Remote(content), Some(offer.id))
    }

    fn withdraw(&mut self, id: OfferId) -> Result<()> {
        if self.current.as_ref().and_then(|current| current.offer) != Some(id) {
            return Ok(());
        }
        let local = lock(&self.shared.last_local).clone();
        if !local.is_empty() {
            debug!(
                "{id:?} withdrawn; restoring the local content ({} types)",
                local.len()
            );
            return self.set_source(Payload::Local(local), None);
        }
        debug!("{id:?} withdrawn; nothing to restore, clearing the selection");
        let Some(device) = &self.device else {
            return Err(Error::InvalidState(
                "the compositor removed the seat's data device".into(),
            ));
        };
        device.set_selection(None);
        self.pending_clears += 1;
        self.shared
            .conn
            .display()
            .sync(&self.qh, SyncKind::ClearBarrier);
        if let Some(current) = self.current.take() {
            current.source.destroy();
        }
        self.shared.flush()
    }

    fn shutdown(&mut self) {
        self.running = false;
        if let Some(current) = self.current.take() {
            current.source.destroy();
        }
        if let Some(device) = self.device.take() {
            device.destroy();
        }
        self.manager.destroy();
        let _ = self.shared.flush();
    }

    /// The `selection` event: the clipboard has new content (or none).
    fn selection_changed(&mut self, offer: Option<Offer>) {
        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        let Some(offer) = offer else {
            if self.pending_clears > 0 || self.initial {
                return;
            }
            *lock(&self.shared.last_local) = Arc::default();
            let _ = self.jobs.send(Job::Cleared { generation });
            return;
        };
        let mimes = offer.mimes();
        if is_own_source(&mimes) {
            // The compositor announcing our own source back to us.
            offer.destroy();
            return;
        }
        // The content that was remembered is history from here on, even if
        // the new one turns out to be unreadable.
        *lock(&self.shared.last_local) = Arc::default();
        let job = Job::Read {
            offer,
            mimes,
            generation,
            report: !self.initial,
        };
        if let Err(mpsc::SendError(Job::Read { offer, .. })) = self.jobs.send(job) {
            offer.destroy();
        }
    }

    /// The `cancelled` event: our source is no longer the selection.
    fn source_cancelled(&mut self, source: Source) {
        if self
            .current
            .as_ref()
            .is_some_and(|current| current.source == source)
        {
            debug!("another application took the clipboard");
            self.current = None;
        }
        source.destroy();
    }

    /// The `send` event: somebody pastes from one of our sources.
    fn source_send(&mut self, payload: &Arc<Payload>, target: String, fd: OwnedFd) {
        if canonical_mime(&target).is_none() {
            // Our marker type or something we never offered: no data.
            return;
        }
        let (shared, payload) = (self.shared.clone(), payload.clone());
        let spawned = self
            .shared
            .helpers
            .spawn("freedrop-wayland-paste", move || {
                serve(&shared, &payload, &target, fd)
            });
        if !spawned {
            warn!("too many paste requests are stuck; refusing another one");
        }
    }

    fn device_finished(&mut self) {
        warn!("the compositor removed the seat; the clipboard is no longer shared");
        if let Some(device) = self.device.take() {
            device.destroy();
        }
    }
}

/// Answer one paste request. Runs on a helper thread: fetching may wait for
/// another device and the reader of `fd` may be slow.
fn serve(shared: &Shared, payload: &Payload, target: &str, fd: OwnedFd) {
    let Some(canonical) = canonical_mime(target) else {
        return;
    };
    let mut pipe = File::from(fd);
    let written = match payload {
        Payload::Local(items) => {
            let Some(item) = items.iter().find(|item| item.mime == canonical) else {
                return;
            };
            write_all_patiently(&mut pipe, &item.data, WRITE_STALL_TIMEOUT)
        }
        Payload::Remote(remote) => {
            let fetch = || {
                if shared.stopped() {
                    return Err(Error::Cancelled);
                }
                shared.host.fetch(&remote.id, canonical)
            };
            // Without data the pipe is simply closed: an empty paste.
            let Some(data) = remote.get(canonical, fetch) else {
                return;
            };
            write_all_patiently(&mut pipe, &data, WRITE_STALL_TIMEOUT)
        }
    };
    if let Err(err) = written {
        debug!("a paste of {target} was not read to the end: {err}");
    }
}

/// Ask the source behind `offer` for `mime` and read what it sends.
fn receive(
    shared: &Shared,
    offer: &Offer,
    mime: &str,
    limit: u64,
    cancelled: &dyn Fn() -> bool,
) -> ReadOutcome {
    let (reader, writer) = match io::pipe() {
        Ok(pipe) => pipe,
        Err(err) => {
            warn!("cannot create a pipe to read the selection: {err}");
            return ReadOutcome::Failed;
        }
    };
    offer.receive(mime, writer.as_fd());
    // The source must hold the only write end, or the data never ends.
    drop(writer);
    if shared.flush().is_err() {
        return ReadOutcome::Failed;
    }
    let timeouts = ReadTimeouts {
        idle: READ_IDLE_TIMEOUT,
        total: READ_TOTAL_TIMEOUT,
    };
    read_capped(reader, limit, timeouts, &shared.helpers, cancelled)
}

/// The reader thread: turns selections of other applications into
/// [`LocalChange`]s, in order, skipping those that are already outdated.
fn reader_thread(shared: Arc<Shared>, jobs: mpsc::Receiver<Job>) {
    for job in jobs {
        match job {
            Job::Read {
                offer,
                mimes,
                generation,
                report,
            } => {
                let stale = || shared.is_stale(generation);
                let change = if stale() {
                    None
                } else {
                    read_selection(&mimes, shared.host.max_bytes(), |mime, limit| {
                        receive(&shared, &offer, mime, limit, &stale)
                    })
                };
                offer.destroy();
                let _ = shared.flush();
                let Some(change) = change else { continue };
                let items = match &change {
                    LocalChange::Content(items) => items.clone(),
                    LocalChange::Skipped(_) => Vec::new(),
                };
                {
                    // Checked under the lock: the event thread bumps the
                    // generation before it resets the remembered content.
                    let mut last_local = lock(&shared.last_local);
                    if stale() {
                        continue;
                    }
                    *last_local = Arc::new(items);
                }
                // `LocalChange` shows types and sizes only.
                debug!(
                    "local selection with {} types: {change:?} (reported: {report})",
                    mimes.len()
                );
                if report {
                    shared.host.local_change(change);
                }
            }
            Job::Cleared { generation } => {
                if !shared.is_stale(generation) {
                    debug!("the selection was cleared");
                    shared
                        .host
                        .local_change(LocalChange::Skipped(SkipReason::Empty));
                }
            }
        }
    }
}

fn event_thread(mut queue: EventQueue<State>, mut state: State) {
    while state.running {
        state.run_commands();
        if !state.running {
            break;
        }
        // Flushes, then blocks until the compositor sends something. Other
        // threads end the wait with a `sync` request, see `Running::wake`.
        if let Err(err) = queue.blocking_dispatch(&mut state) {
            if !state.shared.stopped() {
                warn!("the Wayland connection failed; the clipboard is no longer shared: {err}");
            }
            break;
        }
    }
    state.shared.stopped.store(true, Ordering::SeqCst);
}

// --------------------------------------------------------------- dispatch

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        // The global list keeps itself up to date. A seat that goes away is
        // noticed through the data device's `finished` event.
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: wl_seat::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlCallback, SyncKind> for State {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        kind: &SyncKind,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let (wl_callback::Event::Done { .. }, SyncKind::ClearBarrier) = (event, kind) {
            state.pending_clears = state.pending_clears.saturating_sub(1);
        }
    }
}

/// The event handling of one data-control protocol, forwarded to the
/// protocol independent methods of [`State`].
macro_rules! data_control_dispatch {
    (
        $variant:ident,
        $manager:ty,
        $device:ty, $device_mod:ident,
        $offer:ty, $offer_mod:ident,
        $source:ty, $source_mod:ident $(,)?
    ) => {
        impl Dispatch<$manager, ()> for State {
            fn event(
                _: &mut Self,
                _: &$manager,
                _: <$manager as Proxy>::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<$device, ()> for State {
            fn event(
                state: &mut Self,
                _: &$device,
                event: $device_mod::Event,
                _: &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    // `DataOffer` needs no handling: the offer collects its
                    // types itself until an event below says what it is for.
                    $device_mod::Event::Selection { id } => state.selection_changed(id.map(Offer::$variant)),
                    $device_mod::Event::PrimarySelection { id: Some(offer) } => offer.destroy(),
                    $device_mod::Event::Finished => state.device_finished(),
                    _ => {}
                }
            }

            event_created_child!(State, $device, [
                $device_mod::EVT_DATA_OFFER_OPCODE => ($offer, OfferData::default()),
            ]);
        }

        impl Dispatch<$offer, OfferData> for State {
            fn event(
                _: &mut Self,
                _: &$offer,
                event: $offer_mod::Event,
                data: &OfferData,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let $offer_mod::Event::Offer { mime_type } = event {
                    lock(&data.mimes).push(mime_type);
                }
            }
        }

        impl Dispatch<$source, Arc<Payload>> for State {
            fn event(
                state: &mut Self,
                source: &$source,
                event: $source_mod::Event,
                payload: &Arc<Payload>,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    $source_mod::Event::Send { mime_type, fd } => state.source_send(payload, mime_type, fd),
                    $source_mod::Event::Cancelled => state.source_cancelled(Source::$variant(source.clone())),
                    _ => {}
                }
            }
        }
    };
}

data_control_dispatch!(
    Ext,
    ExtDataControlManagerV1,
    ExtDataControlDeviceV1,
    ext_data_control_device_v1,
    ExtDataControlOfferV1,
    ext_data_control_offer_v1,
    ExtDataControlSourceV1,
    ext_data_control_source_v1,
);
data_control_dispatch!(
    Wlr,
    ZwlrDataControlManagerV1,
    ZwlrDataControlDeviceV1,
    zwlr_data_control_device_v1,
    ZwlrDataControlOfferV1,
    zwlr_data_control_offer_v1,
    ZwlrDataControlSourceV1,
    zwlr_data_control_source_v1,
);

// ---------------------------------------------------------------- session

/// Where the compositor is.
enum Target {
    /// `WAYLAND_DISPLAY` / `WAYLAND_SOCKET`, like every Wayland client.
    Environment,
    Socket(PathBuf),
}

/// A connection that was checked to have what the backend needs.
struct Session {
    conn: Connection,
    globals: GlobalList,
    queue: EventQueue<State>,
    protocol: Protocol,
    seat: Global,
}

impl Session {
    fn connect(target: &Target) -> std::result::Result<Self, SetupError> {
        let conn = match target {
            Target::Environment => Connection::connect_to_env().map_err(|err| match err {
                ConnectError::NoCompositor => SetupError::Unsupported(
                    "no Wayland compositor is reachable (check WAYLAND_DISPLAY and XDG_RUNTIME_DIR)".into(),
                ),
                other => SetupError::Failed(format!("cannot connect to the Wayland compositor: {other}")),
            })?,
            Target::Socket(path) => {
                let stream = UnixStream::connect(path).map_err(|err| {
                    SetupError::Unsupported(format!(
                        "no Wayland compositor is reachable at {}: {err}",
                        path.display()
                    ))
                })?;
                Connection::from_socket(stream)
                    .map_err(|err| SetupError::Failed(format!("cannot connect to the Wayland compositor: {err}")))?
            }
        };
        let (globals, queue) = registry_queue_init::<State>(&conn).map_err(|err| {
            SetupError::Failed(format!(
                "cannot list what the Wayland compositor supports: {err}"
            ))
        })?;

        let list = globals.contents().clone_list();
        let has = |interface: &str| list.iter().any(|global| global.interface == interface);
        let protocol = if has(ExtDataControlManagerV1::interface().name) {
            Protocol::Ext
        } else if has(ZwlrDataControlManagerV1::interface().name) {
            Protocol::Wlr
        } else {
            return Err(SetupError::Unsupported(NO_DATA_CONTROL.into()));
        };
        // The first seat. Hardly any compositor has more than one.
        let seat = list
            .iter()
            .filter(|global| global.interface == WlSeat::interface().name)
            .min_by_key(|global| global.name)
            .cloned()
            .ok_or_else(|| {
                SetupError::Unsupported(
                    "the compositor has no seat (wl_seat), so there is no clipboard to share"
                        .into(),
                )
            })?;
        debug!(
            "Wayland clipboard through {protocol:?} data-control, seat {}",
            seat.name
        );
        Ok(Session {
            conn,
            globals,
            queue,
            protocol,
            seat,
        })
    }

    /// Create the data device and start the threads.
    fn run(self, host: Arc<dyn ClipboardHost>) -> Result<Running> {
        let Session {
            conn,
            globals,
            mut queue,
            protocol,
            seat,
        } = self;
        let qh = queue.handle();
        let manager = Manager::bind(protocol, &globals, &qh)?;
        // Version 1 of the seat is all a data device needs.
        let seat: WlSeat = globals.registry().bind(seat.name, 1, &qh, ());
        let device = manager.data_device(&seat, &qh);

        let shared = Arc::new(Shared {
            host,
            conn: conn.clone(),
            stopped: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            last_local: Mutex::default(),
            helpers: Helpers::new(MAX_HELPERS),
        });
        let (jobs, job_queue) = mpsc::channel();
        let (commands, command_queue) = mpsc::channel();
        let reader_shared = shared.clone();
        thread::Builder::new()
            .name("freedrop-wayland-reader".into())
            .spawn(move || reader_thread(reader_shared, job_queue))?;

        let mut state = State {
            shared: shared.clone(),
            qh: qh.clone(),
            manager,
            device: Some(device),
            current: None,
            jobs,
            commands: command_queue,
            initial: true,
            pending_clears: 0,
            running: true,
        };
        // The compositor answers a new data device with the selection that
        // is already there. It is read (to be restored later) but it is not
        // a copy the user just made; everything after this round trip is.
        queue
            .roundtrip(&mut state)
            .map_err(|err| backend_error("cannot set up the data device", err))?;
        state.initial = false;

        let thread = thread::Builder::new()
            .name("freedrop-wayland-clipboard".into())
            .spawn(move || event_thread(queue, state))?;
        Ok(Running {
            conn,
            qh,
            commands,
            shared,
            thread,
        })
    }
}

/// Handles to a started backend.
struct Running {
    conn: Connection,
    qh: QueueHandle<State>,
    commands: mpsc::Sender<Command>,
    shared: Arc<Shared>,
    thread: thread::JoinHandle<()>,
}

impl Running {
    /// End the event thread's blocking read: the compositor answers the
    /// `sync` request, and before waiting again the thread runs its commands.
    fn wake(&self) {
        self.conn.display().sync(&self.qh, SyncKind::Wake);
        let _ = self.conn.flush();
    }

    /// Have the event thread run a command and wait for its result.
    fn request(&self, command: impl FnOnce(Reply) -> Command) -> Result<()> {
        let (reply, result) = mpsc::sync_channel(1);
        self.commands
            .send(command(reply))
            .map_err(|_| not_running())?;
        self.wake();
        match result.recv_timeout(COMMAND_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(Error::Timeout),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(not_running()),
        }
    }
}

// ------------------------------------------------------------- public API

/// The Wayland clipboard through `ext-data-control-v1` or
/// `wlr-data-control-unstable-v1`.
pub struct WaylandClipboard {
    target: Target,
    /// The connection made by the constructor, used by the first `start`.
    session: Mutex<Option<Session>>,
    running: Mutex<Option<Running>>,
}

impl WaylandClipboard {
    /// Connect to the compositor named by `WAYLAND_DISPLAY`.
    ///
    /// Fails with [`SetupError::Unsupported`] if there is no compositor or if
    /// it has no data-control protocol (GNOME), with a text for the user.
    pub fn new() -> std::result::Result<Self, SetupError> {
        Self::connect(Target::Environment)
    }

    /// Like [`new`](Self::new), for the compositor listening on `socket`
    /// instead of the one from the environment.
    pub fn with_socket(socket: impl Into<PathBuf>) -> std::result::Result<Self, SetupError> {
        Self::connect(Target::Socket(socket.into()))
    }

    fn connect(target: Target) -> std::result::Result<Self, SetupError> {
        let session = Session::connect(&target)?;
        Ok(WaylandClipboard {
            target,
            session: Mutex::new(Some(session)),
            running: Mutex::new(None),
        })
    }

    fn request(&self, command: impl FnOnce(Reply) -> Command) -> Result<()> {
        match lock(&self.running).as_ref() {
            Some(running) => running.request(command),
            None => Err(not_running()),
        }
    }

    fn shut_down(&self) {
        let Some(running) = lock(&self.running).take() else {
            return;
        };
        // From here on nothing is reported or fetched any more.
        running.shared.stopped.store(true, Ordering::SeqCst);
        let stopped = match running.request(Command::Stop) {
            // The thread acknowledged, or it had ended before.
            Ok(()) | Err(Error::InvalidState(_)) => true,
            Err(_) => false,
        };
        if stopped {
            let _ = running.thread.join();
        } else {
            warn!("the Wayland clipboard thread does not answer; leaving it behind");
        }
    }
}

impl ClipboardBackend for WaylandClipboard {
    fn name(&self) -> &'static str {
        "wayland"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        let mut running = lock(&self.running);
        if running.is_some() {
            return Err(Error::InvalidState(
                "the Wayland clipboard is already running".into(),
            ));
        }
        // A restart after `stop` needs a new connection.
        let session = match lock(&self.session).take() {
            Some(session) => session,
            None => Session::connect(&self.target)
                .map_err(|err| backend_error("cannot restart", err))?,
        };
        *running = Some(session.run(host)?);
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        self.request(|reply| Command::Offer(offer, reply))
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        let id = *offer;
        self.request(|reply| Command::Withdraw(id, reply))
    }

    fn stop(&self) {
        self.shut_down();
    }
}

impl Drop for WaylandClipboard {
    fn drop(&mut self) {
        self.shut_down();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicU32;

    use freedrop_core::DeviceId;
    use freedrop_core::clipboard::OfferedKind;

    use super::*;

    fn strings(mimes: &[&str]) -> Vec<String> {
        mimes.iter().map(|mime| mime.to_string()).collect()
    }

    const QUICK: ReadTimeouts = ReadTimeouts {
        idle: Duration::from_millis(300),
        total: Duration::from_secs(5),
    };

    #[test]
    fn requested_targets_map_to_canonical_types() {
        for target in [
            "text/plain;charset=utf-8",
            "text/plain",
            "UTF8_STRING",
            "STRING",
            "TEXT",
        ] {
            assert_eq!(canonical_mime(target), Some(MIME_TEXT), "{target}");
        }
        assert_eq!(canonical_mime("image/png"), Some(MIME_PNG));
        for target in [
            MIME_OWN_SOURCE,
            MIME_PASSWORD_HINT,
            "text/html",
            "image/jpeg",
            "",
        ] {
            assert_eq!(canonical_mime(target), None, "{target}");
        }
    }

    #[test]
    fn sources_advertise_every_spelling_of_their_types() {
        assert_eq!(
            source_targets([MIME_TEXT]),
            [
                "text/plain;charset=utf-8",
                "text/plain",
                "UTF8_STRING",
                "STRING",
                "TEXT"
            ]
        );
        assert_eq!(source_targets([MIME_PNG]), ["image/png"]);
        assert_eq!(source_targets([MIME_PNG, MIME_TEXT, MIME_PNG]).len(), 6);
        assert!(source_targets(["text/html"]).is_empty());
        // Everything advertised is also served.
        for target in source_targets([MIME_TEXT, MIME_PNG]) {
            assert!(canonical_mime(target).is_some(), "{target}");
        }
    }

    #[test]
    fn text_type_preference() {
        let pick = |mimes: &[&str]| pick_text_mime(&strings(mimes)).map(str::to_string);
        assert_eq!(
            pick(&[
                "text/plain",
                "UTF8_STRING",
                "text/plain;charset=utf-8",
                "STRING"
            ])
            .as_deref(),
            Some("text/plain;charset=utf-8")
        );
        assert_eq!(
            pick(&["text/plain", "UTF8_STRING", "text/html"]).as_deref(),
            Some("UTF8_STRING")
        );
        assert_eq!(
            pick(&["text/html", "text/plain"]).as_deref(),
            Some("text/plain")
        );
        // Other spellings of the UTF-8 charset rank like the canonical one
        // and are requested exactly as offered.
        assert_eq!(
            pick(&["text/plain", "UTF8_STRING", "text/plain; charset=UTF-8"]).as_deref(),
            Some("text/plain; charset=UTF-8")
        );
        assert_eq!(
            pick(&["text/plain;charset=iso-8859-1", "text/html", "image/png"]),
            None
        );
        assert_eq!(pick(&[]), None);
    }

    #[test]
    fn plan_recognises_own_sources_and_hints() {
        let plan = ReadPlan::new(&strings(&[
            "image/png",
            "TEXT",
            "text/plain",
            MIME_PASSWORD_HINT,
        ]));
        assert_eq!(
            plan,
            ReadPlan {
                hint: true,
                text: Some("text/plain".into()),
                png: true,
            }
        );
        let mut ours = strings(&source_targets([MIME_TEXT]));
        ours.push(MIME_OWN_SOURCE.into());
        assert!(is_own_source(&ours));
        assert!(!is_own_source(&strings(&source_targets([
            MIME_TEXT, MIME_PNG
        ]))));
    }

    /// Runs `read_selection` over fixed answers and records what was asked.
    fn read_with(
        offered: &[&str],
        max_bytes: u64,
        answers: &[(&str, ReadOutcome)],
    ) -> (Option<LocalChange>, Vec<(String, u64)>) {
        let mut asked = Vec::new();
        let change = read_selection(&strings(offered), max_bytes, |mime, limit| {
            asked.push((mime.to_string(), limit));
            match answers.iter().find(|(known, _)| *known == mime) {
                Some((_, ReadOutcome::Data(data))) if data.len() as u64 > limit => {
                    ReadOutcome::TooLarge
                }
                Some((_, ReadOutcome::Data(data))) => ReadOutcome::Data(data.clone()),
                Some((_, ReadOutcome::TooLarge)) => ReadOutcome::TooLarge,
                Some((_, ReadOutcome::TimedOut)) => ReadOutcome::TimedOut,
                Some((_, ReadOutcome::Superseded)) => ReadOutcome::Superseded,
                Some((_, ReadOutcome::Failed)) | None => ReadOutcome::Failed,
            }
        });
        (change, asked)
    }

    fn data(bytes: &[u8]) -> ReadOutcome {
        ReadOutcome::Data(bytes.to_vec())
    }

    #[test]
    fn text_and_image_are_read_in_canonical_form() {
        let (change, asked) = read_with(
            &["text/html", "UTF8_STRING", "image/png", "text/plain"],
            100,
            &[
                ("UTF8_STRING", data(b"hello")),
                ("image/png", data(b"\x89PNG")),
            ],
        );
        assert_eq!(
            change,
            Some(LocalChange::Content(vec![
                ClipboardItem::text("hello"),
                ClipboardItem::png(b"\x89PNG".to_vec())
            ]))
        );
        // The image may only use what the text left over.
        assert_eq!(
            asked,
            [
                ("UTF8_STRING".to_string(), 100),
                ("image/png".to_string(), 95)
            ]
        );
    }

    #[test]
    fn secret_selections_are_not_read() {
        let offered = ["text/plain;charset=utf-8", MIME_PASSWORD_HINT, "image/png"];
        let (change, asked) = read_with(&offered, 100, &[(MIME_PASSWORD_HINT, data(b"secret"))]);
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::Sensitive)));
        assert_eq!(
            asked,
            [(MIME_PASSWORD_HINT.to_string(), PASSWORD_HINT_LIMIT)]
        );

        // A hint that cannot be read counts as secret, too.
        let (change, asked) = read_with(
            &offered,
            100,
            &[(MIME_PASSWORD_HINT, ReadOutcome::TimedOut)],
        );
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::Sensitive)));
        assert_eq!(asked.len(), 1);

        // Any other value does not.
        let (change, asked) = read_with(
            &offered,
            100,
            &[
                (MIME_PASSWORD_HINT, data(b"public")),
                ("text/plain;charset=utf-8", data(b"hi")),
                ("image/png", data(b"")),
            ],
        );
        assert_eq!(
            change,
            Some(LocalChange::Content(vec![ClipboardItem::text("hi")]))
        );
        assert_eq!(asked.len(), 3);
        assert!(is_secret_hint(b"secret\n"));
        assert!(!is_secret_hint(b"secretive"));
    }

    #[test]
    fn size_cap_covers_all_types_together() {
        let offered = ["text/plain", "image/png"];
        let both = [
            ("text/plain", data(&[b'a'; 60])),
            ("image/png", data(&[1; 40])),
        ];
        assert!(
            matches!(read_with(&offered, 100, &both).0, Some(LocalChange::Content(items)) if items.len() == 2)
        );
        assert_eq!(
            read_with(&offered, 99, &both).0,
            Some(LocalChange::Skipped(SkipReason::TooLarge))
        );
        // Too much text: the image is not even asked for.
        let (change, asked) = read_with(&offered, 59, &both);
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::TooLarge)));
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn unusable_empty_and_failed_selections() {
        let (change, asked) = read_with(&["text/html", "image/jpeg"], 100, &[]);
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::Unsupported)));
        assert!(asked.is_empty());

        let (change, _) = read_with(&["text/plain"], 100, &[("text/plain", data(b""))]);
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::Empty)));

        let (change, _) = read_with(
            &["text/plain"],
            100,
            &[("text/plain", ReadOutcome::TimedOut)],
        );
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::Unsupported)));

        // One representation failing does not take the other one down.
        let (change, _) = read_with(
            &["text/plain", "image/png"],
            100,
            &[
                ("text/plain", ReadOutcome::Failed),
                ("image/png", data(b"png")),
            ],
        );
        assert_eq!(
            change,
            Some(LocalChange::Content(vec![ClipboardItem::png(
                b"png".to_vec()
            )]))
        );
    }

    #[test]
    fn superseded_reads_report_nothing() {
        let (change, _) = read_with(
            &["text/plain"],
            100,
            &[("text/plain", ReadOutcome::Superseded)],
        );
        assert_eq!(change, None);
        let (change, _) = read_with(
            &["text/plain", MIME_PASSWORD_HINT],
            100,
            &[(MIME_PASSWORD_HINT, ReadOutcome::Superseded)],
        );
        assert_eq!(change, None);
    }

    #[test]
    fn text_is_made_valid_utf8() {
        assert_eq!(into_utf8("grüße".as_bytes().to_vec()), "grüße".as_bytes());
        // Latin-1 bytes are replaced, not passed on.
        let converted = into_utf8(b"gr\xfc\xdfe".to_vec());
        assert_eq!(String::from_utf8(converted).unwrap(), "gr\u{fffd}\u{fffd}e");
        // Replacement characters are longer than what they replace.
        let (change, _) = read_with(&["text/plain"], 4, &[("text/plain", data(b"\xff\xff\xff"))]);
        assert_eq!(change, Some(LocalChange::Skipped(SkipReason::TooLarge)));
    }

    #[test]
    fn pipes_are_read_up_to_the_limit() {
        let helpers = Helpers::new(4);
        let never = || false;

        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(b"hello world").unwrap();
        drop(writer);
        assert_eq!(
            read_capped(reader, 11, QUICK, &helpers, &never),
            ReadOutcome::Data(b"hello world".to_vec())
        );

        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(b"hello world").unwrap();
        drop(writer);
        assert_eq!(
            read_capped(reader, 10, QUICK, &helpers, &never),
            ReadOutcome::TooLarge
        );

        // Much more than the limit, from a writer that would go on forever:
        // reading stops and the writer sees a closed pipe.
        let (reader, mut writer) = io::pipe().unwrap();
        let source = thread::spawn(move || {
            let block = [7u8; 4096];
            let mut written = 0u64;
            while writer.write_all(&block).is_ok() {
                written += block.len() as u64;
            }
            written
        });
        assert_eq!(
            read_capped(reader, 100_000, QUICK, &helpers, &never),
            ReadOutcome::TooLarge
        );
        let written = source.join().unwrap();
        assert!(written < 10_000_000, "the source wrote {written} bytes");
    }

    #[test]
    fn stuck_sources_time_out() {
        let helpers = Helpers::new(4);
        let (reader, mut writer) = io::pipe().unwrap();
        writer.write_all(b"partial").unwrap();
        let started = Instant::now();
        // The write end stays open: no end of data.
        assert_eq!(
            read_capped(reader, 100, QUICK, &helpers, &|| false),
            ReadOutcome::TimedOut
        );
        assert!(started.elapsed() >= QUICK.idle);
        assert!(started.elapsed() < Duration::from_secs(3));
        // The pump thread ends as soon as the source lets go.
        drop(writer);
        let deadline = Instant::now() + Duration::from_secs(5);
        while helpers.live.load(Ordering::SeqCst) != 0 {
            assert!(Instant::now() < deadline, "the pipe thread is still there");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn reads_stop_when_superseded() {
        let helpers = Helpers::new(4);
        let (reader, writer) = io::pipe().unwrap();
        let started = Instant::now();
        let cancelled = move || started.elapsed() > Duration::from_millis(100);
        let slow = ReadTimeouts {
            idle: Duration::from_secs(30),
            total: Duration::from_secs(30),
        };
        assert_eq!(
            read_capped(reader, 100, slow, &helpers, &cancelled),
            ReadOutcome::Superseded
        );
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(writer);
    }

    #[test]
    fn helper_budget_is_enforced() {
        let helpers = Helpers::new(2);
        let (release, wait) = mpsc::channel::<()>();
        let wait = Arc::new(Mutex::new(wait));
        for _ in 0..2 {
            let wait = wait.clone();
            assert!(helpers.spawn("test", move || {
                let _ = lock(&wait).recv_timeout(Duration::from_secs(10));
            }));
        }
        // A third one is refused, and what it owns is dropped.
        let (reader, writer) = io::pipe().unwrap();
        assert!(!helpers.spawn("test", move || drop(writer)));
        let mut rest = Vec::new();
        assert_eq!(
            File::from(OwnedFd::from(reader))
                .read_to_end(&mut rest)
                .unwrap(),
            0
        );
        // So is a read that needs a helper.
        let (reader, _writer) = io::pipe().unwrap();
        assert_eq!(
            read_capped(reader, 10, QUICK, &helpers, &|| false),
            ReadOutcome::Failed
        );

        drop(release);
        let deadline = Instant::now() + Duration::from_secs(5);
        while helpers.live.load(Ordering::SeqCst) != 0 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(helpers.spawn("test", || {}));
    }

    /// Accepts three bytes at a time and is "full" in between.
    struct Reluctant {
        written: Vec<u8>,
        full: bool,
        never_ready: bool,
    }

    impl Write for Reluctant {
        fn write(&mut self, data: &[u8]) -> io::Result<usize> {
            self.full = !self.full;
            if self.full || self.never_ready {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            let n = data.len().min(3);
            self.written.extend_from_slice(&data[..n]);
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn writes_survive_a_non_blocking_pipe() {
        let mut writer = Reluctant {
            written: Vec::new(),
            full: false,
            never_ready: false,
        };
        write_all_patiently(&mut writer, b"0123456789", Duration::from_secs(5)).unwrap();
        assert_eq!(writer.written, b"0123456789");

        writer.never_ready = true;
        let err = write_all_patiently(&mut writer, b"more", Duration::from_millis(50)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    fn remote_offer(mimes: &[&str]) -> RemoteOffer {
        RemoteOffer {
            id: OfferId([7; 16]),
            from: DeviceId::from_public_key(&[1; 32]),
            kinds: mimes
                .iter()
                .map(|mime| OfferedKind {
                    mime: mime.to_string(),
                    size: 3,
                })
                .collect(),
        }
    }

    #[test]
    fn remote_content_only_covers_supported_types() {
        assert!(RemoteContent::new(&remote_offer(&["text/html"])).is_none());
        let content = RemoteContent::new(&remote_offer(&[MIME_PNG, "text/html"])).unwrap();
        assert_eq!(Payload::Remote(content).targets(), ["image/png"]);
        let content = RemoteContent::new(&remote_offer(&[MIME_TEXT])).unwrap();
        // A type that was not offered is not fetched.
        assert!(content.get(MIME_PNG, || panic!("must not fetch")).is_none());
        let local = Payload::Local(Arc::new(vec![
            ClipboardItem::text("a"),
            ClipboardItem::png(vec![1]),
        ]));
        assert_eq!(local.targets().len(), 6);
    }

    #[test]
    fn remote_content_is_fetched_once() {
        let content = Arc::new(RemoteContent::new(&remote_offer(&[MIME_TEXT, MIME_PNG])).unwrap());
        let fetches = Arc::new(AtomicU32::new(0));
        let pasting: Vec<_> = (0..4)
            .map(|_| {
                let (content, fetches) = (content.clone(), fetches.clone());
                thread::spawn(move || {
                    content.get(MIME_TEXT, || {
                        fetches.fetch_add(1, Ordering::SeqCst);
                        thread::sleep(Duration::from_millis(100));
                        Ok(b"abc".to_vec())
                    })
                })
            })
            .collect();
        for paste in pasting {
            assert_eq!(*paste.join().unwrap().unwrap(), b"abc");
        }
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        // The other type has its own cache entry.
        assert_eq!(*content.get(MIME_PNG, || Ok(vec![1, 2])).unwrap(), [1, 2]);
        assert_eq!(*content.get(MIME_PNG, || panic!("cached")).unwrap(), [1, 2]);
    }

    #[test]
    fn failed_fetches_are_shared_but_not_cached() {
        let content = Arc::new(RemoteContent::new(&remote_offer(&[MIME_TEXT])).unwrap());
        let fetches = Arc::new(AtomicU32::new(0));
        let (entered, has_entered) = mpsc::channel();
        let first = {
            let (content, fetches) = (content.clone(), fetches.clone());
            thread::spawn(move || {
                content.get(MIME_TEXT, || {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    entered.send(()).unwrap();
                    thread::sleep(Duration::from_millis(200));
                    Err(Error::Timeout)
                })
            })
        };
        has_entered.recv().unwrap();
        // Asked while the first fetch is under way: shares its failure.
        let second = {
            let (content, fetches) = (content.clone(), fetches.clone());
            thread::spawn(move || {
                content.get(MIME_TEXT, || {
                    fetches.fetch_add(1, Ordering::SeqCst);
                    Ok(b"late".to_vec())
                })
            })
        };
        assert!(first.join().unwrap().is_none());
        assert!(second.join().unwrap().is_none());
        assert_eq!(fetches.load(Ordering::SeqCst), 1);
        // A later paste tries again.
        assert_eq!(
            *content.get(MIME_TEXT, || Ok(b"now".to_vec())).unwrap(),
            b"now"
        );
    }
}
