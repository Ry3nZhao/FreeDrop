use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use freedrop_core::external::ProtocolId;
use freedrop_core::Node;
use freedrop_interop::switch::Switchable;
use serde::{Deserialize, Serialize};

/// Preferences the core library does not know about (it only stores device name, download
/// directory and the clipboard switch). Persisted next to the core's files as `ui.json`.
#[derive(Serialize, Deserialize, Clone)]
pub struct UiPrefs {
    /// "auto" | "zh-CN" | "en"
    pub language: String,
    /// Desktop: the "still running in the notification area" notice was shown once already.
    #[serde(default)]
    pub tray_hint_shown: bool,
    /// Bluetooth LE discovery: "off" | "window" | "always"; absent until the user chose (see `ble.rs`).
    #[serde(default)]
    pub ble: Option<String>,
    /// Seconds of silence after which a device seen over Bluetooth is dropped; 0 = never.
    #[serde(default)]
    pub ble_expiry: Option<u32>,
    /// Check for updates once a day; absent until the user answered the first-start question.
    #[serde(default)]
    pub update_check: Option<bool>,
    /// Download updates by themselves and install them when the app quits (desktop), or
    /// download them on an unmetered network (Android).
    #[serde(default)]
    pub update_auto: bool,
    /// Beta channel: prereleases too.
    #[serde(default)]
    pub update_beta: bool,
    /// epoch ms of the last completed update check
    #[serde(default)]
    pub update_last_check: u64,
    /// A version the user does not want to be reminded of.
    #[serde(default)]
    pub update_skip: Option<String>,
    /// The version a notification was already shown for.
    #[serde(default)]
    pub update_notified: Option<String>,
    /// Other vendors' protocols the user switched on (LocalSend, Quick Share, ...). Absent means
    /// off: every one of them is off until the user turns it on (`docs/INTEROP.md` section 1).
    #[serde(default)]
    pub protocols: BTreeMap<ProtocolId, bool>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            language: "auto".into(),
            tray_hint_shown: false,
            ble: None,
            ble_expiry: None,
            update_check: None,
            update_auto: false,
            update_beta: false,
            update_last_check: 0,
            update_skip: None,
            update_notified: None,
            protocols: BTreeMap::new(),
        }
    }
}

pub struct AppState {
    pub node: Node,
    pub data_dir: PathBuf,
    pub prefs: Mutex<UiPrefs>,
    /// Language the UI currently shows ("zh-CN" | "en"); used for tray and notification texts.
    pub locale: Mutex<String>,
    /// Transfers we already raised a "received" notification for (desktop; Android notifies natively).
    #[cfg_attr(not(desktop), allow(dead_code))]
    pub notified: Mutex<HashSet<String>>,
    /// The switches in front of the other vendors' protocols handed to the node (desktop).
    pub protocols: Vec<Arc<Switchable>>,
    /// A Xiaomi sign-in waiting for the phone's confirmation.
    pub xiaomi_login: Mutex<Option<Arc<freedrop_interop::xiaomi::Login>>>,
}

impl AppState {
    pub fn new(node: Node, data_dir: PathBuf) -> Self {
        let prefs = load_prefs(&data_dir);
        Self {
            node,
            data_dir,
            prefs: Mutex::new(prefs),
            locale: Mutex::new("en".into()),
            notified: Mutex::new(HashSet::new()),
            protocols: Vec::new(),
            xiaomi_login: Mutex::new(None),
        }
    }

    pub fn save_prefs(&self) -> std::io::Result<()> {
        let prefs = self.prefs.lock().unwrap().clone();
        let json = serde_json::to_vec_pretty(&prefs).map_err(std::io::Error::other)?;
        std::fs::write(self.data_dir.join("ui.json"), json)
    }

    #[cfg_attr(not(desktop), allow(dead_code))]
    pub fn locale(&self) -> String {
        self.locale.lock().unwrap().clone()
    }
}

pub fn load_prefs(dir: &Path) -> UiPrefs {
    std::fs::read(dir.join("ui.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}
