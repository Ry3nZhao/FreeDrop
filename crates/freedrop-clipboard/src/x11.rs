//! The X11 `CLIPBOARD` selection.
//!
//! X11 has no clipboard that stores anything: an application "copies" by
//! becoming the *owner* of the `CLIPBOARD` selection and "pasting" means
//! asking that owner to convert the selection to some target (ICCCM section
//! 2). This maps directly onto FreeDrop's shared clipboard:
//!
//! * **Local copies** are noticed through XFIXES selection-owner
//!   notifications. The new owner is asked for `TARGETS`, the password
//!   manager hint and then for text and image data, including incremental
//!   (`INCR`) transfers, never reading more than the host's size limit.
//!   Owners may take the selection several times in a row for one copy and
//!   answer nonsense in between (the WSLg clipboard bridge does), so reading
//!   starts only once the owner has been quiet for a moment, and a read that
//!   yields nothing usable is repeated before it is believed.
//! * **Remote offers** make this backend the owner, without any data. Only
//!   when another application actually requests a data target is the content
//!   fetched from the other device (on a helper thread, so the event loop
//!   stays responsive) and cached for further pastes.
//! * **Withdrawing** an offer puts the content the user copied last on this
//!   machine back, served from memory. The original owner cannot be
//!   reinstated: it lost the selection for good when the offer was placed.
//!
//! One thread owns the event loop. `offer`, `withdraw` and `stop` hand it a
//! command through a channel and wake it with a `ClientMessage` sent over the
//! same (thread safe) connection.
//!
//! An offer that arrives while a local copy is still being read waits for
//! that read (briefly), so that there is something to restore later; the
//! local copy lost the race and is not announced.
//!
//! Limitations: only `CLIPBOARD` is handled (not `PRIMARY`) and `MULTIPLE`
//! requests are refused. Where another client mirrors the clipboard (a
//! clipboard manager, or the bridge to Windows under WSLg) and asks for
//! content as soon as it is offered, that is indistinguishable from a paste:
//! remote content is then fetched right away.

use std::collections::{HashMap, VecDeque};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    RemoteOffer, SkipReason,
};
use freedrop_core::{Error, Result};
use tracing::{debug, warn};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::{ConnectionError, ReplyError, ReplyOrIdError};
use x11rb::protocol::Event;
use x11rb::protocol::xfixes::{self, ConnectionExt as _, SelectionEvent, SelectionEventMask};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _,
    CreateWindowAux, EventMask, PropMode, Property, PropertyNotifyEvent, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, Timestamp, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, NONE};

use crate::SetupError;

/// How long a selection owner may take to answer one conversion request.
const CONVERT_TIMEOUT: Duration = Duration::from_secs(4);
/// How long the other side of an incremental transfer may stay silent.
const INCR_TIMEOUT: Duration = Duration::from_secs(10);
/// How long `offer`/`withdraw`/`stop` wait for the event thread.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);
/// How long an offer waits for a local copy that is being read.
const OFFER_GRACE: Duration = Duration::from_secs(1);
/// How long the selection must have kept its owner before it is read.
const SETTLE: Duration = Duration::from_millis(60);
/// Pauses before reading again when an owner had nothing usable.
const RETRY_AFTER: [Duration; 2] = [Duration::from_millis(100), Duration::from_millis(300)];
/// Largest property value written with a single request; anything bigger is
/// transferred incrementally.
const MAX_CHUNK: usize = 256 * 1024;
/// Upper bound for the `TARGETS` list and the password manager hint.
const META_LIMIT: u64 = 64 * 1024;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
/// Predefined atom `STRING` (ISO 8859-1 text).
const STRING: Atom = 31;

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        TIMESTAMP,
        INCR,
        UTF8_STRING,
        TEXT,
        TEXT_UTF8: b"text/plain;charset=utf-8",
        TEXT_PLAIN: b"text/plain",
        IMAGE_PNG: b"image/png",
        PASSWORD_HINT: b"x-kde-passwordManagerHint",
        FREEDROP_CLOCK,
        FREEDROP_WAKE,
    }
}

// ---------------------------------------------------------------- errors

/// Something went wrong while talking to the X server.
#[derive(Debug)]
enum Fail {
    /// The connection is gone; the event thread ends.
    Connection(String),
    /// A single request failed; everything else carries on.
    Request(String),
}

impl Fail {
    fn into_error(self) -> Error {
        match self {
            Fail::Connection(text) => {
                Error::InvalidState(format!("the connection to the X server failed: {text}"))
            }
            Fail::Request(text) => Error::InvalidState(format!("X11 clipboard: {text}")),
        }
    }
}

impl From<ConnectionError> for Fail {
    fn from(err: ConnectionError) -> Self {
        Fail::Connection(err.to_string())
    }
}

impl From<ReplyError> for Fail {
    fn from(err: ReplyError) -> Self {
        match err {
            ReplyError::ConnectionError(err) => err.into(),
            ReplyError::X11Error(err) => {
                Fail::Request(format!("the X server answered with {:?}", err.error_kind))
            }
        }
    }
}

impl From<ReplyOrIdError> for Fail {
    fn from(err: ReplyOrIdError) -> Self {
        match err {
            ReplyOrIdError::ConnectionError(err) => err.into(),
            ReplyOrIdError::X11Error(err) => ReplyError::X11Error(err).into(),
            ReplyOrIdError::IdsExhausted => Fail::Request("the X server ran out of ids".into()),
        }
    }
}

type Outcome<T = ()> = std::result::Result<T, Fail>;

// ---------------------------------------------------------------- shared

/// What the event thread and the calling threads have in common.
struct Shared {
    conn: RustConnection,
    root: Window,
    /// Unmapped helper window: selection owner and target of wake-ups.
    window: Window,
    atoms: Atoms,
    /// Largest property value written with one request.
    chunk: usize,
}

impl Shared {
    /// Make the event thread look at its command queue.
    fn wake(&self) -> std::result::Result<(), ConnectionError> {
        let event = ClientMessageEvent::new(32, self.window, self.atoms.FREEDROP_WAKE, [0u32; 5]);
        self.conn
            .send_event(false, self.window, EventMask::NO_EVENT, event)?;
        self.conn.flush()
    }

    fn new_window(&self) -> Outcome<Window> {
        let window = self.conn.generate_id()?;
        self.conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            self.root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_OUTPUT,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )?;
        Ok(window)
    }
}

enum Command {
    Offer(RemoteOffer, Sender<Result<()>>),
    Withdraw(OfferId, Sender<Result<()>>),
    /// A fetch thread is done.
    Fetched {
        offer: OfferId,
        mime: &'static str,
        result: Result<Vec<u8>>,
    },
    Stop(Sender<()>),
}

struct Running {
    commands: Sender<Command>,
    thread: JoinHandle<()>,
}

/// The X11 `CLIPBOARD` selection.
pub struct X11Clipboard {
    shared: Arc<Shared>,
    running: Mutex<Option<Running>>,
}

fn setup_failed(err: impl std::fmt::Display) -> SetupError {
    SetupError::Failed(format!("X11: {err}"))
}

impl X11Clipboard {
    /// Connect to the X server named by `DISPLAY`.
    pub fn new() -> std::result::Result<Self, SetupError> {
        let display = std::env::var("DISPLAY").unwrap_or_default();
        if display.is_empty() {
            return Err(SetupError::Unsupported(
                "DISPLAY is not set, so there is no X server to talk to".into(),
            ));
        }
        let (conn, screen) = RustConnection::connect(None).map_err(|err| {
            SetupError::Unsupported(format!("cannot connect to the X server {display}: {err}"))
        })?;
        if conn
            .extension_information(xfixes::X11_EXTENSION_NAME)
            .map_err(setup_failed)?
            .is_none()
        {
            return Err(SetupError::Unsupported(format!(
                "the X server {display} lacks the XFIXES extension needed to watch the clipboard"
            )));
        }
        // The server only sends the events of the version negotiated here;
        // selection notifications exist since version 1.
        conn.xfixes_query_version(5, 0)
            .map_err(setup_failed)?
            .reply()
            .map_err(setup_failed)?;
        let atoms = Atoms::new(&conn)
            .map_err(setup_failed)?
            .reply()
            .map_err(setup_failed)?;
        let root = conn
            .setup()
            .roots
            .get(screen)
            .ok_or_else(|| setup_failed("the X server reported no screen"))?
            .root;
        let chunk = (conn.maximum_request_bytes() / 2).clamp(4096, MAX_CHUNK);
        let mut shared = Shared {
            conn,
            root,
            window: NONE,
            atoms,
            chunk,
        };
        shared.window = shared
            .new_window()
            .map_err(|err| setup_failed(err.into_error()))?;
        shared
            .conn
            .change_property8(
                PropMode::REPLACE,
                shared.window,
                AtomEnum::WM_NAME,
                AtomEnum::STRING,
                b"FreeDrop clipboard",
            )
            .map_err(setup_failed)?
            .check()
            .map_err(setup_failed)?;
        Ok(X11Clipboard {
            shared: Arc::new(shared),
            running: Mutex::new(None),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Running>> {
        self.running.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Run a command on the event thread and wait for its result.
    fn call(&self, command: impl FnOnce(Sender<Result<()>>) -> Command) -> Result<()> {
        let commands = self
            .lock()
            .as_ref()
            .map(|running| running.commands.clone())
            .ok_or_else(|| Error::InvalidState("the X11 clipboard is not running".into()))?;
        let ended = || Error::InvalidState("the X11 clipboard thread has ended".into());
        let (reply, result) = mpsc::channel();
        commands.send(command(reply)).map_err(|_| ended())?;
        self.shared
            .wake()
            .map_err(|err| Fail::from(err).into_error())?;
        match result.recv_timeout(COMMAND_TIMEOUT) {
            Ok(result) => result,
            Err(RecvTimeoutError::Timeout) => Err(Error::Timeout),
            Err(RecvTimeoutError::Disconnected) => Err(ended()),
        }
    }
}

impl ClipboardBackend for X11Clipboard {
    fn name(&self) -> &'static str {
        "x11"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        let mut running = self.lock();
        if running
            .as_ref()
            .is_some_and(|running| !running.thread.is_finished())
        {
            return Err(Error::InvalidState(
                "the X11 clipboard is already running".into(),
            ));
        }
        let shared = &self.shared;
        let watch = || -> Outcome {
            // Whatever is still queued from an earlier run is old news.
            while shared.conn.poll_for_event()?.is_some() {}
            // Selected before `start` returns, so that a copy made right
            // afterwards is seen.
            shared
                .conn
                .xfixes_select_selection_input(
                    shared.window,
                    shared.atoms.CLIPBOARD,
                    SelectionEventMask::SET_SELECTION_OWNER
                        | SelectionEventMask::SELECTION_WINDOW_DESTROY
                        | SelectionEventMask::SELECTION_CLIENT_CLOSE,
                )?
                .check()?;
            Ok(())
        };
        watch().map_err(Fail::into_error)?;
        let (commands, receiver) = mpsc::channel();
        let worker = Worker {
            shared: shared.clone(),
            host,
            commands: receiver,
            sender: commands.clone(),
            backlog: VecDeque::new(),
            owned: None,
            local: Vec::new(),
            read: None,
            pending: None,
            deferred: None,
            waiting: HashMap::new(),
            outgoing: Vec::new(),
            released_at: None,
            noticed: None,
        };
        let thread = std::thread::Builder::new()
            .name("freedrop-x11-clipboard".into())
            .spawn(move || worker.run())?;
        *running = Some(Running { commands, thread });
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        self.call(|reply| Command::Offer(offer, reply))
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        self.call(|reply| Command::Withdraw(*offer, reply))
    }

    fn stop(&self) {
        let Some(running) = self.lock().take() else {
            return;
        };
        let (reply, done) = mpsc::channel();
        if running.commands.send(Command::Stop(reply)).is_ok() {
            // If the wake-up cannot be sent the connection is broken, which
            // ends the thread as well.
            let _ = self.shared.wake();
            if let Err(RecvTimeoutError::Timeout) = done.recv_timeout(COMMAND_TIMEOUT) {
                warn!("the X11 clipboard thread did not stop in time");
                return;
            }
        }
        let _ = running.thread.join();
    }
}

impl Drop for X11Clipboard {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------- worker

/// One representation of the content copied last on this machine.
struct Stored {
    mime: &'static str,
    data: Arc<Vec<u8>>,
}

/// We own the selection.
struct Owned {
    /// Server time at which ownership was taken.
    time: Timestamp,
    source: Source,
}

impl Owned {
    /// The selection serves the restored local content.
    fn is_local(&self) -> bool {
        matches!(self.source, Source::Local)
    }
}

enum Source {
    /// Content of another device, fetched when it is pasted.
    Remote {
        offer: RemoteOffer,
        cache: HashMap<&'static str, Arc<Vec<u8>>>,
    },
    /// The restored local content (`Worker::local`).
    Local,
}

/// An offer waiting for the running read to finish. While there is one,
/// nothing is reported to the host: the offer is newer than any copy made
/// before it is placed, and the host has moved on to it already.
struct Deferred {
    offer: RemoteOffer,
    reply: Sender<Result<()>>,
    deadline: Instant,
}

/// A conversion request of another client that still needs an answer.
#[derive(Clone, Copy)]
struct Request {
    requestor: Window,
    selection: Atom,
    target: Atom,
    property: Atom,
    time: Timestamp,
}

/// An incremental transfer to a requestor.
struct Outgoing {
    requestor: Window,
    property: Atom,
    type_: Atom,
    data: Arc<Vec<u8>>,
    offset: usize,
    deadline: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Targets,
    Hint,
    Text,
    Png,
}

/// Reading what another client copied. Conversions run one after another;
/// each uses its target atom as the name of the property on `window`.
struct Read {
    /// Requestor window of this read alone, so that late answers to an
    /// abandoned read can never be mistaken for current ones.
    window: Window,
    /// The client that copied; answers of anybody else are not wanted.
    owner: Window,
    /// False for the silent look at the clipboard when starting.
    report: bool,
    /// How many reads of this copy came before this one.
    attempt: usize,
    time: Timestamp,
    /// Size limit for all data together.
    budget: u64,
    queue: VecDeque<(Kind, Atom)>,
    current: Option<(Kind, Atom)>,
    /// Set while the current conversion arrives incrementally.
    incr: Option<Incoming>,
    items: Vec<Stored>,
    /// The owner offers text or an image.
    usable: bool,
    /// The owner answered with nothing.
    saw_empty: bool,
    /// The owner let a request go unanswered.
    timed_out: bool,
    deadline: Instant,
}

/// A read that is due: the selection changed hands and is given time to
/// settle, or the last read found nothing usable and is repeated.
struct Pending {
    due: Instant,
    report: bool,
    attempt: usize,
    time: Timestamp,
}

struct Incoming {
    type_: Atom,
    format: u8,
    data: Vec<u8>,
}

impl Read {
    fn used(&self) -> u64 {
        self.items.iter().map(|item| item.data.len() as u64).sum()
    }

    /// How many bytes the answer to a conversion of `kind` may have.
    fn limit(&self, kind: Kind) -> u64 {
        match kind {
            Kind::Targets | Kind::Hint => META_LIMIT,
            Kind::Text | Kind::Png => self.budget.saturating_sub(self.used()),
        }
    }
}

/// `long-length` of a `GetProperty` that reads up to `limit` bytes and still
/// shows (through `bytes-after` or its length) when there is more.
fn words(limit: u64) -> u32 {
    u32::try_from(limit / 4 + 1).unwrap_or(u32::MAX)
}

/// The offer has something this backend can put on the clipboard.
fn pasteable(offer: &RemoteOffer) -> bool {
    offer
        .kinds
        .iter()
        .any(|kind| kind.mime == MIME_TEXT || kind.mime == MIME_PNG)
}

fn latin1_to_utf8(data: &[u8]) -> Vec<u8> {
    data.iter()
        .map(|&byte| char::from(byte))
        .collect::<String>()
        .into_bytes()
}

fn utf8_to_latin1(data: &[u8]) -> Vec<u8> {
    String::from_utf8_lossy(data)
        .chars()
        .map(|c| u8::try_from(u32::from(c)).unwrap_or(b'?'))
        .collect()
}

struct Worker {
    shared: Arc<Shared>,
    host: Arc<dyn ClipboardHost>,
    commands: Receiver<Command>,
    /// Handed to the fetch threads.
    sender: Sender<Command>,
    /// Events that arrived while waiting for a specific one.
    backlog: VecDeque<Event>,
    owned: Option<Owned>,
    /// What the user copied last on this machine.
    local: Vec<Stored>,
    read: Option<Read>,
    pending: Option<Pending>,
    deferred: Option<Deferred>,
    /// Requests waiting for a fetch, per offer and type.
    waiting: HashMap<(OfferId, &'static str), Vec<Request>>,
    outgoing: Vec<Outgoing>,
    /// Timestamp of our last voluntary release of the selection; the owner
    /// notification carrying it is our own doing.
    released_at: Option<Timestamp>,
    /// Owner and selection timestamp of the last notification about a copy
    /// by another client that was acted on.
    noticed: Option<(Window, Timestamp)>,
}

impl Worker {
    fn run(mut self) {
        match self.event_loop() {
            Ok(()) => debug!("X11 clipboard stopped"),
            Err(Fail::Connection(text)) | Err(Fail::Request(text)) => {
                warn!("the X11 clipboard stopped working: {text}");
                self.shutdown();
            }
        }
    }

    fn event_loop(&mut self) -> Outcome {
        self.tolerate(Self::look_at_current_content)?;
        // Number of polls without an event while a deadline is pending.
        let mut idle = 0u32;
        loop {
            loop {
                match self.commands.try_recv() {
                    Ok(Command::Stop(done)) => {
                        self.shutdown();
                        let _ = done.send(());
                        return Ok(());
                    }
                    Ok(command) => self.command(command)?,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return Ok(()),
                }
            }
            self.place_deferred()?;
            let event = match self.backlog.pop_front() {
                Some(event) => Some(event),
                None => self.shared.conn.poll_for_event()?,
            };
            if let Some(event) = event {
                idle = 0;
                self.tolerate(|worker| worker.event(event))?;
                continue;
            }
            self.shared.conn.flush()?;
            match self.next_deadline() {
                // Nothing is pending: sleep until the server (or a wake-up
                // from another thread) has something.
                None => {
                    let event = self.shared.conn.wait_for_event()?;
                    idle = 0;
                    self.tolerate(|worker| worker.event(event))?;
                }
                Some(deadline) => {
                    let now = Instant::now();
                    if deadline <= now {
                        idle = 0;
                        self.tolerate(|worker| worker.expire(now))?;
                    } else {
                        // The connection cannot wait with a timeout, so poll
                        // with a pause that grows while nothing happens.
                        let pause = Duration::from_micros(u64::from(idle.min(50)) * 200);
                        std::thread::sleep(pause.min(deadline - now));
                        idle += 1;
                    }
                }
            }
        }
    }

    /// Run `action`; only a lost connection is fatal.
    fn tolerate(&mut self, action: impl FnOnce(&mut Self) -> Outcome) -> Outcome {
        match action(self) {
            Err(Fail::Request(text)) => {
                debug!("X11 clipboard: {text}");
                Ok(())
            }
            other => other,
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        let read = self
            .read
            .as_ref()
            .filter(|read| read.current.is_some())
            .map(|read| read.deadline);
        let pending = self.pending.as_ref().map(|pending| pending.due);
        let deferred = self.deferred.as_ref().map(|deferred| deferred.deadline);
        self.outgoing
            .iter()
            .map(|transfer| transfer.deadline)
            .chain(read)
            .chain(pending)
            .chain(deferred)
            .min()
    }

    fn expire(&mut self, now: Instant) -> Outcome {
        if self
            .read
            .as_ref()
            .is_some_and(|read| read.current.is_some() && read.deadline <= now)
        {
            debug!("the clipboard owner did not answer in time");
            self.conversion_failed(true)?;
        }
        if let Some(pending) = self.pending.take_if(|pending| pending.due <= now) {
            self.read_pending(pending)?;
        }
        let mut stalled = Vec::new();
        self.outgoing.retain(|transfer| {
            let keep = transfer.deadline > now;
            if !keep {
                stalled.push(transfer.requestor);
            }
            keep
        });
        for requestor in stalled {
            debug!("an incremental transfer stalled and was given up");
            self.unwatch(requestor)?;
        }
        Ok(())
    }

    fn command(&mut self, command: Command) -> Outcome {
        let (result, reply) = match command {
            Command::Offer(offer, reply) if !pasteable(&offer) => (
                Err(Fail::Request(
                    "the offer has neither text nor an image".into(),
                )),
                reply,
            ),
            Command::Offer(offer, reply) => {
                if self.read.is_some() || self.pending.is_some() {
                    // The user copied a moment ago (or we are just starting).
                    // Let that read finish so that it can be restored later.
                    let waiting = Deferred {
                        offer,
                        reply,
                        deadline: Instant::now() + OFFER_GRACE,
                    };
                    if let Some(replaced) = self.deferred.replace(waiting) {
                        let _ = replaced.reply.send(Ok(()));
                    }
                    return Ok(());
                }
                (self.offer(offer), reply)
            }
            Command::Withdraw(id, reply) => {
                if let Some(waiting) = self.deferred.take_if(|waiting| waiting.offer.id == id) {
                    // Withdrawn before it was placed: as if it never came.
                    let _ = waiting.reply.send(Ok(()));
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }
                (self.withdraw(id), reply)
            }
            Command::Fetched {
                offer,
                mime,
                result,
            } => return self.tolerate(|worker| worker.fetched(offer, mime, result)),
            // Handled by the event loop.
            Command::Stop(_) => return Ok(()),
        };
        self.reply(result, reply)
    }

    /// Place the offer that waited for a read, once that read is over or
    /// took too long.
    fn place_deferred(&mut self) -> Outcome {
        let due = self
            .deferred
            .as_ref()
            .is_some_and(|waiting| !self.reading() || waiting.deadline <= Instant::now());
        if !due {
            return Ok(());
        }
        let Some(waiting) = self.deferred.take() else {
            return Ok(());
        };
        let result = self.offer(waiting.offer);
        self.reply(result, waiting.reply)
    }

    /// A local copy is being read, or about to be.
    fn reading(&self) -> bool {
        self.read.is_some() || self.pending.is_some()
    }

    /// Tell the caller of `offer`/`withdraw` how it went.
    fn reply(&mut self, result: Outcome, reply: Sender<Result<()>>) -> Outcome {
        // Do not let the caller wait for output that is still buffered.
        self.shared.conn.flush()?;
        match result {
            Ok(()) => {
                let _ = reply.send(Ok(()));
                Ok(())
            }
            Err(Fail::Request(text)) => {
                let _ = reply.send(Err(Fail::Request(text).into_error()));
                Ok(())
            }
            Err(Fail::Connection(text)) => {
                let _ = reply.send(Err(Fail::Connection(text.clone()).into_error()));
                Err(Fail::Connection(text))
            }
        }
    }

    fn event(&mut self, event: Event) -> Outcome {
        let (window, clipboard) = (self.shared.window, self.shared.atoms.CLIPBOARD);
        match event {
            Event::XfixesSelectionNotify(event) if event.selection == clipboard => {
                self.owner_changed(event)
            }
            Event::SelectionClear(event) if event.selection == clipboard => {
                // Also sent for our own release and possibly long after we
                // took the selection again, so check what is true now.
                if self.owned.is_some() && self.current_owner()? != window {
                    debug!("another client took the clipboard");
                    self.owned = None;
                }
                Ok(())
            }
            Event::SelectionRequest(event) => self.selection_request(event),
            Event::SelectionNotify(event) => self.conversion_answered(event),
            Event::PropertyNotify(event) => self.property_changed(event),
            Event::Error(error) => {
                // Typically a requestor window that is gone by now.
                debug!("X11 clipboard: request failed with {:?}", error.error_kind);
                Ok(())
            }
            // Wake-ups and everything we did not ask for.
            _ => Ok(()),
        }
    }

    fn current_owner(&self) -> Outcome<Window> {
        let conn = &self.shared.conn;
        Ok(conn
            .get_selection_owner(self.shared.atoms.CLIPBOARD)?
            .reply()?
            .owner)
    }

    /// The current server time, as ICCCM wants it for selection requests.
    fn server_time(&mut self) -> Outcome<Timestamp> {
        let (window, clock) = (self.shared.window, self.shared.atoms.FREEDROP_CLOCK);
        let conn = &self.shared.conn;
        // Appending nothing changes nothing but is reported with a timestamp.
        conn.change_property8(PropMode::APPEND, window, clock, AtomEnum::STRING, &[])?
            .check()?;
        loop {
            let event = conn.wait_for_event()?;
            if let Event::PropertyNotify(notify) = &event
                && notify.window == window
                && notify.atom == clock
            {
                return Ok(notify.time);
            }
            self.backlog.push_back(event);
        }
    }

    // ------------------------------------------------------ owner changes

    fn owner_changed(&mut self, event: xfixes::SelectionNotifyEvent) -> Outcome {
        let window = self.shared.window;
        debug!(
            "clipboard owner notification: owner {:#x}, kind {}, time {}, owner since {}",
            event.owner,
            u8::from(event.subtype),
            event.timestamp,
            event.selection_timestamp
        );
        if event.owner == window {
            // Our own offer or restore.
            return Ok(());
        }
        if event.owner == NONE
            && event.subtype == SelectionEvent::SET_SELECTION_OWNER
            && self.released_at == Some(event.selection_timestamp)
        {
            // We gave the selection up ourselves.
            self.released_at = None;
            return Ok(());
        }
        // Notifications can be old: only what is true now counts.
        if self.current_owner()? == window {
            let unread = event.owner != NONE
                && self.noticed != Some((event.owner, event.selection_timestamp));
            if unread && matches!(&self.owned, Some(owned) if !owned.is_local()) {
                // Something was copied and replaced by an offer before it
                // could be read: what is remembered is older than that copy
                // and must not come back when the offer ends.
                self.local.clear();
            }
            return Ok(());
        }
        // Somebody else has the selection now, or nobody. Whatever was known
        // about its content is void.
        self.owned = None;
        self.cancel_read()?;
        self.local.clear();
        self.noticed = Some((event.owner, event.selection_timestamp));
        // One copy can come as a burst of owner changes, with an owner that
        // answers properly only after the last of them (and gets confused by
        // requests that overlap). So do not read yet: every notification
        // restarts the wait, and who owns the selection is looked at when the
        // wait is over.
        self.pending = Some(Pending {
            due: Instant::now() + SETTLE,
            report: true,
            attempt: 0,
            time: event.timestamp,
        });
        Ok(())
    }

    /// The wait before a read is over: read what the selection holds now.
    fn read_pending(&mut self, pending: Pending) -> Outcome {
        let owner = self.current_owner()?;
        if owner == self.shared.window {
            return Ok(());
        }
        if owner == NONE {
            self.shared.conn.flush()?;
            if pending.report {
                self.report(LocalChange::Skipped(SkipReason::Empty));
            }
            return Ok(());
        }
        self.start_read(owner, pending.time, pending.report, pending.attempt)
    }

    /// Remember what the clipboard holds when starting, to be able to put it
    /// back after an offer. It is old news and not reported.
    fn look_at_current_content(&mut self) -> Outcome {
        let owner = self.current_owner()?;
        if owner == NONE || owner == self.shared.window {
            return Ok(());
        }
        let time = self.server_time()?;
        self.start_read(owner, time, false, 0)
    }

    // ------------------------------------------------------ reading

    fn start_read(
        &mut self,
        owner: Window,
        time: Timestamp,
        report: bool,
        attempt: usize,
    ) -> Outcome {
        self.cancel_read()?;
        // The clipboard no longer holds what was remembered.
        self.local.clear();
        let window = self.shared.new_window()?;
        self.read = Some(Read {
            window,
            owner,
            report,
            attempt,
            time,
            budget: self.host.max_bytes(),
            queue: VecDeque::from([(Kind::Targets, self.shared.atoms.TARGETS)]),
            current: None,
            incr: None,
            items: Vec::new(),
            usable: false,
            saw_empty: false,
            timed_out: false,
            deadline: Instant::now(),
        });
        self.next_conversion()
    }

    fn cancel_read(&mut self) -> Outcome {
        if let Some(read) = self.read.take() {
            self.shared.conn.destroy_window(read.window)?;
        }
        Ok(())
    }

    fn next_conversion(&mut self) -> Outcome {
        let Some(owner) = self.read.as_ref().map(|read| read.owner) else {
            return Ok(());
        };
        if self.current_owner()? != owner {
            // Someone else copied in the meantime and would answer in place
            // of the owner this read is about (without, for one thing, having
            // been asked whether its content is private). The notification
            // about that copy is on its way and starts a new read.
            debug!("the clipboard changed hands while it was read");
            return self.cancel_read();
        }
        let Some(read) = self.read.as_mut() else {
            return Ok(());
        };
        read.incr = None;
        read.current = read.queue.pop_front();
        let Some((_, target)) = read.current else {
            return self.finish_read(None);
        };
        read.deadline = Instant::now() + CONVERT_TIMEOUT;
        self.shared.conn.convert_selection(
            read.window,
            self.shared.atoms.CLIPBOARD,
            target,
            target,
            read.time,
        )?;
        Ok(())
    }

    /// The owner refused the current conversion or did not answer.
    fn conversion_failed(&mut self, timed_out: bool) -> Outcome {
        let atoms = self.shared.atoms;
        let Some(read) = self.read.as_mut() else {
            return Ok(());
        };
        let Some((kind, target)) = read.current.take() else {
            return Ok(());
        };
        read.timed_out |= timed_out;
        // A late answer may have filled the property after all.
        self.shared.conn.delete_property(read.window, target)?;
        match kind {
            // An owner that does not answer at all will not answer the next
            // question either.
            Kind::Targets if timed_out => return self.finish_read(None),
            // An owner too simple for TARGETS may still have text.
            Kind::Targets => {
                read.queue =
                    VecDeque::from([(Kind::Text, atoms.UTF8_STRING), (Kind::Text, STRING)]);
            }
            // The owner marks its content but we cannot tell how: play safe.
            Kind::Hint => {
                return self.finish_read(Some(LocalChange::Skipped(SkipReason::Sensitive)));
            }
            Kind::Text | Kind::Png => {}
        }
        self.next_conversion()
    }

    /// The answer to the current conversion is larger than allowed.
    fn oversized(&mut self, kind: Kind) -> Outcome {
        match kind {
            Kind::Targets | Kind::Hint => self.conversion_failed(false),
            Kind::Text | Kind::Png => {
                self.finish_read(Some(LocalChange::Skipped(SkipReason::TooLarge)))
            }
        }
    }

    /// `SelectionNotify`: an owner answered a conversion.
    fn conversion_answered(&mut self, event: SelectionNotifyEvent) -> Outcome {
        let atoms = self.shared.atoms;
        let conn = &self.shared.conn;
        let Some(read) = self.read.as_mut() else {
            return Ok(());
        };
        let Some((kind, target)) = read.current else {
            return Ok(());
        };
        if event.requestor != read.window
            || event.selection != atoms.CLIPBOARD
            || event.target != target
            || read.incr.is_some()
        {
            return Ok(());
        }
        if event.property != target {
            // None: refused. Anything else is not what was asked for.
            return self.conversion_failed(false);
        }
        let limit = read.limit(kind);
        let reply = conn
            .get_property(false, read.window, target, AtomEnum::ANY, 0, words(limit))?
            .reply()?;
        // For an incremental transfer this is the signal to start sending.
        conn.delete_property(read.window, target)?;
        if reply.type_ == atoms.INCR {
            let announced = reply
                .value32()
                .and_then(|mut values| values.next())
                .unwrap_or(0);
            if u64::from(announced) > limit {
                return self.oversized(kind);
            }
            read.incr = Some(Incoming {
                type_: NONE,
                format: 0,
                data: Vec::new(),
            });
            read.deadline = Instant::now() + INCR_TIMEOUT;
            return Ok(());
        }
        if reply.bytes_after > 0 || reply.value.len() as u64 > limit {
            return self.oversized(kind);
        }
        self.conversion_done(kind, target, reply.type_, reply.format, reply.value)
    }

    /// The owner stored the next part of an incremental transfer.
    fn incoming_chunk(&mut self) -> Outcome {
        let conn = &self.shared.conn;
        let Some(read) = self.read.as_mut() else {
            return Ok(());
        };
        let Some((kind, target)) = read.current else {
            return Ok(());
        };
        let limit = read.limit(kind);
        let Some(incoming) = read.incr.as_mut() else {
            return Ok(());
        };
        let room = limit.saturating_sub(incoming.data.len() as u64);
        let reply = conn
            .get_property(true, read.window, target, AtomEnum::ANY, 0, words(room))?
            .reply()?;
        if reply.type_ == NONE {
            // No such property (any more); not a part of the transfer.
            return Ok(());
        }
        if reply.bytes_after > 0 || reply.value.len() as u64 > room {
            return self.oversized(kind);
        }
        if reply.value.is_empty() {
            // An empty part ends the transfer.
            let Some(done) = read.incr.take() else {
                return Ok(());
            };
            return self.conversion_done(kind, target, done.type_, done.format, done.data);
        }
        if incoming.data.is_empty() {
            incoming.type_ = reply.type_;
            incoming.format = reply.format;
        }
        incoming.data.extend_from_slice(&reply.value);
        read.deadline = Instant::now() + INCR_TIMEOUT;
        Ok(())
    }

    fn conversion_done(
        &mut self,
        kind: Kind,
        target: Atom,
        type_: Atom,
        format: u8,
        mut data: Vec<u8>,
    ) -> Outcome {
        let atoms = self.shared.atoms;
        let Some(read) = self.read.as_mut() else {
            return Ok(());
        };
        read.current = None;
        read.incr = None;
        debug!(
            "clipboard owner answered {kind:?} with {} bytes (format {format})",
            data.len()
        );
        match kind {
            Kind::Targets => {
                let offered: Vec<Atom> = if format == 32 {
                    let (atoms, _) = data.as_chunks::<4>();
                    atoms.iter().map(|atom| u32::from_ne_bytes(*atom)).collect()
                } else {
                    Vec::new()
                };
                // First of all: is this something private?
                if offered.contains(&atoms.PASSWORD_HINT) {
                    read.queue.push_back((Kind::Hint, atoms.PASSWORD_HINT));
                }
                // Text in order of preference; the first that works is used.
                for target in [atoms.TEXT_UTF8, atoms.UTF8_STRING, atoms.TEXT_PLAIN, STRING] {
                    if offered.contains(&target) {
                        read.queue.push_back((Kind::Text, target));
                        read.usable = true;
                    }
                }
                if offered.contains(&atoms.IMAGE_PNG) {
                    read.queue.push_back((Kind::Png, atoms.IMAGE_PNG));
                    read.usable = true;
                }
            }
            Kind::Hint => {
                if format == 8 && data == b"secret" {
                    return self.finish_read(Some(LocalChange::Skipped(SkipReason::Sensitive)));
                }
            }
            Kind::Text if format != 8 => {
                // Not text as we know it; try the next target.
            }
            Kind::Text => {
                // The other text targets are the same content once more.
                read.queue.retain(|(kind, _)| *kind != Kind::Text);
                // Some applications include the terminating zero.
                while data.last() == Some(&0) {
                    data.pop();
                }
                let latin1 = target == STRING || type_ == STRING;
                let text = if latin1 {
                    latin1_to_utf8(&data)
                } else {
                    match String::from_utf8(data) {
                        Ok(text) => text.into_bytes(),
                        // `text/plain` does not say which encoding it is.
                        Err(err) if target == atoms.TEXT_PLAIN => latin1_to_utf8(err.as_bytes()),
                        Err(err) => String::from_utf8_lossy(err.as_bytes())
                            .into_owned()
                            .into_bytes(),
                    }
                };
                if text.is_empty() {
                    read.saw_empty = true;
                } else {
                    read.items.push(Stored {
                        mime: MIME_TEXT,
                        data: Arc::new(text),
                    });
                }
            }
            Kind::Png => {
                if data.is_empty() {
                    read.saw_empty = true;
                } else if format == 8 && data.starts_with(PNG_SIGNATURE) {
                    read.items.push(Stored {
                        mime: MIME_PNG,
                        data: Arc::new(data),
                    });
                } else {
                    debug!("the clipboard owner's image/png is not a PNG image; ignored");
                }
            }
        }
        self.next_conversion()
    }

    /// End the running read and tell the host. Without `outcome` the result
    /// follows from what was read.
    fn finish_read(&mut self, outcome: Option<LocalChange>) -> Outcome {
        let Some(read) = self.read.take() else {
            return Ok(());
        };
        self.shared.conn.destroy_window(read.window)?;
        self.shared.conn.flush()?;
        if outcome.is_none()
            && read.items.is_empty()
            && !read.timed_out
            && let Some(pause) = RETRY_AFTER.get(read.attempt)
        {
            // An owner with nothing to offer is rare, an owner that is not
            // ready yet (or answered a request we gave up before) is not:
            // look again before believing it.
            debug!(
                "the clipboard owner had nothing usable (attempt {}); reading again",
                read.attempt + 1
            );
            self.pending = Some(Pending {
                due: Instant::now() + *pause,
                report: read.report,
                attempt: read.attempt + 1,
                time: read.time,
            });
            return Ok(());
        }
        let change = match outcome {
            Some(change) => change,
            // Converting legacy text to UTF-8 can grow it past the limit.
            None if read.used() > read.budget => LocalChange::Skipped(SkipReason::TooLarge),
            None if !read.items.is_empty() => {
                let items = read
                    .items
                    .iter()
                    .map(|item| ClipboardItem {
                        mime: item.mime.to_string(),
                        data: item.data.as_ref().clone(),
                    })
                    .collect();
                self.local = read.items;
                LocalChange::Content(items)
            }
            None if read.usable && read.saw_empty => LocalChange::Skipped(SkipReason::Empty),
            None => LocalChange::Skipped(SkipReason::Unsupported),
        };
        if read.report {
            self.report(change);
        } else {
            debug!("clipboard content found at start: {change:?}");
        }
        Ok(())
    }

    /// Tell the host about a local copy, unless an offer is about to replace
    /// it (see [`Deferred`]).
    fn report(&self, change: LocalChange) {
        if self.deferred.is_some() {
            debug!("local clipboard change, replaced by an offer at once: {change:?}");
        } else {
            debug!("local clipboard change: {change:?}");
            self.host.local_change(change);
        }
    }

    fn property_changed(&mut self, event: PropertyNotifyEvent) -> Outcome {
        if let Some(read) = self.read.as_ref()
            && event.window == read.window
        {
            if event.state == Property::NEW_VALUE
                && read.incr.is_some()
                && read.current.is_some_and(|(_, target)| target == event.atom)
            {
                return self.incoming_chunk();
            }
            return Ok(());
        }
        if event.state == Property::DELETE
            && let Some(index) = self.outgoing.iter().position(|transfer| {
                transfer.requestor == event.window && transfer.property == event.atom
            })
        {
            return self.outgoing_chunk(index);
        }
        Ok(())
    }

    // ------------------------------------------------------ serving

    /// Become (or stay) the owner, with a fresh timestamp so that clipboard
    /// managers and bridges notice the new content.
    fn take_selection(&mut self) -> Outcome<Timestamp> {
        let time = self.server_time()?;
        let (window, clipboard) = (self.shared.window, self.shared.atoms.CLIPBOARD);
        self.shared
            .conn
            .set_selection_owner(window, clipboard, time)?;
        if self.current_owner()? != window {
            return Err(Fail::Request(
                "could not become the owner of the clipboard".into(),
            ));
        }
        Ok(time)
    }

    /// Give the selection up, unless someone else has it already.
    fn release(&mut self) -> Outcome {
        if let Some(owned) = self.owned.take() {
            // With the time of taking it, the request cannot hit a client
            // that took the selection after us.
            self.shared
                .conn
                .set_selection_owner(NONE, self.shared.atoms.CLIPBOARD, owned.time)?;
            self.released_at = Some(owned.time);
        }
        Ok(())
    }

    fn offer(&mut self, offer: RemoteOffer) -> Outcome {
        // A read still running would end up asking ourselves.
        self.pending = None;
        self.cancel_read()?;
        let time = self.take_selection()?;
        debug!("remote offer {:?} placed on the clipboard", offer.id);
        self.owned = Some(Owned {
            time,
            source: Source::Remote {
                offer,
                cache: HashMap::new(),
            },
        });
        Ok(())
    }

    fn withdraw(&mut self, id: OfferId) -> Outcome {
        let current = matches!(
            &self.owned,
            Some(Owned { source: Source::Remote { offer, .. }, .. }) if offer.id == id
        );
        if !current {
            return Ok(());
        }
        if self.local.is_empty() {
            debug!("remote offer {id:?} withdrawn; nothing to restore");
            return self.release();
        }
        match self.take_selection() {
            Ok(time) => {
                debug!("remote offer {id:?} withdrawn; local content restored");
                self.owned = Some(Owned {
                    time,
                    source: Source::Local,
                });
                Ok(())
            }
            Err(err) => {
                // Better an empty clipboard than a withdrawn offer on it.
                self.release()?;
                Err(err)
            }
        }
    }

    fn notify(&self, request: &Request, property: Atom) -> Outcome {
        let event = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property,
        };
        self.shared
            .conn
            .send_event(false, request.requestor, EventMask::NO_EVENT, event)?;
        Ok(())
    }

    fn refuse(&self, request: &Request) -> Outcome {
        self.notify(request, NONE)
    }

    /// `SelectionRequest`: another client pastes (or looks at what it could
    /// paste).
    fn selection_request(&mut self, event: SelectionRequestEvent) -> Outcome {
        let atoms = self.shared.atoms;
        let request = Request {
            requestor: event.requestor,
            selection: event.selection,
            target: event.target,
            // Clients from before ICCCM do not name a property.
            property: if event.property == NONE {
                event.target
            } else {
                event.property
            },
            time: event.time,
        };
        // Never answer ourselves (a read that was under way when an offer
        // was placed): that would fetch without anybody pasting. All windows
        // of this connection share its resource id base.
        let setup = self.shared.conn.setup();
        let own_window = event.requestor & !setup.resource_id_mask == setup.resource_id_base;
        let Some(owned) = self.owned.as_ref().filter(|_| {
            event.owner == self.shared.window && event.selection == atoms.CLIPBOARD && !own_window
        }) else {
            return self.refuse(&request);
        };
        let has = |mime: &str| match &owned.source {
            Source::Remote { offer, .. } => offer.kinds.iter().any(|kind| kind.mime == mime),
            Source::Local => self.local.iter().any(|item| item.mime == mime),
        };
        let (has_text, has_png) = (has(MIME_TEXT), has(MIME_PNG));
        let conn = &self.shared.conn;

        if event.target == atoms.TARGETS {
            let mut targets = vec![atoms.TARGETS, atoms.TIMESTAMP];
            if has_text {
                targets.extend([
                    atoms.UTF8_STRING,
                    atoms.TEXT_UTF8,
                    atoms.TEXT_PLAIN,
                    STRING,
                    atoms.TEXT,
                ]);
            }
            if has_png {
                targets.push(atoms.IMAGE_PNG);
            }
            conn.change_property32(
                PropMode::REPLACE,
                request.requestor,
                request.property,
                AtomEnum::ATOM,
                &targets,
            )?;
            return self.notify(&request, request.property);
        }
        if event.target == atoms.TIMESTAMP {
            conn.change_property32(
                PropMode::REPLACE,
                request.requestor,
                request.property,
                AtomEnum::INTEGER,
                &[owned.time],
            )?;
            return self.notify(&request, request.property);
        }

        let text_targets = [
            atoms.UTF8_STRING,
            atoms.TEXT_UTF8,
            atoms.TEXT_PLAIN,
            STRING,
            atoms.TEXT,
        ];
        let mime = if has_text && text_targets.contains(&event.target) {
            MIME_TEXT
        } else if has_png && event.target == atoms.IMAGE_PNG {
            MIME_PNG
        } else {
            // Includes MULTIPLE, which is not offered either.
            return self.refuse(&request);
        };
        let (ready, offer) = match &owned.source {
            Source::Local => (
                self.local
                    .iter()
                    .find(|item| item.mime == mime)
                    .map(|item| item.data.clone()),
                None,
            ),
            Source::Remote { offer, cache } => (cache.get(mime).cloned(), Some(offer.id)),
        };
        if let Some(data) = ready {
            return self.answer(&request, data);
        }
        let Some(offer) = offer else {
            return self.refuse(&request);
        };

        // Somebody pastes: now, and only now, the content is fetched. That
        // can take a while, so it happens off this thread.
        let waiters = self.waiting.entry((offer, mime)).or_default();
        waiters.push(request);
        if waiters.len() > 1 {
            // Already being fetched.
            return Ok(());
        }
        debug!("paste of {mime} from remote offer {offer:?}: fetching");
        let (host, sender, shared) = (self.host.clone(), self.sender.clone(), self.shared.clone());
        let spawned = std::thread::Builder::new()
            .name("freedrop-x11-fetch".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| host.fetch(&offer, mime)))
                    .unwrap_or_else(|_| {
                        Err(Error::InvalidState(
                            "fetching the clipboard content panicked".into(),
                        ))
                    });
                let fetched = Command::Fetched {
                    offer,
                    mime,
                    result,
                };
                if sender.send(fetched).is_ok() {
                    let _ = shared.wake();
                }
            });
        if let Err(err) = spawned {
            warn!("paste: could not start fetching clipboard content: {err}");
            self.waiting.remove(&(offer, mime));
            return self.refuse(&request);
        }
        Ok(())
    }

    /// A fetch thread delivered (or failed): answer everybody who waited.
    fn fetched(&mut self, id: OfferId, mime: &'static str, result: Result<Vec<u8>>) -> Outcome {
        let waiters = self.waiting.remove(&(id, mime)).unwrap_or_default();
        match result {
            Ok(data) => {
                debug!(
                    "paste: fetched {mime} ({} bytes) for {} request(s)",
                    data.len(),
                    waiters.len()
                );
                let data = Arc::new(data);
                if let Some(Owned {
                    source: Source::Remote { offer, cache },
                    ..
                }) = &mut self.owned
                    && offer.id == id
                {
                    cache.insert(mime, data.clone());
                }
                for request in &waiters {
                    self.answer(request, data.clone())?;
                }
            }
            Err(err) => {
                warn!("paste: could not fetch clipboard content: {err}");
                for request in &waiters {
                    self.refuse(request)?;
                }
            }
        }
        Ok(())
    }

    /// Hand `data` (canonical UTF-8 text or PNG) to a requestor in the form
    /// its target asks for.
    fn answer(&mut self, request: &Request, data: Arc<Vec<u8>>) -> Outcome {
        let atoms = self.shared.atoms;
        let conn = &self.shared.conn;
        let (type_, data) = if request.target == STRING {
            (STRING, Arc::new(utf8_to_latin1(&data)))
        } else if request.target == atoms.TEXT {
            // "Text in the encoding the owner likes best".
            (atoms.UTF8_STRING, data)
        } else {
            (request.target, data)
        };
        if data.len() <= self.shared.chunk {
            conn.change_property8(
                PropMode::REPLACE,
                request.requestor,
                request.property,
                type_,
                &data,
            )?;
            return self.notify(request, request.property);
        }

        // Too much for one request: announce an incremental transfer and
        // send a part each time the requestor deletes the property.
        let Ok(length) = u32::try_from(data.len()) else {
            return self.refuse(request);
        };
        self.outgoing.retain(|transfer| {
            !(transfer.requestor == request.requestor && transfer.property == request.property)
        });
        let watching = conn
            .change_window_attributes(
                request.requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
            )?
            .check();
        match watching {
            Ok(()) => {}
            Err(ReplyError::ConnectionError(err)) => return Err(err.into()),
            Err(ReplyError::X11Error(_)) => {
                debug!("paste: the requesting window is gone");
                return Ok(());
            }
        }
        conn.change_property32(
            PropMode::REPLACE,
            request.requestor,
            request.property,
            atoms.INCR,
            &[length],
        )?;
        self.outgoing.push(Outgoing {
            requestor: request.requestor,
            property: request.property,
            type_,
            data,
            offset: 0,
            deadline: Instant::now() + INCR_TIMEOUT,
        });
        self.notify(request, request.property)
    }

    /// The requestor took the previous part of an incremental transfer.
    fn outgoing_chunk(&mut self, index: usize) -> Outcome {
        let chunk = self.shared.chunk;
        let transfer = &mut self.outgoing[index];
        let end = transfer.data.len().min(transfer.offset + chunk);
        // After the last part this writes nothing, which ends the transfer.
        let part = &transfer.data[transfer.offset..end];
        self.shared.conn.change_property8(
            PropMode::REPLACE,
            transfer.requestor,
            transfer.property,
            transfer.type_,
            part,
        )?;
        if part.is_empty() {
            let requestor = transfer.requestor;
            self.outgoing.swap_remove(index);
            return self.unwatch(requestor);
        }
        transfer.offset = end;
        transfer.deadline = Instant::now() + INCR_TIMEOUT;
        Ok(())
    }

    /// Stop listening to a requestor's window once no transfer needs it.
    fn unwatch(&self, requestor: Window) -> Outcome {
        if !self
            .outgoing
            .iter()
            .any(|transfer| transfer.requestor == requestor)
        {
            self.shared.conn.change_window_attributes(
                requestor,
                &ChangeWindowAttributesAux::new().event_mask(EventMask::NO_EVENT),
            )?;
        }
        Ok(())
    }

    /// Leave the clipboard and the server tidy. Errors do not matter any
    /// more at this point.
    fn shutdown(&mut self) {
        // Dropping an offer that still waits tells its caller that the
        // backend ended.
        self.deferred = None;
        self.pending = None;
        let _ = self.cancel_read();
        let _ = self.release();
        for request in std::mem::take(&mut self.waiting).into_values().flatten() {
            let _ = self.refuse(&request);
        }
        for transfer in std::mem::take(&mut self.outgoing) {
            let _ = self.unwatch(transfer.requestor);
        }
        let shared = &self.shared;
        let _ = shared.conn.xfixes_select_selection_input(
            shared.window,
            shared.atoms.CLIPBOARD,
            SelectionEventMask::default(),
        );
        // Everything above has been carried out when this returns.
        let _ = shared.conn.sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_conversions() {
        assert_eq!(latin1_to_utf8(b"caf\xe9"), "café".as_bytes());
        assert_eq!(utf8_to_latin1("café".as_bytes()), b"caf\xe9");
        assert_eq!(utf8_to_latin1("a→b".as_bytes()), b"a?b");
    }

    #[test]
    fn property_length_covers_the_limit() {
        assert_eq!(words(0), 1);
        assert_eq!(words(7), 2);
        assert_eq!(words(8), 3);
        assert_eq!(words(u64::MAX), u32::MAX);
    }
}
