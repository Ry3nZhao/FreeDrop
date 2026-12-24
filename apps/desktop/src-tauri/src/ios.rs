//! iOS and iPadOS: the parts of the app that need UIKit, done by the Swift side of the Xcode
//! project (`gen/apple/Sources/FreeDrop/IosHost.swift`), and the C functions it calls back.
//!
//! The bridge is two plain C calls, like the JNI bridge on Android (`android.rs`):
//!
//! * Rust -> Swift: [`call`]`(kind, payload) -> String`. Swift installs the function with
//!   `freedrop_ios_set_host` from `main.mm`, before the Tauri app starts, so the static library
//!   has no undefined symbols. A result starting with `error:` is an error.
//! * Swift -> Rust: `freedrop_ios_event(kind, payload)` for app life-cycle and clipboard news,
//!   `freedrop_ios_clipboard_image` to fetch an image another device offers. Their prototypes
//!   are in `gen/apple/Sources/FreeDrop/freedrop-bridge.h`.
//!
//! Kinds Rust sends:
//!
//! | kind | payload | Swift does |
//! |------|---------|-----------|
//! | `device.name` | | returns `UIDevice.current.name` |
//! | `ui.take_share` | | returns what the share extension left (JSON `PendingShare`) or "" |
//! | `ui.open_received` | folder | opens the Files app on that folder |
//! | `ui.open_settings` | | opens FreeDrop's page in Settings (Local Network, Bluetooth, ...) |
//! | `bg.begin` / `bg.end` | | holds / releases a background task while transfers run |
//! | `notify` | JSON `{ title, body }` | posts a local notification, unless the app is in front |
//! | `clip.watch` | `1` / `0` | starts / stops looking for copies made on this device |
//! | `clip.set_text` | text | puts remote text on the pasteboard (marked as FreeDrop's) |
//! | `clip.set_image` | offer token | fetches the image with `freedrop_ios_clipboard_image`, puts it on the pasteboard |
//! | `clip.clear` | | removes FreeDrop's content from the pasteboard if it is still there |
//! | `wifi.join` | JSON `{ ssid, passphrase }` | joins that Wi-Fi network (`NEHotspotConfiguration`) |
//! | `wifi.release` | | forgets the network joined last |
//!
//! Kinds Swift sends: `foreground`, `background`, `share` (the share extension left something),
//! `clip.text` (text the user copied).

use std::collections::HashSet;
use std::ffi::{c_char, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use freedrop_clipboard::{AndroidClipboard, AndroidPort, LocalCopy};
use freedrop_core::clipboard::{ClipboardBackend, ClipboardHost, OfferId, RemoteOffer};
use freedrop_core::{Direction, Node, Transfer, TransferState};
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

type HostCall = unsafe extern "C" fn(kind: *const c_char, payload: *const c_char) -> *mut c_char;
type HostFree = unsafe extern "C" fn(text: *mut c_char);

static HOST: OnceLock<(HostCall, HostFree)> = OnceLock::new();
static APP: OnceLock<AppHandle> = OnceLock::new();
static CLIPBOARD: OnceLock<Arc<AndroidClipboard>> = OnceLock::new();
/// Transfers running now; a background task is held while there are any.
static ACTIVE: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Called by Swift (`main.mm`) before the app starts.
#[no_mangle]
pub extern "C" fn freedrop_ios_set_host(call: HostCall, free: HostFree) {
    let _ = HOST.set((call, free));
}

/// Calls the Swift side; see the module documentation for the kinds.
pub fn call(kind: &str, payload: &str) -> Result<String, String> {
    let (host_call, host_free) = HOST.get().ok_or("the iOS host is not installed")?;
    let kind = CString::new(kind).map_err(|e| e.to_string())?;
    let payload = CString::new(payload.replace('\0', "")).map_err(|e| e.to_string())?;
    // SAFETY: both strings are NUL-terminated and outlive the call; Swift returns either null or
    // a string from `strdup`, released with the matching function.
    let text = unsafe {
        let raw = host_call(kind.as_ptr(), payload.as_ptr());
        if raw.is_null() {
            return Ok(String::new());
        }
        let text = CStr::from_ptr(raw).to_string_lossy().into_owned();
        host_free(raw);
        text
    };
    match text.strip_prefix("error:") {
        Some(error) => Err(error.to_owned()),
        None => Ok(text),
    }
}

/// # Safety
///
/// `text` must be null or a NUL-terminated string.
unsafe fn string(text: *const c_char) -> String {
    if text.is_null() {
        return String::new();
    }
    CStr::from_ptr(text).to_string_lossy().into_owned()
}

/// Swift -> Rust: something happened on the UIKit side.
///
/// # Safety
///
/// Both arguments must be null or NUL-terminated strings.
#[no_mangle]
pub unsafe extern "C" fn freedrop_ios_event(kind: *const c_char, payload: *const c_char) {
    let kind = string(kind);
    let payload = string(payload);
    match kind.as_str() {
        // Bluetooth discovery "while the window is open" follows the app being in front.
        "foreground" => {
            crate::ble::set_window_open(true);
            freedrop_net::dnssd::set_suspended(false);
        }
        // iOS suspends the app shortly: stop announcing it, or others see a device that does
        // not answer. Transfers already running keep their connections.
        "background" => {
            crate::ble::set_window_open(false);
            freedrop_net::dnssd::set_suspended(true);
        }
        "share" => {
            if let Some(app) = APP.get() {
                // Same event (and `ui.take_share` request) as on Android; see stores/app.ts.
                let _ = app.emit("android_share", ());
            }
        }
        "clip.text" => {
            if let Some(clipboard) = CLIPBOARD.get().cloned() {
                // Not on the main thread, and not on a thread of the async runtime.
                std::thread::spawn(move || {
                    clipboard.local_copy(LocalCopy {
                        text: Some(payload),
                        png: None,
                        sensitive: false,
                    })
                });
            }
        }
        other => eprintln!("freedrop: unknown iOS event {other}"),
    }
}

/// Swift -> Rust: the PNG behind the clipboard offer `token`, fetched from the device that
/// offers it. Blocks; Swift calls it off the main thread. Returns null on failure, otherwise a
/// buffer of `*len` bytes to release with `freedrop_ios_free_bytes`.
///
/// # Safety
///
/// `token` must be a NUL-terminated string and `len` a valid pointer.
#[no_mangle]
pub unsafe extern "C" fn freedrop_ios_clipboard_image(
    token: *const c_char,
    len: *mut usize,
) -> *mut u8 {
    let token = string(token);
    let Some(clipboard) = CLIPBOARD.get() else {
        return std::ptr::null_mut();
    };
    match clipboard.read_image(&token) {
        Ok(bytes) => {
            let bytes = bytes.into_boxed_slice();
            *len = bytes.len();
            Box::into_raw(bytes).cast()
        }
        Err(err) => {
            eprintln!("freedrop: clipboard image {token}: {err}");
            std::ptr::null_mut()
        }
    }
}

/// Releases a buffer from `freedrop_ios_clipboard_image`.
///
/// # Safety
///
/// `bytes` and `len` must come from one call of `freedrop_ios_clipboard_image`.
#[no_mangle]
pub unsafe extern "C" fn freedrop_ios_free_bytes(bytes: *mut u8, len: usize) {
    if !bytes.is_null() {
        drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(
            bytes, len,
        )));
    }
}

/// Lets Swift-originated events reach the webview.
pub fn attach_app(app: AppHandle) {
    let _ = APP.set(app);
}

/// Where received files go: the app's Documents folder, which the Files app shows as
/// "On My iPhone / iPad > FreeDrop" (`UIFileSharingEnabled`, `LSSupportsOpeningDocumentsInPlace`).
/// The container's path changes when the app is reinstalled or updated, so this is worked out
/// at every start rather than stored.
pub fn documents_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/"))
        .join("Documents")
}

/// The device name for a new profile: what the user named the iPhone / iPad, as far as iOS
/// tells apps (since iOS 16 only the model, e.g. "iPhone", without a special entitlement).
pub fn first_device_name(data_dir: &Path) -> Option<String> {
    if data_dir.join("settings.json").exists() {
        return None;
    }
    call("device.name", "")
        .ok()
        .filter(|name| !name.trim().is_empty())
}

// ---------------------------------------------------------------------------- clipboard

struct Port;

impl AndroidPort for Port {
    fn set_text(&self, text: &str) -> Result<(), String> {
        call("clip.set_text", text).map(drop)
    }

    fn set_image(&self, token: &str) -> Result<(), String> {
        call("clip.set_image", token).map(drop)
    }

    fn clear_own(&self) {
        let _ = call("clip.clear", "");
    }
}

/// The Android clipboard logic (text fetched when announced, images through a token, copies
/// reported by the shell) with the pasteboard watched only while sharing is switched on: reading
/// the pasteboard makes iOS ask the user, so FreeDrop does not look at it otherwise.
struct IosClipboard(Arc<AndroidClipboard>);

impl ClipboardBackend for IosClipboard {
    fn name(&self) -> &'static str {
        "ios"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> freedrop_core::Result<()> {
        self.0.start(host)?;
        let _ = call("clip.watch", "1");
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> freedrop_core::Result<()> {
        self.0.offer(offer)
    }

    fn withdraw(&self, offer: &OfferId) -> freedrop_core::Result<()> {
        self.0.withdraw(offer)
    }

    fn stop(&self) {
        let _ = call("clip.watch", "0");
        self.0.stop();
    }
}

/// Attach the pasteboard to the node (the counterpart of `start_system_clipboard`).
pub fn start_clipboard(node: &Node) {
    let clipboard = CLIPBOARD
        .get_or_init(|| Arc::new(AndroidClipboard::new(Arc::new(Port))))
        .clone();
    if let Err(err) = node.clipboard_start(Arc::new(IosClipboard(clipboard))) {
        node.clipboard_mark_unsupported(err.to_string());
    }
}

// ---------------------------------------------------------------------------- transfers

/// iOS suspends an app a few seconds after it leaves the screen. While transfers run, ask for
/// the extra time iOS grants (about half a minute), and tell the user about requests and
/// finished receives with a notification when the app is not in front (Swift checks that).
pub fn transfer_updated(app: &AppHandle, t: &Transfer) {
    let active = matches!(
        t.state,
        TransferState::Waiting | TransferState::Transferring
    );
    let (was_busy, busy) = {
        let mut guard = ACTIVE.lock().unwrap();
        let set = guard.get_or_insert_with(HashSet::new);
        let was_busy = !set.is_empty();
        if active {
            set.insert(t.id.to_string());
        } else {
            set.remove(&t.id.to_string());
        }
        (was_busy, !set.is_empty())
    };
    if busy != was_busy {
        let _ = call(if busy { "bg.begin" } else { "bg.end" }, "");
    }
    let first_time = |id: &str| {
        app.try_state::<AppState>()
            .is_some_and(|state| state.notified.lock().unwrap().insert(id.to_owned()))
    };
    if t.direction == Direction::Receive
        && t.state == TransferState::Done
        && first_time(&t.id.to_string())
    {
        let zh = zh(app);
        let title = if zh {
            format!("已收到来自 {} 的内容", t.peer_name)
        } else {
            format!("Received from {}", t.peer_name)
        };
        notify(&title, &summary(t, zh));
    }
}

pub fn incoming_request(app: &AppHandle, t: &Transfer) {
    let zh = zh(app);
    let title = if zh {
        format!("{} 想给你发送", t.peer_name)
    } else {
        format!("{} wants to send you", t.peer_name)
    };
    notify(&title, &summary(t, zh));
}

fn zh(app: &AppHandle) -> bool {
    app.try_state::<AppState>()
        .is_some_and(|state| state.locale().starts_with("zh"))
}

fn summary(t: &Transfer, zh: bool) -> String {
    match t.items.as_slice() {
        [one] => one.name.clone(),
        many if zh => format!("{} 个项目", many.len()),
        many => format!("{} items", many.len()),
    }
}

fn notify(title: &str, body: &str) {
    let payload = serde_json::json!({ "title": title, "body": body }).to_string();
    if let Err(err) = call("notify", &payload) {
        eprintln!("freedrop: could not show notification: {err}");
    }
}

// ---------------------------------------------------------------------------- direct links

/// iOS has no Wi-Fi Direct, and apps cannot host a network. What an app can do is join a Wi-Fi
/// network it was told about (`NEHotspotConfiguration`; iOS asks the user once per network).
/// So for a device seen only over Bluetooth, the other side hosts (Windows: a Wi-Fi Direct
/// group in legacy mode; Android: a Wi-Fi Direct group) and the iPhone joins it like any
/// Wi-Fi network.
struct IosLink;

/// How long the joined network may take to hand out an address.
const JOIN_ADDRESS_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

impl freedrop_link::LinkDriver for IosLink {
    fn can_host(&self) -> bool {
        false
    }

    fn can_join(&self) -> bool {
        true
    }

    fn host(
        &self,
        _ssid: &str,
        _passphrase: &str,
    ) -> Result<freedrop_core::backend::HostedLink, String> {
        Err("iOS cannot host a network".into())
    }

    fn join(&self, credentials: &freedrop_core::link::LinkCredentials) -> Result<(), String> {
        let request =
            serde_json::json!({ "ssid": credentials.ssid, "passphrase": credentials.passphrase });
        call("wifi.join", &request.to_string())?;
        // Joined: wait for an address next to the host's.
        let host = *credentials.endpoint.ip();
        let deadline = std::time::Instant::now() + JOIN_ADDRESS_WAIT;
        while std::time::Instant::now() < deadline {
            if freedrop_link::local_ipv4()
                .iter()
                .any(|(ip, prefix)| freedrop_link::in_subnet(host, *ip, *prefix))
            {
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        Err(format!(
            "joined {} but got no address on it",
            credentials.ssid
        ))
    }

    fn release(&self) {
        let _ = call("wifi.release", "");
    }
}

pub fn link() -> Arc<dyn freedrop_core::backend::Link> {
    Arc::new(freedrop_link::BridgedLink::new(Arc::new(IosLink)))
}
