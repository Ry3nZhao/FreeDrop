use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use freedrop_core::Node;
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
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self { language: "auto".into(), tray_hint_shown: false, ble: None, ble_expiry: None }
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
