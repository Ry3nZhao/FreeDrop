//! Tauri commands the Vue UI calls through `TauriBackend` (src/backend/tauri.ts).
//!
//! Each command is a thin adapter over `freedrop_core::Node`: it parses the UI's camelCase
//! arguments, calls the core, and converts the result to the shapes in `src/backend/types.ts`
//! (see `model.rs`). Errors reject with `{ code, message }` (see `error.rs`).
//!
//!   commands: get_self, list_devices, list_my_devices, remove_device, list_transfers,
//!             send_files, send_text, respond_incoming, cancel_transfer, reveal_transfer,
//!             get_visibility, set_visibility, pairing_start, pairing_join, pairing_cancel,
//!             get_settings, set_settings, set_ui_locale
//!   events:   devices_changed, transfer_updated, incoming_request, pairing_state,
//!             visibility_changed          (emitted by events.rs)

use std::path::PathBuf;

use freedrop_core::{Device, DeviceId, Error, Settings, Transfer, TransferId, Trust, Visibility};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::error::{CmdError, CmdResult};
use crate::model;
use crate::state::AppState;
use crate::tray;

fn device_id(text: &str) -> CmdResult<DeviceId> {
    text.parse().map_err(|_| CmdError::new("invalid_input", format!("not a device id: {text}")))
}

fn transfer_id(text: &str) -> CmdResult<TransferId> {
    text.parse().map_err(|_| CmdError::new("invalid_input", format!("not a transfer id: {text}")))
}

// ---------------------------------------------------------------------------- devices

#[tauri::command]
pub fn get_self(state: State<'_, AppState>) -> Device {
    let me = state.node.get_self();
    Device { id: me.id, name: me.name, kind: me.kind, trust: Trust::Mine, online: true }
}

/// Devices nearby plus paired devices that are offline right now (the UI filters by `online`).
#[tauri::command]
pub fn list_devices(state: State<'_, AppState>) -> Vec<Device> {
    state.node.list_devices()
}

#[tauri::command]
pub fn list_my_devices(state: State<'_, AppState>) -> Vec<Device> {
    state.node.list_my_devices()
}

#[tauri::command]
pub async fn remove_device(state: State<'_, AppState>, device_id: String) -> CmdResult<()> {
    let node = state.node.clone();
    node.remove_device(self::device_id(&device_id)?).await?;
    Ok(())
}

// ---------------------------------------------------------------------------- transfers

/// Newest first (the core keeps oldest first, and only for the current session).
#[tauri::command]
pub fn list_transfers(state: State<'_, AppState>) -> Vec<model::UiTransfer> {
    state.node.list_transfers().iter().rev().map(|t| model::transfer(t, None, None)).collect()
}

#[tauri::command]
pub async fn send_files(state: State<'_, AppState>, device_id: String, paths: Vec<String>) -> CmdResult<String> {
    let node = state.node.clone();
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let id = node.send_files(self::device_id(&device_id)?, paths).await?;
    Ok(id.to_string())
}

#[tauri::command]
pub async fn send_text(state: State<'_, AppState>, device_id: String, text: String) -> CmdResult<String> {
    let node = state.node.clone();
    let id = node.send_text(self::device_id(&device_id)?, text).await?;
    Ok(id.to_string())
}

#[tauri::command]
pub fn respond_incoming(state: State<'_, AppState>, transfer_id: String, accept: bool) -> CmdResult<()> {
    state.node.respond_incoming(self::transfer_id(&transfer_id)?, accept)?;
    Ok(())
}

#[tauri::command]
pub fn cancel_transfer(state: State<'_, AppState>, transfer_id: String) -> CmdResult<()> {
    state.node.cancel_transfer(self::transfer_id(&transfer_id)?)?;
    Ok(())
}

/// Open the file manager with the first received item selected (or the download folder).
#[tauri::command]
pub fn reveal_transfer(app: AppHandle, state: State<'_, AppState>, transfer_id: String) -> CmdResult<()> {
    let transfer: Transfer = state
        .node
        .get_transfer(&self::transfer_id(&transfer_id)?)
        .ok_or_else(|| CmdError::from(Error::TransferNotFound))?;
    let opener = app.opener();
    match transfer.saved_paths.first() {
        Some(path) => opener
            .reveal_item_in_dir(path)
            .map_err(|e| CmdError::new("io", format!("could not show {}: {e}", path.display()))),
        None => {
            let dir = state.node.get_settings().download_dir;
            opener
                .open_path(dir.to_string_lossy(), None::<&str>)
                .map_err(|e| CmdError::new("io", format!("could not open {}: {e}", dir.display())))
        }
    }
}

// ---------------------------------------------------------------------------- visibility

fn parse_mode(mode: &str) -> CmdResult<Visibility> {
    match mode {
        "off" => Ok(Visibility::Off),
        "mine" => Ok(Visibility::Mine),
        "everyone" => Ok(Visibility::Everyone),
        other => Err(CmdError::new("invalid_input", format!("unknown visibility mode: {other}"))),
    }
}

#[tauri::command]
pub fn get_visibility(state: State<'_, AppState>) -> Value {
    model::visibility(&state.node.get_visibility())
}

#[tauri::command]
pub fn set_visibility(state: State<'_, AppState>, mode: String) -> CmdResult<Value> {
    // The core emits `visibility_changed`; events.rs updates the tray and tells the UI.
    Ok(model::visibility(&state.node.set_visibility(parse_mode(&mode)?)))
}

// ---------------------------------------------------------------------------- pairing

#[tauri::command]
pub fn pairing_start(state: State<'_, AppState>) -> CmdResult<String> {
    Ok(state.node.pairing_start()?)
}

/// Resolves when the attempt is over. Outcomes (success, wrong code, nothing found, timeout) are
/// reported through `pairing_state`, so only malformed input / bad state reject here.
#[tauri::command]
pub async fn pairing_join(state: State<'_, AppState>, code: String) -> CmdResult<()> {
    let node = state.node.clone();
    match node.pairing_join(&code).await {
        Ok(_) => Ok(()),
        Err(err @ (Error::InvalidInput(_) | Error::InvalidState(_))) => Err(err.into()),
        Err(_) => Ok(()),
    }
}

#[tauri::command]
pub fn pairing_cancel(state: State<'_, AppState>) {
    state.node.pairing_cancel();
}

// ---------------------------------------------------------------------------- settings

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    device_name: String,
    download_dir: String,
    clipboard_sync: bool,
    language: String,
    autostart: bool,
}

#[cfg(desktop)]
fn autostart_enabled(app: &AppHandle) -> bool {
    use tauri_plugin_autostart::ManagerExt;
    app.autolaunch().is_enabled().unwrap_or(false)
}

#[cfg(not(desktop))]
fn autostart_enabled(_app: &AppHandle) -> bool {
    false
}

#[cfg(desktop)]
fn set_autostart(app: &AppHandle, enabled: bool) -> CmdResult<()> {
    use tauri_plugin_autostart::ManagerExt;
    let launcher = app.autolaunch();
    let result = if enabled { launcher.enable() } else { launcher.disable() };
    result.map_err(|e| CmdError::new("autostart", e.to_string()))
}

#[cfg(not(desktop))]
fn set_autostart(_app: &AppHandle, _enabled: bool) -> CmdResult<()> {
    Err(CmdError::new("autostart", "launch at startup is not available on this platform"))
}

fn merged_settings(app: &AppHandle, state: &AppState) -> UiSettings {
    let core: Settings = state.node.get_settings();
    UiSettings {
        device_name: core.device_name,
        download_dir: core.download_dir.to_string_lossy().into_owned(),
        clipboard_sync: core.clipboard_sync,
        language: state.prefs.lock().unwrap().language.clone(),
        autostart: autostart_enabled(app),
    }
}

#[tauri::command]
pub fn get_settings(app: AppHandle, state: State<'_, AppState>) -> UiSettings {
    merged_settings(&app, &state)
}

/// `patch` is a partial settings object (camelCase keys); missing keys stay unchanged.
/// device name, download directory and clipboard switch go to the core (which persists them);
/// language is kept in ui.json; autostart is the operating system's login item.
#[tauri::command]
pub fn set_settings(app: AppHandle, state: State<'_, AppState>, patch: Value) -> CmdResult<UiSettings> {
    let current = state.node.get_settings();
    let mut next = current.clone();
    if let Some(name) = patch.get("deviceName").and_then(Value::as_str) {
        next.device_name = name.to_owned();
    }
    if let Some(dir) = patch.get("downloadDir").and_then(Value::as_str) {
        next.download_dir = PathBuf::from(dir);
    }
    if let Some(sync) = patch.get("clipboardSync").and_then(Value::as_bool) {
        next.clipboard_sync = sync;
    }
    if next != current {
        state.node.set_settings(next)?;
    }

    if let Some(lang) = patch.get("language").and_then(Value::as_str) {
        if !matches!(lang, "auto" | "zh-CN" | "en") {
            return Err(CmdError::new("invalid_input", format!("unknown language: {lang}")));
        }
        state.prefs.lock().unwrap().language = lang.to_owned();
        state.save_prefs().map_err(|e| CmdError::new("storage", e.to_string()))?;
    }
    if let Some(enabled) = patch.get("autostart").and_then(Value::as_bool) {
        set_autostart(&app, enabled)?;
    }
    Ok(merged_settings(&app, &state))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiClipboardStatus {
    /// "stopped" | "running" | "unsupported"
    state: &'static str,
    supported: bool,
    /// the user's switch (`clipboardSync`)
    enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    /// epoch ms of the last content actually exchanged
    #[serde(skip_serializing_if = "Option::is_none")]
    last_sync_at: Option<u64>,
    max_bytes: u64,
}

/// Snapshot of the shared clipboard engine (the UI polls this while the settings page is open).
#[tauri::command]
pub fn get_clipboard_status(state: State<'_, AppState>) -> UiClipboardStatus {
    use freedrop_core::ClipboardState;
    let s = state.node.clipboard_status();
    UiClipboardStatus {
        state: match s.state {
            ClipboardState::Stopped => "stopped",
            ClipboardState::Running => "running",
            ClipboardState::Unsupported => "unsupported",
        },
        supported: s.supported,
        enabled: s.enabled,
        backend: s.backend,
        reason: s.reason,
        last_sync_at: s.last_sync_at,
        max_bytes: s.max_bytes,
    }
}

/// UI -> shell: the language the UI currently shows ("zh-CN" | "en"), for the tray and notifications.
#[tauri::command]
pub fn set_ui_locale(app: AppHandle, state: State<'_, AppState>, locale: String) {
    *state.locale.lock().unwrap() = locale.clone();
    tray::apply_locale(&app, &locale);
}
