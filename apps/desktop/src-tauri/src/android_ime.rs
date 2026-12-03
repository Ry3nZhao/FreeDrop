//! The keyboard's settings as the main process sees them. The keyboard itself runs in its own
//! `:ime` process (`libfreedrop_ime.so`, docs/IME-BRIDGE.md); the two share only `config.json`,
//! whose format belongs to `freedrop_keyboard::config`. Used by FreeDrop's settings page (the
//! `ime_*` commands) and by the clipboard bridge (`Native.toCore("ime_relay")`).

use std::path::PathBuf;

use freedrop_keyboard::config::{self, Config};
use serde_json::Value;

/// (settings directory `filesDir/ime`, keyboard data directory `noBackupFilesDir/ime`).
fn dirs() -> Result<(PathBuf, PathBuf), String> {
    // The core's data directory is `filesDir/core`.
    let core = crate::android::data_dir().ok_or("FreeDrop has not started yet")?;
    let files = core.parent().ok_or("unexpected data directory")?;
    let app = files.parent().ok_or("unexpected data directory")?;
    Ok((files.join("ime"), app.join("no_backup").join("ime")))
}

pub fn get() -> Result<Config, String> {
    Ok(config::load_config(&dirs()?.0))
}

/// Applies the fields of `patch` (same names as `config.json`) and returns the new settings.
pub fn set(patch: Value) -> Result<Config, String> {
    let (dir, _) = dirs()?;
    let mut value = serde_json::to_value(config::load_config(&dir)).map_err(|e| e.to_string())?;
    let (Value::Object(target), Value::Object(fields)) = (&mut value, patch) else {
        return Err("expected an object".into());
    };
    for (k, v) in fields {
        // Clearing goes through `clear`, which also deletes the files.
        if k != "clear_generation" && target.contains_key(&k) {
            target.insert(k, v);
        }
    }
    let new: Config = serde_json::from_value(value).map_err(|e| format!("invalid setting: {e}"))?;
    config::save_config(&dir, &new).map_err(|e| e.to_string())?;
    Ok(new)
}

/// Deletes what the keyboard learned (words and touch habits); a running keyboard drops its copy
/// in memory when it next reads the settings.
pub fn clear() -> Result<(), String> {
    let (dir, data) = dirs()?;
    config::clear_learned(&dir, &data).map_err(|e| e.to_string())
}

/// "Hand copies to FreeDrop" (FreeDrop's own shared-clipboard switch still decides).
pub fn relay() -> bool {
    get().map(|c| c.relay_clipboard).unwrap_or(true)
}
