//! Windows clipboard backend.
//!
//! A hidden message-only window on its own thread does all the work:
//!
//! * `AddClipboardFormatListener` tells it when the clipboard changes.
//!   Changes made by anyone but this window are read (text, image) and
//!   reported as local copies; content carrying one of the "do not record"
//!   formats that password managers set is reported as sensitive.
//! * A remote offer is placed with **delayed rendering**: the window takes
//!   clipboard ownership and registers the formats with a null handle. Only
//!   when an application pastes does Windows send `WM_RENDERFORMAT`, and only
//!   then is the content fetched from the other device.
//! * Before the first offer replaces the user's own clipboard content, every
//!   memory-backed format on the clipboard is saved; it is put back when the
//!   offer is withdrawn or expires.
//!
//! All `unsafe` in this crate lives in this file.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ptr;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    RemoteOffer, SkipReason,
};
use freedrop_core::{Error, Result};
use tracing::{debug, info, warn};
use windows_sys::Win32::Foundation::{
    CloseHandle, GlobalFree, HANDLE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, EnumClipboardFormats,
    GetClipboardData, GetClipboardOwner, GetOpenClipboardWindow, IsClipboardFormatAvailable,
    OpenClipboard, RegisterClipboardFormatW, RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowThreadProcessId, HWND_MESSAGE, KillTimer, MSG, PostMessageW, PostQuitMessage,
    RegisterClassW, SetTimer, WM_APP, WM_CLIPBOARDUPDATE, WM_DESTROY, WM_DESTROYCLIPBOARD,
    WM_RENDERALLFORMATS, WM_RENDERFORMAT, WM_TIMER, WNDCLASSW,
};

use crate::{SetupError, convert};

const CF_BITMAP: u32 = 2;
const CF_METAFILEPICT: u32 = 3;
const CF_DIB: u32 = 8;
const CF_PALETTE: u32 = 9;
const CF_UNICODETEXT: u32 = 13;
const CF_ENHMETAFILE: u32 = 14;
const CF_DIBV5: u32 = 17;

/// Posted to the window when commands are waiting in the queue.
const WM_COMMANDS: u32 = WM_APP + 1;
const TIMER_READ: usize = 1;
/// Applications often write the clipboard in several steps; wait for quiet.
const DEBOUNCE_MS: u32 = 60;
/// Upper bound for the saved copy of the user's own clipboard content.
const SNAPSHOT_LIMIT: usize = 64 * 1024 * 1024;
/// Largest raw bitmap that is converted to PNG at all.
const DIB_LIMIT: usize = 256 * 1024 * 1024;
/// How long callers wait for the window thread (which may itself be waiting
/// for a paste to be served by another device).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

fn register_format(name: &str) -> u32 {
    let name = wide(name);
    // SAFETY: `name` is a valid NUL terminated UTF-16 string.
    unsafe { RegisterClipboardFormatW(name.as_ptr()) }
}

/// Registered clipboard formats used by the backend.
#[derive(Clone, Copy)]
struct Formats {
    png: u32,
    /// Presence means: clipboard monitors must ignore this content.
    exclude: u32,
    /// DWORD 0 means: keep out of the clipboard history.
    history: u32,
    /// DWORD 0 means: do not upload to other devices.
    cloud: u32,
}

impl Formats {
    fn register() -> Self {
        Formats {
            png: register_format("PNG"),
            exclude: register_format("ExcludeClipboardContentFromMonitorProcessing"),
            history: register_format("CanIncludeInClipboardHistory"),
            cloud: register_format("CanUploadToCloudClipboard"),
        }
    }
}

/// The clipboard, opened; closed again on drop.
struct Opened;

impl Opened {
    /// Other programs hold the clipboard for short moments, so retry.
    fn open(owner: HWND) -> Option<Opened> {
        for _ in 0..25 {
            // SAFETY: `owner` is either null or a window of this thread.
            if unsafe { OpenClipboard(owner) } != 0 {
                return Some(Opened);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        None
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: this thread opened the clipboard.
        unsafe {
            CloseClipboard();
        }
    }
}

/// Copy the bytes of a global memory object.
fn read_global(handle: HANDLE) -> Option<Vec<u8>> {
    if handle.is_null() {
        return None;
    }
    // SAFETY: `handle` came from GetClipboardData for a memory-backed format
    // while the clipboard is open; GlobalSize/GlobalLock validate it and the
    // slice covers exactly the locked block, which is copied before unlock.
    unsafe {
        let size = GlobalSize(handle);
        if size == 0 {
            return None;
        }
        let pointer = GlobalLock(handle) as *const u8;
        if pointer.is_null() {
            return None;
        }
        let data = std::slice::from_raw_parts(pointer, size).to_vec();
        GlobalUnlock(handle);
        Some(data)
    }
}

/// Put `bytes` on the (open, owned) clipboard as `format`.
fn set_data(format: u32, bytes: &[u8]) -> bool {
    // SAFETY: the block is allocated with at least `bytes.len()` bytes and
    // written within bounds; ownership passes to the system on success and
    // the block is freed here on failure.
    unsafe {
        let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
        if handle.is_null() {
            return false;
        }
        let pointer = GlobalLock(handle) as *mut u8;
        if pointer.is_null() {
            GlobalFree(handle);
            return false;
        }
        ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
        GlobalUnlock(handle);
        if SetClipboardData(format, handle).is_null() {
            GlobalFree(handle);
            return false;
        }
        true
    }
}

fn get_data(format: u32) -> Option<Vec<u8>> {
    // SAFETY: plain query; the caller holds the clipboard open.
    read_global(unsafe { GetClipboardData(format) })
}

fn available(format: u32) -> bool {
    // SAFETY: plain query without preconditions.
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

/// Is the DWORD stored under `format` zero?
fn flag_is_zero(format: u32) -> bool {
    available(format) && get_data(format).is_some_and(|data| data.len() >= 4 && data[..4] == [0; 4])
}

fn utf16_bytes(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|unit| unit.to_le_bytes()).collect()
}

fn utf16_units(bytes: &[u8]) -> Vec<u16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect()
}

/// Programs that pasted from a remote offer, most recent last (diagnostics).
static REQUESTERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Name of the program that has the clipboard open right now, i.e. the one
/// that is pasting. Shown in logs so that a clipboard manager which pulls
/// content eagerly can be identified.
fn requester() -> String {
    // SAFETY: plain queries; the buffer is passed with its length and the
    // process handle is closed before returning.
    unsafe {
        let window = GetOpenClipboardWindow();
        if window.is_null() {
            return "an unknown program".into();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, &mut pid);
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return format!("process {pid}");
        }
        let mut buffer = [0u16; 520];
        let mut len = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, buffer.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return format!("process {pid}");
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]);
        path.rsplit('\\').next().unwrap_or(&path).to_string()
    }
}

/// Formats whose handles are not global memory and cannot be copied.
fn is_handle_format(format: u32) -> bool {
    matches!(format, CF_BITMAP | CF_METAFILEPICT | CF_PALETTE | CF_ENHMETAFILE)
        || (0x0080..=0x008E).contains(&format) // owner display and DSP formats
        || (0x0200..=0x03FF).contains(&format) // private and GDI object ranges
}

struct ActiveOffer {
    offer: RemoteOffer,
    /// Canonical content fetched so far, by MIME type.
    cache: HashMap<&'static str, Vec<u8>>,
}

enum Command {
    Offer(RemoteOffer, mpsc::Sender<Result<()>>),
    Withdraw(OfferId, mpsc::Sender<Result<()>>),
    Stop,
}

struct Shared {
    /// The window handle while the thread runs, else 0.
    hwnd: AtomicIsize,
    commands: Mutex<VecDeque<Command>>,
}

struct WindowState {
    hwnd: HWND,
    host: Arc<dyn ClipboardHost>,
    shared: Arc<Shared>,
    formats: Formats,
    offer: Option<ActiveOffer>,
    /// The user's clipboard content from before the offer.
    saved: Option<Vec<(u32, Vec<u8>)>>,
}

thread_local! {
    static STATE: RefCell<Option<WindowState>> = const { RefCell::new(None) };
    /// Set while this thread rewrites the clipboard itself, so that the
    /// `WM_DESTROYCLIPBOARD` this causes is not mistaken for losing it.
    static OWN_UPDATE: Cell<bool> = const { Cell::new(false) };
}

/// Run `action` on the window state unless it is already in use further up
/// the stack (window procedures can be re-entered).
fn with_state<R>(action: impl FnOnce(&mut WindowState) -> R) -> Option<R> {
    STATE.with(|cell| {
        let mut guard = cell.try_borrow_mut().ok()?;
        guard.as_mut().map(action)
    })
}

impl WindowState {
    fn owns_clipboard(&self) -> bool {
        // SAFETY: plain query without preconditions.
        unsafe { GetClipboardOwner() == self.hwnd }
    }

    /// The clipboard changed and things have settled.
    fn clipboard_changed(&mut self) {
        if self.owns_clipboard() {
            // Our own offer or restore: never report those.
            return;
        }
        self.offer = None;
        self.saved = None;
        let change = self.read_local();
        debug!("local clipboard change: {change:?}");
        self.host.local_change(change);
    }

    /// Read what the user copied, in canonical types.
    fn read_local(&self) -> LocalChange {
        let Some(_open) = Opened::open(self.hwnd) else {
            warn!("the clipboard is locked by another program; change skipped");
            return LocalChange::Skipped(SkipReason::Unsupported);
        };
        // SAFETY: plain query; the clipboard is open.
        if unsafe { EnumClipboardFormats(0) } == 0 {
            return LocalChange::Skipped(SkipReason::Empty);
        }
        if available(self.formats.exclude)
            || flag_is_zero(self.formats.history)
            || flag_is_zero(self.formats.cloud)
        {
            return LocalChange::Skipped(SkipReason::Sensitive);
        }
        let limit = self.host.max_bytes();
        let mut items = Vec::new();
        if let Some(raw) = get_data(CF_UNICODETEXT) {
            let text = convert::text_from_utf16(&utf16_units(&raw));
            if !text.is_empty() {
                items.push(ClipboardItem::text(&text));
            }
        }
        let png = match get_data(self.formats.png).filter(|data| convert::is_png(data)) {
            Some(png) => Some(png),
            None => [CF_DIBV5, CF_DIB]
                .into_iter()
                .filter(|format| available(*format))
                .find_map(get_data)
                .filter(|dib| dib.len() <= DIB_LIMIT)
                .and_then(|dib| convert::dib_to_png(&dib)),
        };
        if let Some(png) = png {
            items.push(ClipboardItem::png(png));
        }
        if items.is_empty() {
            return LocalChange::Skipped(SkipReason::Unsupported);
        }
        let total: u64 = items.iter().map(|item| item.data.len() as u64).sum();
        if total > limit {
            return LocalChange::Skipped(SkipReason::TooLarge);
        }
        LocalChange::Content(items)
    }

    /// Copy every memory-backed format currently on the clipboard.
    fn snapshot(&self) -> Option<Vec<(u32, Vec<u8>)>> {
        let _open = Opened::open(self.hwnd)?;
        let mut saved = Vec::new();
        let mut total = 0usize;
        let mut format = 0u32;
        loop {
            // SAFETY: plain enumeration; the clipboard is open.
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                break;
            }
            if is_handle_format(format) {
                continue;
            }
            if let Some(data) = get_data(format) {
                total += data.len();
                if total > SNAPSHOT_LIMIT {
                    debug!("local clipboard content is too large to keep; it will not be restored");
                    return None;
                }
                saved.push((format, data));
            }
        }
        Some(saved)
    }

    /// Take the clipboard and promise the offered formats.
    fn place_offer(&mut self, offer: RemoteOffer) -> Result<()> {
        if self.offer.is_none() || !self.owns_clipboard() {
            self.saved = self.snapshot();
        }
        OWN_UPDATE.set(true);
        let placed = (|| {
            let _open = Opened::open(self.hwnd).ok_or_else(|| {
                Error::InvalidState("the clipboard is locked by another program".into())
            })?;
            // SAFETY: the clipboard is open with our window as the new owner;
            // a null handle registers a format for delayed rendering.
            unsafe {
                if EmptyClipboard() == 0 {
                    return Err(Error::InvalidState(
                        "cannot take ownership of the clipboard".into(),
                    ));
                }
                for kind in &offer.kinds {
                    match kind.mime.as_str() {
                        MIME_TEXT => {
                            SetClipboardData(CF_UNICODETEXT, ptr::null_mut());
                        }
                        MIME_PNG => {
                            SetClipboardData(self.formats.png, ptr::null_mut());
                            SetClipboardData(CF_DIBV5, ptr::null_mut());
                        }
                        _ => {}
                    }
                }
            }
            // Keep clipboard history and cloud sync from pulling the content
            // right away (that would defeat fetching on paste) and from
            // forwarding it once more.
            set_data(self.formats.exclude, &[0]);
            set_data(self.formats.history, &0u32.to_le_bytes());
            set_data(self.formats.cloud, &0u32.to_le_bytes());
            Ok(())
        })();
        OWN_UPDATE.set(false);
        placed?;
        debug!("remote offer {:?} placed with delayed rendering", offer.id);
        self.offer = Some(ActiveOffer {
            offer,
            cache: HashMap::new(),
        });
        Ok(())
    }

    /// `WM_RENDERFORMAT`: an application is pasting `format` right now.
    fn render(&mut self, format: u32) {
        let Some(active) = self.offer.as_mut() else {
            return;
        };
        let mime = if format == CF_UNICODETEXT {
            MIME_TEXT
        } else if format == self.formats.png || format == CF_DIBV5 || format == CF_DIB {
            MIME_PNG
        } else {
            return;
        };
        if !active.offer.kinds.iter().any(|kind| kind.mime == mime) {
            return;
        }
        if !active.cache.contains_key(mime) {
            let started = Instant::now();
            let program = requester();
            info!("paste by {program} ({mime}): fetching from the other device now");
            if let Ok(mut log) = REQUESTERS.lock() {
                log.push(program);
                let excess = log.len().saturating_sub(32);
                log.drain(..excess);
            }
            match self.host.fetch(&active.offer.id, mime) {
                Ok(data) => {
                    info!(
                        "paste: received {} bytes in {:?}",
                        data.len(),
                        started.elapsed()
                    );
                    active.cache.insert(mime, data);
                }
                Err(err) => {
                    warn!("paste: could not fetch clipboard content: {err}");
                    return;
                }
            }
        }
        let content = &active.cache[mime];
        let bytes = if format == CF_UNICODETEXT {
            Some(utf16_bytes(&convert::utf16_from_text(content)))
        } else if format == self.formats.png {
            Some(content.clone())
        } else {
            convert::png_to_dibv5(content)
        };
        // The clipboard must not be opened here; the system holds it for us.
        match bytes {
            Some(bytes) => {
                if !set_data(format, &bytes) {
                    warn!("paste: could not hand the content to the clipboard");
                }
            }
            None => warn!("paste: the received image could not be converted"),
        }
    }

    /// End an offer and bring the user's own content back.
    fn withdraw(&mut self, id: &OfferId) {
        if self
            .offer
            .as_ref()
            .is_none_or(|active| active.offer.id != *id)
        {
            return;
        }
        self.offer = None;
        let saved = self.saved.take();
        if !self.owns_clipboard() {
            return;
        }
        OWN_UPDATE.set(true);
        if let Some(_open) = Opened::open(self.hwnd) {
            // SAFETY: the clipboard is open with our window as owner.
            unsafe {
                EmptyClipboard();
            }
            for (format, data) in saved.unwrap_or_default() {
                set_data(format, &data);
            }
            debug!("remote offer {id:?} withdrawn, local clipboard restored");
        }
        OWN_UPDATE.set(false);
    }

    /// Another program emptied the clipboard: our offer is history.
    fn lost_ownership(&mut self) {
        self.offer = None;
        self.saved = None;
    }

    /// `WM_RENDERALLFORMATS`: the window is going away while promises are
    /// outstanding. Do not leave formats behind that nobody can render.
    fn abandon(&mut self) {
        self.saved = None;
        // Without an active offer whatever we own is real data (restored
        // user content) and must stay.
        if self.offer.take().is_none() || !self.owns_clipboard() {
            return;
        }
        OWN_UPDATE.set(true);
        if let Some(_open) = Opened::open(self.hwnd) {
            // SAFETY: the clipboard is open with our window as owner.
            unsafe {
                EmptyClipboard();
            }
        }
        OWN_UPDATE.set(false);
    }

    /// Process queued commands. Returns true if the window should close.
    fn run_commands(&mut self) -> bool {
        loop {
            let command = self
                .shared
                .commands
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .pop_front();
            match command {
                None => return false,
                Some(Command::Offer(offer, reply)) => {
                    let _ = reply.send(self.place_offer(offer));
                }
                Some(Command::Withdraw(id, reply)) => {
                    self.withdraw(&id);
                    let _ = reply.send(Ok(()));
                }
                Some(Command::Stop) => {
                    if let Some(id) = self.offer.as_ref().map(|active| active.offer.id) {
                        self.withdraw(&id);
                    }
                    // SAFETY: our own window.
                    unsafe {
                        RemoveClipboardFormatListener(self.hwnd);
                    }
                    return true;
                }
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_CLIPBOARDUPDATE => {
            // SAFETY: timer on our own window; no callback.
            unsafe {
                SetTimer(hwnd, TIMER_READ, DEBOUNCE_MS, None);
            }
            0
        }
        WM_TIMER if wparam == TIMER_READ => {
            // SAFETY: stops the timer set above.
            unsafe {
                KillTimer(hwnd, TIMER_READ);
            }
            with_state(WindowState::clipboard_changed);
            0
        }
        WM_RENDERFORMAT => {
            with_state(|state| state.render(wparam as u32));
            0
        }
        WM_RENDERALLFORMATS => {
            with_state(WindowState::abandon);
            0
        }
        WM_DESTROYCLIPBOARD => {
            if !OWN_UPDATE.get() {
                with_state(WindowState::lost_ownership);
            }
            0
        }
        WM_COMMANDS => {
            if with_state(WindowState::run_commands) == Some(true) {
                // SAFETY: destroying our own window from its thread.
                unsafe {
                    DestroyWindow(hwnd);
                }
            }
            0
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe {
                PostQuitMessage(0);
            }
            0
        }
        // SAFETY: default processing with the arguments we were given.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn window_thread(
    shared: Arc<Shared>,
    host: Arc<dyn ClipboardHost>,
    ready: mpsc::Sender<std::result::Result<(), String>>,
) {
    let class_name = wide("FreeDropClipboardWindow");
    // SAFETY: standard window class registration and creation; all pointers
    // outlive the calls, the window procedure has the required signature.
    let hwnd = unsafe {
        let instance = GetModuleHandleW(ptr::null());
        let class = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: ptr::null_mut(),
            hCursor: ptr::null_mut(),
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        // Fails harmlessly when the class exists from an earlier start.
        RegisterClassW(&class);
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            class_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            ptr::null_mut(),
            instance,
            ptr::null(),
        )
    };
    if hwnd.is_null() {
        let _ = ready.send(Err("cannot create the clipboard window".into()));
        return;
    }
    STATE.with(|cell| {
        *cell.borrow_mut() = Some(WindowState {
            hwnd,
            host,
            shared: shared.clone(),
            formats: Formats::register(),
            offer: None,
            saved: None,
        });
    });
    // SAFETY: our own window.
    if unsafe { AddClipboardFormatListener(hwnd) } == 0 {
        STATE.with(|cell| *cell.borrow_mut() = None);
        // SAFETY: our own window.
        unsafe {
            DestroyWindow(hwnd);
        }
        let _ = ready.send(Err("cannot listen for clipboard changes".into()));
        return;
    }
    shared.hwnd.store(hwnd as isize, Ordering::SeqCst);
    let _ = ready.send(Ok(()));

    let mut message = MSG::default();
    // SAFETY: standard message loop for this thread's windows.
    unsafe {
        while GetMessageW(&mut message, ptr::null_mut(), 0, 0) > 0 {
            DispatchMessageW(&message);
        }
    }
    shared.hwnd.store(0, Ordering::SeqCst);
    STATE.with(|cell| *cell.borrow_mut() = None);
}

/// The Windows clipboard.
pub struct WindowsClipboard {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl WindowsClipboard {
    pub fn new() -> std::result::Result<Self, SetupError> {
        Ok(WindowsClipboard {
            shared: Arc::new(Shared {
                hwnd: AtomicIsize::new(0),
                commands: Mutex::new(VecDeque::new()),
            }),
            thread: Mutex::new(None),
        })
    }

    fn post(&self, command: Command) -> Result<()> {
        let hwnd = self.shared.hwnd.load(Ordering::SeqCst);
        if hwnd == 0 {
            return Err(Error::InvalidState(
                "the clipboard backend is not running".into(),
            ));
        }
        self.shared
            .commands
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back(command);
        // SAFETY: posting a private message to our own window; if the window
        // is gone the call simply fails.
        if unsafe { PostMessageW(hwnd as HWND, WM_COMMANDS, 0, 0) } == 0 {
            return Err(Error::InvalidState("the clipboard window is gone".into()));
        }
        Ok(())
    }

    fn call(&self, make: impl FnOnce(mpsc::Sender<Result<()>>) -> Command) -> Result<()> {
        let (reply, answer) = mpsc::channel();
        self.post(make(reply))?;
        answer
            .recv_timeout(COMMAND_TIMEOUT)
            .map_err(|_| Error::Timeout)?
    }
}

impl ClipboardBackend for WindowsClipboard {
    fn name(&self) -> &'static str {
        "windows"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(|p| p.into_inner());
        if thread.is_some() {
            return Err(Error::InvalidState(
                "the clipboard backend is already running".into(),
            ));
        }
        let (ready, started) = mpsc::channel();
        let shared = self.shared.clone();
        let handle = std::thread::Builder::new()
            .name("freedrop-clipboard".into())
            .spawn(move || window_thread(shared, host, ready))?;
        match started.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => {
                *thread = Some(handle);
                Ok(())
            }
            Ok(Err(reason)) => Err(Error::InvalidState(reason)),
            Err(_) => Err(Error::Timeout),
        }
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        self.call(|reply| Command::Offer(offer, reply))
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        let id = *offer;
        self.call(|reply| Command::Withdraw(id, reply))
    }

    fn stop(&self) {
        let handle = self.thread.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(handle) = handle {
            let _ = self.post(Command::Stop);
            let _ = handle.join();
        }
    }
}

impl Drop for WindowsClipboard {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Plays "some other application" using the clipboard. For tests and
/// diagnostics; not part of the backend.
#[doc(hidden)]
pub mod testing {
    use super::*;

    fn write(fill: impl FnOnce(&Formats)) -> bool {
        let Some(_open) = Opened::open(ptr::null_mut()) else {
            return false;
        };
        // SAFETY: the clipboard is open.
        unsafe {
            EmptyClipboard();
        }
        fill(&Formats::register());
        true
    }

    /// Copy text like an application; `private` adds the marker password
    /// managers use.
    pub fn copy_text(text: &str, private: bool) -> bool {
        write(|formats| {
            set_data(
                CF_UNICODETEXT,
                &utf16_bytes(&convert::utf16_from_text(text.as_bytes())),
            );
            if private {
                set_data(formats.exclude, &[0]);
            }
        })
    }

    /// Copy an image like an application that only provides a bitmap.
    pub fn copy_png_as_dib(png: &[u8]) -> bool {
        let Some(dib) = convert::png_to_dibv5(png) else {
            return false;
        };
        write(|_| {
            set_data(CF_DIBV5, &dib);
        })
    }

    /// Programs that triggered a fetch so far in this process.
    pub fn requesters() -> Vec<String> {
        REQUESTERS.lock().map(|log| log.clone()).unwrap_or_default()
    }

    /// Is text / an image available, without pasting it?
    pub fn offers() -> (bool, bool) {
        let formats = Formats::register();
        (
            available(CF_UNICODETEXT),
            available(formats.png) || available(CF_DIBV5) || available(CF_DIB),
        )
    }

    /// Paste text like an application.
    pub fn paste_text() -> Option<String> {
        let _open = Opened::open(ptr::null_mut())?;
        get_data(CF_UNICODETEXT).map(|raw| convert::text_from_utf16(&utf16_units(&raw)))
    }

    /// Paste an image through the PNG format.
    pub fn paste_png() -> Option<Vec<u8>> {
        let _open = Opened::open(ptr::null_mut())?;
        get_data(Formats::register().png)
    }

    /// Paste an image through the classic bitmap format (which Windows
    /// derives from what the owner provides), converted to PNG.
    pub fn paste_dib_as_png() -> Option<Vec<u8>> {
        let _open = Opened::open(ptr::null_mut())?;
        get_data(CF_DIB).and_then(|dib| convert::dib_to_png(&dib))
    }
}
