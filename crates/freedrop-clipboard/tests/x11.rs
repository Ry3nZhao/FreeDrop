//! The X11 clipboard backend against a real X server.
//!
//! A second, independent connection plays "another application": it copies
//! (owns the selection and serves requests, incrementally if asked to) and
//! pastes (converts targets). Without a reachable X server the tests print a
//! note and pass.
//!
//! The tests use the real `CLIPBOARD` selection, so they overwrite whatever
//! the user copied, and they run one at a time.
#![cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freedrop_clipboard::X11Clipboard;
use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    OfferedKind, RemoteOffer, SkipReason,
};
use freedrop_core::{DeviceId, Error, Result};
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask,
    PropMode, Property, SELECTION_NOTIFY_EVENT, SelectionNotifyEvent, Window, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// How long to wait for something that must happen.
const PATIENCE: Duration = Duration::from_secs(15);
/// How long to watch for something that must not happen.
const QUIET: Duration = Duration::from_millis(700);

// ------------------------------------------------------------ X helpers

fn atom(conn: &RustConnection, name: &str) -> Atom {
    conn.intern_atom(false, name.as_bytes())
        .unwrap()
        .reply()
        .unwrap()
        .atom
}

fn atom_name(conn: &RustConnection, atom: Atom) -> String {
    match conn.get_atom_name(atom).unwrap().reply() {
        Ok(reply) => String::from_utf8_lossy(&reply.name).into_owned(),
        Err(_) => format!("<atom {atom}>"),
    }
}

fn helper_window(conn: &RustConnection, screen: usize) -> Window {
    let window = conn.generate_id().unwrap();
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        window,
        conn.setup().roots[screen].root,
        -1,
        -1,
        1,
        1,
        0,
        WindowClass::INPUT_OUTPUT,
        COPY_FROM_PARENT,
        &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
    )
    .unwrap()
    .check()
    .unwrap();
    window
}

// ------------------------------------------------- another app: copying

/// "Another application" holding the clipboard, until dropped.
struct Copied {
    window: Window,
    stop: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<(Window, String)>>>,
    thread: Option<JoinHandle<()>>,
}

impl Copied {
    /// Every conversion request received so far: requestor and target.
    fn requests(&self) -> Vec<(Window, String)> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Copied {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// How the test application goes about copying.
#[derive(Clone, Copy)]
struct Manner {
    /// Data longer than this is handed out incrementally, in parts of this
    /// size.
    incr_above: usize,
    /// Time taken to answer a request.
    delay: Duration,
    /// How often the selection is taken, a few milliseconds apart, for the
    /// one copy.
    takes: u32,
    /// For how long after taking the selection requests get a useless answer
    /// (an empty property), like the WSLg bridge gives while it is busy.
    dull_for: Duration,
}

const PLAIN: Manner = Manner {
    incr_above: usize::MAX,
    delay: Duration::ZERO,
    takes: 1,
    dull_for: Duration::ZERO,
};

/// Copy `contents` (target name and data) like an application would. Data
/// longer than `incr_above` is handed out incrementally in parts of that
/// size.
fn copy(contents: &[(&str, &[u8])], incr_above: usize) -> Copied {
    copy_with(
        contents,
        Manner {
            incr_above,
            ..PLAIN
        },
    )
}

/// Like [`copy`], by an application that takes `delay` to answer a request.
fn copy_slowly(contents: &[(&str, &[u8])], incr_above: usize, delay: Duration) -> Copied {
    copy_with(
        contents,
        Manner {
            incr_above,
            delay,
            ..PLAIN
        },
    )
}

fn copy_with(contents: &[(&str, &[u8])], manner: Manner) -> Copied {
    let contents: Vec<(String, Vec<u8>)> = contents
        .iter()
        .map(|(target, data)| (target.to_string(), data.to_vec()))
        .collect();
    let stop = Arc::new(AtomicBool::new(false));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (ready, is_ready) = mpsc::channel();
    let thread = {
        let (stop, seen) = (stop.clone(), seen.clone());
        std::thread::spawn(move || serve(contents, manner, &stop, &seen, ready))
    };
    let window = is_ready
        .recv_timeout(PATIENCE)
        .expect("the test application could not take the clipboard");
    Copied {
        window,
        stop,
        seen,
        thread: Some(thread),
    }
}

struct Transfer {
    requestor: Window,
    property: Atom,
    content: usize,
    offset: usize,
}

fn serve(
    contents: Vec<(String, Vec<u8>)>,
    manner: Manner,
    stop: &AtomicBool,
    seen: &Mutex<Vec<(Window, String)>>,
    ready: Sender<Window>,
) {
    let (conn, screen) = x11rb::connect(None).unwrap();
    let window = helper_window(&conn, screen);
    let clipboard = atom(&conn, "CLIPBOARD");
    let targets = atom(&conn, "TARGETS");
    let incr = atom(&conn, "INCR");
    let offered: Vec<(Atom, Vec<u8>)> = contents
        .into_iter()
        .map(|(target, data)| (atom(&conn, &target), data))
        .collect();
    conn.set_selection_owner(window, clipboard, CURRENT_TIME)
        .unwrap();
    let owner = conn
        .get_selection_owner(clipboard)
        .unwrap()
        .reply()
        .unwrap()
        .owner;
    assert_eq!(
        owner, window,
        "the test application did not get the clipboard"
    );
    ready.send(window).unwrap();

    let incr_above = manner.incr_above;
    let mut takes_left = manner.takes.saturating_sub(1);
    let mut taken = Instant::now();
    let mut transfers: Vec<Transfer> = Vec::new();
    while !stop.load(Ordering::SeqCst) {
        if takes_left > 0 && taken.elapsed() >= Duration::from_millis(3) {
            conn.set_selection_owner(window, clipboard, CURRENT_TIME)
                .unwrap();
            conn.flush().unwrap();
            takes_left -= 1;
            taken = Instant::now();
        }
        let Some(event) = conn.poll_for_event().unwrap() else {
            conn.flush().unwrap();
            std::thread::sleep(Duration::from_millis(1));
            continue;
        };
        match event {
            Event::SelectionRequest(request) => {
                seen.lock()
                    .unwrap()
                    .push((request.requestor, atom_name(&conn, request.target)));
                std::thread::sleep(manner.delay);
                let property = if request.property == NONE {
                    request.target
                } else {
                    request.property
                };
                let mut answer = property;
                if takes_left > 0 || taken.elapsed() < manner.dull_for {
                    conn.change_property8(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::STRING,
                        &[],
                    )
                    .unwrap();
                } else if request.target == targets {
                    let mut list = vec![targets];
                    list.extend(offered.iter().map(|(target, _)| *target));
                    conn.change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &list,
                    )
                    .unwrap();
                } else if let Some(content) = offered
                    .iter()
                    .position(|(target, _)| *target == request.target)
                {
                    let data = &offered[content].1;
                    if data.len() > incr_above {
                        conn.change_window_attributes(
                            request.requestor,
                            &ChangeWindowAttributesAux::new()
                                .event_mask(EventMask::PROPERTY_CHANGE),
                        )
                        .unwrap();
                        conn.change_property32(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            incr,
                            &[data.len() as u32],
                        )
                        .unwrap();
                        transfers.push(Transfer {
                            requestor: request.requestor,
                            property,
                            content,
                            offset: 0,
                        });
                    } else {
                        conn.change_property8(
                            PropMode::REPLACE,
                            request.requestor,
                            property,
                            request.target,
                            data,
                        )
                        .unwrap();
                    }
                } else {
                    answer = NONE;
                }
                let notify = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: request.time,
                    requestor: request.requestor,
                    selection: request.selection,
                    target: request.target,
                    property: answer,
                };
                conn.send_event(false, request.requestor, EventMask::NO_EVENT, notify)
                    .unwrap();
                conn.flush().unwrap();
            }
            Event::PropertyNotify(notify) if notify.state == Property::DELETE => {
                let Some(index) = transfers
                    .iter()
                    .position(|t| t.requestor == notify.window && t.property == notify.atom)
                else {
                    continue;
                };
                let transfer = &mut transfers[index];
                let (type_, data) = &offered[transfer.content];
                let end = data.len().min(transfer.offset + incr_above);
                conn.change_property8(
                    PropMode::REPLACE,
                    transfer.requestor,
                    transfer.property,
                    *type_,
                    &data[transfer.offset..end],
                )
                .unwrap();
                if transfer.offset == end {
                    transfers.swap_remove(index);
                } else {
                    transfer.offset = end;
                }
                conn.flush().unwrap();
            }
            _ => {}
        }
    }
}

// ------------------------------------------------- another app: pasting

struct Pasted {
    data: Vec<u8>,
    /// Name of the property type the owner answered with.
    type_name: String,
    /// The data arrived through an incremental transfer.
    incremental: bool,
}

/// "Another application" that pastes.
struct App {
    conn: RustConnection,
    window: Window,
    clipboard: Atom,
    slot: Atom,
    incr: Atom,
}

impl App {
    fn connect() -> Option<App> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        let window = helper_window(&conn, screen);
        Some(App {
            window,
            clipboard: atom(&conn, "CLIPBOARD"),
            slot: atom(&conn, "FREEDROP_TEST_PASTE"),
            incr: atom(&conn, "INCR"),
            conn,
        })
    }

    fn owner(&self) -> Window {
        self.conn
            .get_selection_owner(self.clipboard)
            .unwrap()
            .reply()
            .unwrap()
            .owner
    }

    /// Ask the clipboard owner for `target`; `None` if it refuses.
    fn paste(&self, target: &str) -> Option<Pasted> {
        let conn = &self.conn;
        let target_atom = atom(conn, target);
        while conn.poll_for_event().unwrap().is_some() {}
        conn.delete_property(self.window, self.slot).unwrap();
        conn.convert_selection(
            self.window,
            self.clipboard,
            target_atom,
            self.slot,
            CURRENT_TIME,
        )
        .unwrap();
        conn.flush().unwrap();
        let deadline = Instant::now() + PATIENCE;
        let mut parts: Option<Vec<u8>> = None;
        let mut type_ = NONE;
        loop {
            assert!(Instant::now() < deadline, "pasting {target}: no answer");
            let Some(event) = conn.poll_for_event().unwrap() else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            match event {
                Event::SelectionNotify(notify)
                    if notify.requestor == self.window && notify.target == target_atom =>
                {
                    if notify.property == NONE {
                        return None;
                    }
                    let reply = conn
                        .get_property(false, self.window, self.slot, AtomEnum::ANY, 0, u32::MAX)
                        .unwrap()
                        .reply()
                        .unwrap();
                    conn.delete_property(self.window, self.slot).unwrap();
                    conn.flush().unwrap();
                    if reply.type_ == self.incr {
                        parts = Some(Vec::new());
                        continue;
                    }
                    return Some(Pasted {
                        data: reply.value,
                        type_name: atom_name(conn, reply.type_),
                        incremental: false,
                    });
                }
                Event::PropertyNotify(notify)
                    if notify.window == self.window
                        && notify.atom == self.slot
                        && notify.state == Property::NEW_VALUE =>
                {
                    let Some(buffer) = parts.as_mut() else {
                        continue;
                    };
                    let reply = conn
                        .get_property(true, self.window, self.slot, AtomEnum::ANY, 0, u32::MAX)
                        .unwrap()
                        .reply()
                        .unwrap();
                    conn.flush().unwrap();
                    if reply.value.is_empty() {
                        return Some(Pasted {
                            data: parts.take().unwrap(),
                            type_name: atom_name(conn, type_),
                            incremental: true,
                        });
                    }
                    type_ = reply.type_;
                    buffer.extend_from_slice(&reply.value);
                }
                _ => {}
            }
        }
    }

    /// Names of the targets the clipboard owner offers.
    fn targets(&self) -> Vec<String> {
        let pasted = self.paste("TARGETS").expect("TARGETS was refused");
        assert_eq!(pasted.type_name, "ATOM");
        pasted
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|atom| atom_name(&self.conn, u32::from_ne_bytes(*atom)))
            .collect()
    }
}

// ------------------------------------------------------------ fake host

struct FakeHost {
    changes: Mutex<Sender<LocalChange>>,
    /// What "the other device" delivers, by type.
    remote: Mutex<HashMap<String, Vec<u8>>>,
    fetches: Mutex<Vec<(OfferId, String)>>,
    max_bytes: u64,
}

impl FakeHost {
    fn deliver(&self, mime: &str, data: &[u8]) {
        self.remote
            .lock()
            .unwrap()
            .insert(mime.to_string(), data.to_vec());
    }

    fn fetches(&self) -> Vec<(OfferId, String)> {
        self.fetches.lock().unwrap().clone()
    }
}

impl ClipboardHost for FakeHost {
    fn local_change(&self, change: LocalChange) {
        let _ = self.changes.lock().unwrap().send(change);
    }

    fn fetch(&self, offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
        self.fetches
            .lock()
            .unwrap()
            .push((*offer, mime.to_string()));
        self.remote
            .lock()
            .unwrap()
            .get(mime)
            .cloned()
            .ok_or(Error::Offline)
    }

    fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

// ------------------------------------------------------------ fixture

/// Clients other than the test and the backend that look at the clipboard:
/// clipboard managers, or the bridge to the Windows clipboard under WSLg.
/// What they do cannot be told apart from a user pasting, so where they read
/// content right away, or take the clipboard when it becomes free, the tests
/// cannot insist on the opposite.
struct Bystanders {
    windows: HashSet<Window>,
    /// Data targets they ask for as soon as something is copied.
    eager: HashSet<String>,
}

impl Bystanders {
    fn read_eagerly(&self, targets: &[&str]) -> bool {
        targets.iter().any(|target| self.eager.contains(*target))
    }
}

const TEXT_TARGETS: [&str; 5] = [
    "UTF8_STRING",
    "text/plain;charset=utf-8",
    "text/plain",
    "STRING",
    "TEXT",
];

fn bystanders() -> &'static Bystanders {
    static FOUND: OnceLock<Bystanders> = OnceLock::new();
    FOUND.get_or_init(|| {
        // No backend exists yet, so whoever asks now is a third party.
        let mut asked = Vec::new();
        let text: [(&str, &[u8]); 5] =
            TEXT_TARGETS.map(|target| (target, &b"freedrop-x11-test probe"[..]));
        let image = synthetic_png(16);
        for contents in [&text[..], &[("image/png", &image[..])][..]] {
            let probe = copy(contents, usize::MAX);
            std::thread::sleep(Duration::from_millis(800));
            asked.extend(probe.requests());
        }
        if asked.is_empty() {
            eprintln!("x11 test: nobody else looks at the clipboard");
        } else {
            eprintln!("x11 test: other clients look at the clipboard (window, target): {asked:x?}");
        }
        Bystanders {
            windows: asked.iter().map(|(window, _)| *window).collect(),
            eager: asked
                .into_iter()
                .map(|(_, target)| target)
                .filter(|target| target != "TARGETS")
                .collect(),
        }
    })
}

/// What the clipboard holds when the backend starts.
const BASELINE: &str = "freedrop-x11-test content from before the start";

struct Fixture {
    clipboard: X11Clipboard,
    host: Arc<FakeHost>,
    changes: Receiver<LocalChange>,
    app: App,
    bystanders: &'static Bystanders,
    _baseline: Copied,
    /// Dropped last: the clipboard is one for all tests.
    _serial: MutexGuard<'static, ()>,
}

/// Wait until the backend (that is: somebody who is not a bystander) asked
/// the application for `target`.
fn wait_for_backend(copied: &Copied, bystanders: &Bystanders, target: &str) {
    let deadline = Instant::now() + PATIENCE;
    while !copied
        .requests()
        .iter()
        .any(|(window, asked)| asked == target && !bystanders.windows.contains(window))
    {
        assert!(
            Instant::now() < deadline,
            "the backend never asked for {target}"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// A started backend, or `None` (after a note) without an X server.
fn fixture(max_bytes: u64) -> Option<Fixture> {
    static SERIAL: Mutex<()> = Mutex::new(());
    let serial = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
    let Some(app) = App::connect() else {
        eprintln!(
            "x11 test skipped: no X server reachable (DISPLAY={:?})",
            std::env::var_os("DISPLAY")
        );
        return None;
    };
    let bystanders = bystanders();
    let baseline = copy(&[("UTF8_STRING", BASELINE.as_bytes())], usize::MAX);
    let clipboard = X11Clipboard::new().expect("an X server is reachable");
    assert_eq!(clipboard.name(), "x11");
    let (changes, receiver) = mpsc::channel();
    let host = Arc::new(FakeHost {
        changes: Mutex::new(changes),
        remote: Mutex::default(),
        fetches: Mutex::default(),
        max_bytes,
    });
    clipboard.start(host.clone()).unwrap();
    // The backend first looks at what is there. Let it finish, so that every
    // test starts with an idle backend.
    wait_for_backend(&baseline, bystanders, "UTF8_STRING");
    std::thread::sleep(Duration::from_millis(100));
    Some(Fixture {
        clipboard,
        host,
        changes: receiver,
        app,
        bystanders,
        _baseline: baseline,
        _serial: serial,
    })
}

impl Fixture {
    /// Wait until the backend reports exactly `expected`.
    fn expect_change(&self, expected: &LocalChange) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.changes.recv_timeout(left) {
                Ok(change) if change == *expected => return,
                Ok(other) => eprintln!("x11 test: (also reported: {other:?})"),
                Err(_) => panic!("{expected:?} was never reported"),
            }
        }
    }

    /// The next thing the backend reports.
    fn next_change(&self) -> LocalChange {
        self.changes
            .recv_timeout(PATIENCE)
            .expect("nothing was reported")
    }

    /// How often the backend asked the application for `target`.
    fn asked(&self, copied: &Copied, target: &str) -> usize {
        copied
            .requests()
            .iter()
            .filter(|(window, asked)| asked == target && !self.bystanders.windows.contains(window))
            .count()
    }

    /// Everything the backend reports within `QUIET`.
    fn changes_while_quiet(&self) -> Vec<LocalChange> {
        let deadline = Instant::now() + QUIET;
        let mut changes = Vec::new();
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.changes.recv_timeout(left) {
                Ok(change) => changes.push(change),
                Err(_) => return changes,
            }
        }
    }

    fn expect_quiet(&self, why: &str) {
        let changes = self.changes_while_quiet();
        assert!(changes.is_empty(), "{why}, but reported: {changes:?}");
    }

    /// The clipboard was given up (by the backend or by an application that
    /// went away): nobody owns it, unless a bystander stepped in.
    fn expect_free_clipboard(&self) {
        let owner = self.app.owner();
        if owner != NONE {
            assert!(
                self.bystanders.windows.contains(&owner),
                "the clipboard should be free but belongs to {owner:#x}"
            );
            eprintln!("x11 test: note: a bystander ({owner:#x}) took the free clipboard");
        }
    }

    /// The application that held the clipboard went away. That is reported
    /// as an empty clipboard, unless a bystander takes it at once; then the
    /// backend rightly reports what that one holds, if anything.
    fn expect_emptied(&self) {
        if self.bystanders.windows.is_empty() {
            self.expect_change(&LocalChange::Skipped(SkipReason::Empty));
        } else {
            let reported = self.changes_while_quiet();
            eprintln!(
                "x11 test: note: with bystanders, an emptied clipboard was reported as {reported:?}"
            );
        }
        self.expect_free_clipboard();
    }

    /// Announce content of "another device" on the clipboard.
    fn offer(&self, id: u8, kinds: &[(&str, usize)]) -> OfferId {
        let offer = RemoteOffer {
            id: OfferId([id; 16]),
            from: DeviceId::from_public_key(&[2; 32]),
            kinds: kinds
                .iter()
                .map(|(mime, size)| OfferedKind {
                    mime: mime.to_string(),
                    size: *size as u64,
                })
                .collect(),
        };
        self.clipboard.offer(offer.clone()).unwrap();
        offer.id
    }

    fn pasted_text(&self) -> Option<Vec<u8>> {
        self.app.paste("UTF8_STRING").map(|pasted| pasted.data)
    }
}

// ------------------------------------------------------------ test data

fn crc32(data: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// A valid PNG image (grey noise, stored uncompressed) of roughly
/// `side * side` bytes.
fn synthetic_png(side: u32) -> Vec<u8> {
    let mut noise = 0x2545_f491_4f6c_dd1du64;
    // Scanlines: a filter type (0, none) followed by the pixels.
    let mut pixels = vec![0u8; (side * (side + 1)) as usize];
    for scanline in pixels.chunks_mut(side as usize + 1) {
        for pixel in &mut scanline[1..] {
            noise ^= noise << 13;
            noise ^= noise >> 7;
            noise ^= noise << 17;
            *pixel = noise as u8;
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &pixels {
        a = (a + u32::from(*byte)) % 65521;
        b = (b + a) % 65521;
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks = pixels.chunks(65535).count();
    for (index, block) in pixels.chunks(65535).enumerate() {
        zlib.push(u8::from(index + 1 == blocks));
        zlib.extend_from_slice(&(block.len() as u16).to_le_bytes());
        zlib.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut header = Vec::new();
    header.extend_from_slice(&side.to_be_bytes());
    header.extend_from_slice(&side.to_be_bytes());
    header.extend_from_slice(&[8, 0, 0, 0, 0]); // 8 bit greyscale
    let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, body) in [
        (b"IHDR", &header[..]),
        (b"IDAT", &zlib[..]),
        (b"IEND", &[][..]),
    ] {
        png.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let mut checked = kind.to_vec();
        checked.extend_from_slice(body);
        png.extend_from_slice(&checked);
        png.extend_from_slice(&crc32(&checked).to_be_bytes());
    }
    png
}

fn content(items: Vec<ClipboardItem>) -> LocalChange {
    LocalChange::Content(items)
}

// ------------------------------------------------------------ tests

#[test]
fn text_copied_by_another_application_is_reported() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let text = "freedrop-x11-test copied text: h\u{e9}llo \u{2713}";
    let _copied = copy(
        &[
            ("UTF8_STRING", text.as_bytes()),
            ("text/plain;charset=utf-8", text.as_bytes()),
        ],
        usize::MAX,
    );
    f.expect_change(&content(vec![ClipboardItem::text(text)]));
}

#[test]
fn burst_of_owner_changes_is_read_once_it_is_over() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let text = "freedrop-x11-test copied with three grabs";
    // The application takes the selection three times within a few
    // milliseconds and answers properly only after the last time.
    let copied = copy_with(
        &[("UTF8_STRING", text.as_bytes())],
        Manner { takes: 3, ..PLAIN },
    );
    assert_eq!(f.next_change(), content(vec![ClipboardItem::text(text)]));
    assert_eq!(
        f.asked(&copied, "TARGETS"),
        1,
        "the backend should have waited for the burst to end: {:x?}",
        copied.requests()
    );
    f.expect_quiet("one copy is reported once");
}

#[test]
fn owner_that_is_not_ready_yet_is_asked_again() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let text = "freedrop-x11-test copied by a slow starter";
    // For a quarter of a second the application answers everything with an
    // empty property.
    let copied = copy_with(
        &[("UTF8_STRING", text.as_bytes())],
        Manner {
            dull_for: Duration::from_millis(250),
            ..PLAIN
        },
    );
    assert_eq!(f.next_change(), content(vec![ClipboardItem::text(text)]));
    assert!(f.asked(&copied, "TARGETS") >= 2, "{:x?}", copied.requests());
    f.expect_quiet("one copy is reported once");
}

#[test]
fn legacy_latin1_text_is_converted_to_utf8() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let _copied = copy(&[("STRING", b"freedrop-x11-test caf\xe9")], usize::MAX);
    f.expect_change(&content(vec![ClipboardItem::text(
        "freedrop-x11-test caf\u{e9}",
    )]));
}

#[test]
fn offer_is_lazy_and_fetches_once() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let remote = "freedrop-x11-test remote text: gr\u{fc}\u{df}e \u{1F4CB}";
    f.host.deliver(MIME_TEXT, remote.as_bytes());
    let id = f.offer(1, &[(MIME_TEXT, remote.len())]);

    // The offer is visible with all its text targets...
    let targets = f.app.targets();
    for expected in TEXT_TARGETS.iter().chain(&["TARGETS"]) {
        assert!(
            targets.iter().any(|t| t == expected),
            "{expected} missing in {targets:?}"
        );
    }
    assert!(!targets.iter().any(|t| t == "image/png"), "{targets:?}");
    // ...but nothing was transferred for that.
    let early = f.host.fetches();
    if f.bystanders.read_eagerly(&TEXT_TARGETS) {
        eprintln!(
            "x11 test: note: a bystander reads text eagerly; fetches before the test pasted: {early:?}"
        );
        assert!(early.len() <= 1, "{early:?}");
        assert!(
            early
                .iter()
                .all(|fetch| *fetch == (id, MIME_TEXT.to_string()))
        );
    } else {
        assert!(
            early.is_empty(),
            "offering must not fetch, but fetched {early:?}"
        );
    }

    // Pasting fetches exactly what is pasted.
    let pasted = f.app.paste("UTF8_STRING").expect("UTF8_STRING was refused");
    assert_eq!(pasted.data, remote.as_bytes());
    assert_eq!(pasted.type_name, "UTF8_STRING");
    assert_eq!(f.host.fetches(), [(id, MIME_TEXT.to_string())]);

    // Further pastes, in whatever text flavour, use what was fetched.
    let pasted = f.app.paste("text/plain;charset=utf-8").unwrap();
    assert_eq!(pasted.data, remote.as_bytes());
    assert_eq!(pasted.type_name, "text/plain;charset=utf-8");
    let pasted = f.app.paste("TEXT").unwrap();
    assert_eq!(pasted.data, remote.as_bytes());
    assert_eq!(pasted.type_name, "UTF8_STRING");
    let pasted = f.app.paste("STRING").unwrap();
    assert_eq!(pasted.data, b"freedrop-x11-test remote text: gr\xfc\xdfe ?");
    assert_eq!(pasted.type_name, "STRING");
    assert_eq!(
        f.host.fetches().len(),
        1,
        "pasting again must not fetch again"
    );

    // What is not offered is refused, without bothering the other device.
    assert!(f.app.paste("image/png").is_none());
    assert!(f.app.paste("application/x-freedrop-test").is_none());
    assert!(f.app.paste("MULTIPLE").is_none());
    assert_eq!(f.host.fetches().len(), 1);
}

#[test]
fn failed_fetch_refuses_the_paste() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    // The fake device delivers nothing.
    let id = f.offer(2, &[(MIME_TEXT, 10)]);
    assert!(f.pasted_text().is_none());
    assert!(f.host.fetches().contains(&(id, MIME_TEXT.to_string())));
    // The backend keeps working.
    f.host.deliver(MIME_TEXT, b"freedrop-x11-test second try");
    assert_eq!(f.pasted_text().unwrap(), b"freedrop-x11-test second try");
}

#[test]
fn large_image_copied_by_another_application_arrives_intact() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let png = synthetic_png(1448);
    assert!(png.len() > 2 * 1024 * 1024, "{}", png.len());
    // The application hands it out in parts of 64 KiB.
    let _copied = copy(&[("image/png", &png)], 64 * 1024);
    f.expect_change(&content(vec![ClipboardItem::png(png)]));
}

#[test]
fn large_offered_image_is_pasted_intact() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let png = synthetic_png(1448);
    f.host.deliver(MIME_PNG, &png);
    let id = f.offer(3, &[(MIME_PNG, png.len())]);
    let targets = f.app.targets();
    assert!(targets.iter().any(|t| t == "image/png"), "{targets:?}");
    assert!(!targets.iter().any(|t| t == "UTF8_STRING"), "{targets:?}");
    // Nothing is transferred until somebody pastes.
    std::thread::sleep(QUIET);
    let early = f.host.fetches();
    if f.bystanders.read_eagerly(&["image/png"]) {
        eprintln!(
            "x11 test: note: a bystander reads images eagerly; fetches before the test pasted: {early:?}"
        );
    } else {
        assert!(
            early.is_empty(),
            "offering must not fetch, but fetched {early:?}"
        );
    }

    let pasted = f.app.paste("image/png").expect("image/png was refused");
    assert!(pasted.incremental, "2 MiB should not travel in one request");
    assert_eq!(pasted.type_name, "image/png");
    assert!(pasted.data == png, "the image arrived damaged");
    assert!(f.pasted_text().is_none());
    assert_eq!(f.host.fetches(), [(id, MIME_PNG.to_string())]);
}

#[test]
fn password_manager_content_is_not_read() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let copied = copy(
        &[
            ("UTF8_STRING", b"freedrop-x11-test pretend password"),
            ("x-kde-passwordManagerHint", b"secret"),
        ],
        usize::MAX,
    );
    f.expect_change(&LocalChange::Skipped(SkipReason::Sensitive));
    // The backend asked what there is and for the hint, nothing else.
    let asked: Vec<String> = copied
        .requests()
        .into_iter()
        .filter(|(window, _)| !f.bystanders.windows.contains(window))
        .map(|(_, target)| target)
        .collect();
    assert_eq!(asked, ["TARGETS", "x-kde-passwordManagerHint"]);
}

#[test]
fn oversized_unsupported_and_vanished_content_is_skipped() {
    let Some(f) = fixture(1000) else { return };
    let large = format!("freedrop-x11-test {}", "x".repeat(5000));
    let copied = copy(&[("UTF8_STRING", large.as_bytes())], usize::MAX);
    f.expect_change(&LocalChange::Skipped(SkipReason::TooLarge));
    drop(copied);
    f.expect_emptied();

    // The same through an incremental transfer.
    let copied = copy(&[("UTF8_STRING", large.as_bytes())], 512);
    f.expect_change(&LocalChange::Skipped(SkipReason::TooLarge));
    drop(copied);
    f.expect_emptied();

    let _copied = copy(
        &[("application/x-freedrop-test", b"freedrop-x11-test")],
        usize::MAX,
    );
    f.expect_change(&LocalChange::Skipped(SkipReason::Unsupported));
}

#[test]
fn withdraw_restores_the_previous_local_text() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let local = "freedrop-x11-test local text to restore";
    let copied = copy(&[("UTF8_STRING", local.as_bytes())], usize::MAX);
    f.expect_change(&content(vec![ClipboardItem::text(local)]));

    f.host.deliver(MIME_TEXT, b"freedrop-x11-test remote text");
    let id = f.offer(4, &[(MIME_TEXT, 29)]);
    assert_eq!(f.pasted_text().unwrap(), b"freedrop-x11-test remote text");

    f.clipboard.withdraw(&id).unwrap();
    let fetched = f.host.fetches().len();
    // The local text is back, served by the backend: the application lost
    // the clipboard for good when the offer was placed.
    assert_ne!(f.app.owner(), copied.window);
    assert_eq!(f.pasted_text().unwrap(), local.as_bytes());
    let targets = f.app.targets();
    assert!(targets.iter().any(|t| t == "UTF8_STRING"), "{targets:?}");
    assert_eq!(f.host.fetches().len(), fetched, "restored content is local");
    // Withdrawing again changes nothing.
    f.clipboard.withdraw(&id).unwrap();
    assert_eq!(f.pasted_text().unwrap(), local.as_bytes());
}

#[test]
fn own_changes_are_not_reported_as_local_copies() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let local = "freedrop-x11-test local text before offers";
    let _copied = copy(&[("UTF8_STRING", local.as_bytes())], usize::MAX);
    f.expect_change(&content(vec![ClipboardItem::text(local)]));
    f.expect_quiet("one copy is reported once");

    // Offer, replace the offer, restore the local content.
    f.host.deliver(MIME_TEXT, b"freedrop-x11-test remote text");
    let first = f.offer(5, &[(MIME_TEXT, 29)]);
    f.expect_quiet("an offer is not a local copy");
    let second = f.offer(6, &[(MIME_TEXT, 29)]);
    f.expect_quiet("an offer is not a local copy");
    f.clipboard.withdraw(&first).unwrap();
    assert_eq!(f.pasted_text().unwrap(), b"freedrop-x11-test remote text");
    f.clipboard.withdraw(&second).unwrap();
    f.expect_quiet("a restore is not a local copy");
    assert_eq!(f.pasted_text().unwrap(), local.as_bytes());

    // With nothing to restore the clipboard is given up; not a copy either.
    let secret = copy(&[("x-kde-passwordManagerHint", b"secret")], usize::MAX);
    f.expect_change(&LocalChange::Skipped(SkipReason::Sensitive));
    let third = f.offer(7, &[(MIME_TEXT, 29)]);
    assert_ne!(f.app.owner(), secret.window);
    f.clipboard.withdraw(&third).unwrap();
    if f.bystanders.windows.is_empty() {
        f.expect_quiet("giving the clipboard up is not a local copy");
    } else {
        let reported = f.changes_while_quiet();
        eprintln!(
            "x11 test: note: with bystanders, reported after giving the clipboard up: {reported:?}"
        );
    }
    f.expect_free_clipboard();
}

#[test]
fn content_from_before_the_start_is_restored_but_not_reported() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    f.expect_quiet("what was copied before the start is old news");
    f.host.deliver(MIME_TEXT, b"freedrop-x11-test remote text");
    let id = f.offer(12, &[(MIME_TEXT, 29)]);
    assert_eq!(f.pasted_text().unwrap(), b"freedrop-x11-test remote text");
    f.clipboard.withdraw(&id).unwrap();
    assert_eq!(f.pasted_text().unwrap(), BASELINE.as_bytes());
    f.expect_quiet("offering and restoring are not local copies");
}

#[test]
fn offer_during_a_local_copy_keeps_that_copy_for_later() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    let local = "freedrop-x11-test local text copied just before an offer";
    // The application takes its time, so the offer arrives while the backend
    // is still reading what was copied.
    let copied = copy_slowly(
        &[("UTF8_STRING", local.as_bytes())],
        usize::MAX,
        Duration::from_millis(100),
    );
    wait_for_backend(&copied, f.bystanders, "TARGETS");
    f.host.deliver(MIME_TEXT, b"freedrop-x11-test remote text");
    let id = f.offer(13, &[(MIME_TEXT, 29)]);

    assert_ne!(f.app.owner(), copied.window);
    assert_eq!(f.pasted_text().unwrap(), b"freedrop-x11-test remote text");
    f.expect_quiet("a copy that lost against an offer is not announced");
    // But it is what comes back when the offer ends.
    f.clipboard.withdraw(&id).unwrap();
    assert_eq!(f.pasted_text().unwrap(), local.as_bytes());
}

#[test]
fn local_copy_replaces_an_offer() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    f.host.deliver(MIME_TEXT, b"freedrop-x11-test remote text");
    let id = f.offer(8, &[(MIME_TEXT, 29)]);

    let local = "freedrop-x11-test local text replacing an offer";
    let copied = copy(&[("UTF8_STRING", local.as_bytes())], usize::MAX);
    f.expect_change(&content(vec![ClipboardItem::text(local)]));
    let fetched = f.host.fetches().len();

    // The offer is gone: pasting gets the application's text, withdrawing
    // the offer does not touch the clipboard.
    f.clipboard.withdraw(&id).unwrap();
    assert_eq!(f.app.owner(), copied.window);
    assert_eq!(f.pasted_text().unwrap(), local.as_bytes());
    assert_eq!(f.host.fetches().len(), fetched);
    f.expect_quiet("withdrawing a replaced offer is not a local copy");
}

#[test]
fn commands_need_a_running_backend() {
    let Some(f) = fixture(MAX_BYTES) else { return };
    // Unknown offers are ignored.
    f.clipboard.withdraw(&OfferId([9; 16])).unwrap();
    // An offer with nothing the clipboard can hold is refused.
    let useless = RemoteOffer {
        id: OfferId([10; 16]),
        from: DeviceId::from_public_key(&[2; 32]),
        kinds: vec![OfferedKind {
            mime: "application/x-freedrop-test".into(),
            size: 1,
        }],
    };
    assert!(f.clipboard.offer(useless).is_err());

    let id = f.offer(11, &[(MIME_TEXT, 5)]);
    f.clipboard.stop();
    // Stopping gave the clipboard up...
    f.expect_free_clipboard();
    // ...and ends the backend, promptly.
    let started = Instant::now();
    assert!(f.clipboard.withdraw(&id).is_err());
    assert!(started.elapsed() < Duration::from_secs(1));
    f.clipboard.stop();

    // It can be started again.
    f.clipboard.start(f.host.clone()).unwrap();
    assert!(
        f.clipboard.start(f.host.clone()).is_err(),
        "already running"
    );
    let text = "freedrop-x11-test copied after a restart";
    let _copied = copy(&[("UTF8_STRING", text.as_bytes())], usize::MAX);
    f.expect_change(&content(vec![ClipboardItem::text(text)]));
}
