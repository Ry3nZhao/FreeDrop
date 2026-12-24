//! Bluetooth LE discovery as the user set it up (Settings → Bluetooth discovery).
//!
//! Three modes, stored in `ui.json`:
//!
//!   "off"     the radio is left alone (default)
//!   "window"  on while the FreeDrop window is open
//!   "always"  on for as long as FreeDrop runs (tray / background service); not offered on iOS,
//!             which suspends the app soon after it leaves the screen
//!
//! plus the time after which a device that went silent is dropped from the list.
//!
//! The node gets its Bluetooth backend once, at start, behind a switch (`freedrop_ble::Gated`).
//! This module owns the other end of that switch, so a change in the settings or the window
//! coming and going takes effect at once, without restarting anything. On Android the node is
//! started by the application class before any window or `AppState` exists, hence the static.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use freedrop_ble::BleControl;

use crate::state::UiPrefs;

pub const DEFAULT_MODE: &str = "off";
/// Seconds; 0 keeps devices until they turn out to be unreachable.
pub const DEFAULT_EXPIRY: u32 = 30;

pub fn valid_mode(mode: &str) -> bool {
    matches!(mode, "off" | "window" | "always")
}

pub fn valid_expiry(seconds: u32) -> bool {
    matches!(seconds, 0 | 15 | 30 | 60)
}

/// Is there a Bluetooth backend for this platform at all?
pub fn supported() -> bool {
    cfg!(any(
        windows,
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "ios"
    ))
}

struct Policy {
    control: BleControl,
    mode: Mutex<String>,
    expiry: AtomicU32,
    window: AtomicBool,
    /// Expiry time last written to the log (`u32::MAX`: nothing logged yet).
    logged: AtomicU32,
}

static POLICY: OnceLock<Policy> = OnceLock::new();

impl Policy {
    fn apply(&self) {
        let active = match self.mode.lock().unwrap().as_str() {
            "always" => true,
            "window" => self.window.load(Ordering::SeqCst),
            _ => false,
        };
        let expiry = self.expiry.load(Ordering::SeqCst);
        let expiry_changed = self.logged.swap(expiry, Ordering::SeqCst) != expiry;
        if supported() && (self.control.is_active() != active || expiry_changed) {
            eprintln!("freedrop: bluetooth discovery {} (drop silent devices after {expiry} s; 0 = never)", if active { "on" } else { "off" });
        }
        self.control.set_active(active);
        self.control
            .set_expiry((expiry > 0).then(|| Duration::from_secs(expiry.into())));
    }
}

/// Before the node is started: take the stored settings and return the switch to start the
/// node with. `legacy_on` is the pre-settings Android debugging flag; it only counts while the
/// user has not chosen a mode.
pub fn init(prefs: &UiPrefs, legacy_on: bool, window_open: bool) -> BleControl {
    let mode = match prefs.ble.as_deref() {
        Some(mode) if valid_mode(mode) => mode,
        _ if legacy_on => "always",
        _ => DEFAULT_MODE,
    };
    let expiry = prefs
        .ble_expiry
        .filter(|&seconds| valid_expiry(seconds))
        .unwrap_or(DEFAULT_EXPIRY);
    let policy = POLICY.get_or_init(|| Policy {
        control: BleControl::new(),
        mode: Mutex::new(mode.to_owned()),
        expiry: AtomicU32::new(expiry),
        window: AtomicBool::new(window_open),
        logged: AtomicU32::new(u32::MAX),
    });
    policy.apply();
    policy.control.clone()
}

pub fn mode() -> String {
    POLICY.get().map_or_else(
        || DEFAULT_MODE.to_owned(),
        |p| p.mode.lock().unwrap().clone(),
    )
}

pub fn expiry() -> u32 {
    POLICY
        .get()
        .map_or(DEFAULT_EXPIRY, |p| p.expiry.load(Ordering::SeqCst))
}

pub fn set_mode(mode: &str) {
    if let Some(policy) = POLICY.get() {
        *policy.mode.lock().unwrap() = mode.to_owned();
        policy.apply();
    }
}

pub fn set_expiry(seconds: u32) {
    if let Some(policy) = POLICY.get() {
        policy.expiry.store(seconds, Ordering::SeqCst);
        policy.apply();
    }
}

/// The window was opened (shown) or closed (hidden to the tray / left on Android).
pub fn set_window_open(open: bool) {
    if let Some(policy) = POLICY.get() {
        if policy.window.swap(open, Ordering::SeqCst) != open {
            policy.apply();
        }
    }
}
