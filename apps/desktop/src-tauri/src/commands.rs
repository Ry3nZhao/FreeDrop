//! Tauri commands the Vue UI calls through `TauriBackend` (src/backend/tauri.ts).
//!
//! Each command is a thin adapter over `freedrop_core::Node`: it parses the UI's camelCase
//! arguments, calls the core, and converts the result to the shapes in `src/backend/types.ts`
//! (see `model.rs`). Errors reject with `{ code, message }` (see `error.rs`).
//!
//!   commands: get_self, list_devices, list_my_devices, remove_device, list_transfers,
//!             send_files, send_text, respond_incoming, cancel_transfer, resend_transfer, reveal_transfer,
//!             get_visibility, set_visibility, pairing_start, pairing_join, pairing_cancel,
//!             get_settings, set_settings, set_ui_locale, get_clipboard_status,
//!             get_protocols, set_protocol, set_browsing,
//!             get_platform, get_system_theme, android_call,
//!             ime_get_config, ime_set_config, ime_clear_learned,
//!             update_status, update_check, update_download, update_install, update_skip,
//!             feedback_draft, open_link
//!   events:   devices_changed, transfer_updated, incoming_request, pairing_state,
//!             visibility_changed, protocols_changed  (emitted by events.rs)
//!             update_status               (emitted by update/mod.rs)

use std::path::PathBuf;

#[cfg(not(target_os = "android"))]
use freedrop_core::Transfer;
use freedrop_core::{Device, DeviceId, Error, Settings, TransferId, Trust, Visibility};
use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, State};
#[cfg(desktop)]
use tauri_plugin_opener::OpenerExt;

use crate::error::{CmdError, CmdResult};
use crate::model;
use crate::state::AppState;
#[cfg(desktop)]
use crate::tray;

fn device_id(text: &str) -> CmdResult<DeviceId> {
    text.parse()
        .map_err(|_| CmdError::new("invalid_input", format!("not a device id: {text}")))
}

fn transfer_id(text: &str) -> CmdResult<TransferId> {
    text.parse()
        .map_err(|_| CmdError::new("invalid_input", format!("not a transfer id: {text}")))
}

// ---------------------------------------------------------------------------- devices

#[tauri::command]
pub fn get_self(state: State<'_, AppState>) -> Device {
    let me = state.node.get_self();
    Device::native(me.id, me.name, me.kind, Trust::Mine, true)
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
    state
        .node
        .list_transfers()
        .iter()
        .rev()
        .map(|t| model::transfer(t, None, None))
        .collect()
}

#[tauri::command]
pub async fn send_files(
    state: State<'_, AppState>,
    device_id: String,
    paths: Vec<String>,
) -> CmdResult<String> {
    let node = state.node.clone();
    let device = self::device_id(&device_id)?;
    // Android hands out `content://` URIs (share sheet, document picker) instead of paths.
    #[cfg(target_os = "android")]
    if paths.iter().any(|p| p.starts_with("content://")) {
        let files = tauri::async_runtime::spawn_blocking(move || crate::android::open_uris(&paths))
            .await
            .map_err(|e| CmdError::new("io", e.to_string()))?
            .map_err(|e| CmdError::new("io", e))?;
        return Ok(node.send_open_files(device, files).await?.to_string());
    }
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    let id = node.send_files(device, paths).await?;
    Ok(id.to_string())
}

#[tauri::command]
pub async fn send_text(
    state: State<'_, AppState>,
    device_id: String,
    text: String,
) -> CmdResult<String> {
    let node = state.node.clone();
    let id = node.send_text(self::device_id(&device_id)?, text).await?;
    Ok(id.to_string())
}

// The core's facade calls may spawn tasks (`tokio::spawn`), which panics outside a Tokio runtime.
// Sync commands run on the main thread, so every command that changes core state is `async`
// (Tauri runs those on its Tokio runtime).
#[tauri::command]
pub async fn respond_incoming(
    state: State<'_, AppState>,
    transfer_id: String,
    accept: bool,
) -> CmdResult<()> {
    state
        .node
        .respond_incoming(self::transfer_id(&transfer_id)?, accept)?;
    Ok(())
}

#[tauri::command]
pub async fn cancel_transfer(state: State<'_, AppState>, transfer_id: String) -> CmdResult<()> {
    state
        .node
        .cancel_transfer(self::transfer_id(&transfer_id)?)?;
    Ok(())
}

/// Offer the files of a failed send again; the receiver's kept part is not sent twice.
#[tauri::command]
pub async fn resend_transfer(state: State<'_, AppState>, transfer_id: String) -> CmdResult<String> {
    let id = state
        .node
        .resend_transfer(self::transfer_id(&transfer_id)?)
        .await?;
    Ok(id.to_string())
}

/// Android: received items were published through MediaStore; Kotlin knows their URIs and opens
/// the item (or the system's Downloads view when there are several).
#[cfg(target_os = "android")]
#[tauri::command]
pub async fn reveal_transfer(transfer_id: String) -> CmdResult<()> {
    self::transfer_id(&transfer_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        crate::android::call("ui.open_received", &transfer_id)
    })
    .await
    .map_err(|e| CmdError::new("io", e.to_string()))?
    .map_err(|e| CmdError::new("io", e))?;
    Ok(())
}

/// iOS: open the Files app on the folder holding the received items (the app's Documents).
#[cfg(target_os = "ios")]
#[tauri::command]
pub async fn reveal_transfer(state: State<'_, AppState>, transfer_id: String) -> CmdResult<()> {
    let transfer: Transfer = state
        .node
        .get_transfer(&self::transfer_id(&transfer_id)?)
        .ok_or_else(|| CmdError::from(Error::TransferNotFound))?;
    let folder = transfer
        .saved_paths
        .first()
        .and_then(|path| path.parent().map(PathBuf::from))
        .unwrap_or_else(|| state.node.get_settings().download_dir);
    let folder = folder.to_string_lossy().into_owned();
    tauri::async_runtime::spawn_blocking(move || crate::ios::call("ui.open_received", &folder))
        .await
        .map_err(|e| CmdError::new("io", e.to_string()))?
        .map_err(|e| CmdError::new("io", e))?;
    Ok(())
}

/// Open the file manager with the first received item selected (or the download folder).
#[cfg(desktop)]
#[tauri::command]
pub fn reveal_transfer(
    app: AppHandle,
    state: State<'_, AppState>,
    transfer_id: String,
) -> CmdResult<()> {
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

/// macOS 15 and iOS: the system settings where FreeDrop's "Local Network" access is switched
/// (macOS: Privacy & Security > Local Network; iOS: FreeDrop's own page in Settings).
#[tauri::command]
pub async fn open_network_settings(app: AppHandle) -> CmdResult<()> {
    #[cfg(target_os = "macos")]
    {
        app.opener()
            .open_url(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork",
                None::<&str>,
            )
            .map_err(|e| CmdError::new("io", e.to_string()))
    }
    #[cfg(target_os = "ios")]
    {
        let _ = app;
        tauri::async_runtime::spawn_blocking(|| crate::ios::call("ui.open_settings", ""))
            .await
            .map_err(|e| CmdError::new("io", e.to_string()))?
            .map(drop)
            .map_err(|e| CmdError::new("io", e))
    }
    #[cfg(not(any(target_os = "macos", target_os = "ios")))]
    {
        let _ = app;
        Err(CmdError::new(
            "invalid_state",
            "only available on macOS and iOS",
        ))
    }
}

// ---------------------------------------------------------------------------- visibility

fn parse_mode(mode: &str) -> CmdResult<Visibility> {
    match mode {
        "off" => Ok(Visibility::Off),
        "mine" => Ok(Visibility::Mine),
        "everyone" => Ok(Visibility::Everyone),
        other => Err(CmdError::new(
            "invalid_input",
            format!("unknown visibility mode: {other}"),
        )),
    }
}

#[tauri::command]
pub fn get_visibility(state: State<'_, AppState>) -> Value {
    model::visibility(&state.node.get_visibility())
}

#[tauri::command]
pub async fn set_visibility(state: State<'_, AppState>, mode: String) -> CmdResult<Value> {
    // The core emits `visibility_changed`; events.rs updates the tray and tells the UI.
    Ok(model::visibility(
        &state.node.set_visibility(parse_mode(&mode)?),
    ))
}

// ---------------------------------------------------------------------------- pairing

#[tauri::command]
pub async fn pairing_start(state: State<'_, AppState>) -> CmdResult<String> {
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
pub async fn pairing_cancel(state: State<'_, AppState>) -> CmdResult<()> {
    state.node.pairing_cancel();
    Ok(())
}

// ---------------------------------------------------------------------------- settings

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UiSettings {
    device_name: String,
    download_dir: String,
    clipboard_sync: bool,
    /// talk to FreeDrop 1.1 and older over Bluetooth (their introduction is not encrypted)
    allow_legacy_peers: bool,
    language: String,
    autostart: bool,
    /// Bluetooth LE discovery: "off" | "window" | "always"
    ble: String,
    /// seconds of silence after which a device seen over Bluetooth is dropped; 0 = never
    ble_expiry: u32,
    /// this platform has a Bluetooth backend
    ble_supported: bool,
    /// check for updates once a day; null until the user answered the first-start question
    update_check: Option<bool>,
    /// download updates by themselves (desktop: and install them when the app quits)
    update_auto: bool,
    /// beta channel: prereleases too
    update_beta: bool,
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
    let result = if enabled {
        launcher.enable()
    } else {
        launcher.disable()
    };
    result.map_err(|e| CmdError::new("autostart", e.to_string()))
}

#[cfg(not(desktop))]
fn set_autostart(_app: &AppHandle, _enabled: bool) -> CmdResult<()> {
    Err(CmdError::new(
        "autostart",
        "launch at startup is not available on this platform",
    ))
}

fn merged_settings(app: &AppHandle, state: &AppState) -> UiSettings {
    let core: Settings = state.node.get_settings();
    let prefs = state.prefs.lock().unwrap().clone();
    UiSettings {
        device_name: core.device_name,
        // Android: the core's directory is only a staging area; the user sees the shared collections.
        #[cfg(target_os = "android")]
        download_dir: "Download/FreeDrop".into(),
        // iOS: the app's Documents folder, as the Files app names it.
        #[cfg(target_os = "ios")]
        download_dir: "FreeDrop".into(),
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        download_dir: core.download_dir.to_string_lossy().into_owned(),
        clipboard_sync: core.clipboard_sync,
        allow_legacy_peers: core.allow_legacy_peers,
        language: prefs.language.clone(),
        autostart: autostart_enabled(app),
        ble: crate::ble::mode(),
        ble_expiry: crate::ble::expiry(),
        ble_supported: crate::ble::supported(),
        update_check: prefs.update_check,
        update_auto: prefs.update_auto,
        update_beta: prefs.update_beta,
    }
}

#[tauri::command]
pub fn get_settings(app: AppHandle, state: State<'_, AppState>) -> UiSettings {
    merged_settings(&app, &state)
}

/// `patch` is a partial settings object (camelCase keys); missing keys stay unchanged.
/// device name, download directory and clipboard switch go to the core (which persists them);
/// language and Bluetooth discovery are kept in ui.json; autostart is the operating system's login item.
#[tauri::command]
pub async fn set_settings(
    app: AppHandle,
    state: State<'_, AppState>,
    patch: Value,
) -> CmdResult<UiSettings> {
    let current = state.node.get_settings();
    let mut next = current.clone();
    if let Some(name) = patch.get("deviceName").and_then(Value::as_str) {
        next.device_name = name.to_owned();
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if let Some(dir) = patch.get("downloadDir").and_then(Value::as_str) {
        next.download_dir = PathBuf::from(dir);
    }
    if let Some(sync) = patch.get("clipboardSync").and_then(Value::as_bool) {
        next.clipboard_sync = sync;
    }
    if let Some(allow) = patch.get("allowLegacyPeers").and_then(Value::as_bool) {
        next.allow_legacy_peers = allow;
    }
    if next != current {
        state.node.set_settings(next)?;
    }

    if let Some(lang) = patch.get("language").and_then(Value::as_str) {
        if !matches!(lang, "auto" | "zh-CN" | "en") {
            return Err(CmdError::new(
                "invalid_input",
                format!("unknown language: {lang}"),
            ));
        }
        state.prefs.lock().unwrap().language = lang.to_owned();
        state
            .save_prefs()
            .map_err(|e| CmdError::new("storage", e.to_string()))?;
    }
    if let Some(enabled) = patch.get("autostart").and_then(Value::as_bool) {
        set_autostart(&app, enabled)?;
    }
    // Bluetooth discovery: kept in ui.json, applied to the running node at once.
    let ble_mode = patch.get("ble").and_then(Value::as_str);
    let ble_expiry = patch.get("bleExpiry").and_then(Value::as_u64);
    if ble_mode.is_some() || ble_expiry.is_some() {
        if let Some(mode) = ble_mode.filter(|mode| !crate::ble::valid_mode(mode)) {
            return Err(CmdError::new(
                "invalid_input",
                format!("unknown Bluetooth mode: {mode}"),
            ));
        }
        let ble_expiry = match ble_expiry.map(u32::try_from) {
            Some(Ok(seconds)) if crate::ble::valid_expiry(seconds) => Some(seconds),
            Some(_) => {
                return Err(CmdError::new(
                    "invalid_input",
                    "unknown Bluetooth expiry time",
                ))
            }
            None => None,
        };
        {
            let mut prefs = state.prefs.lock().unwrap();
            if let Some(mode) = ble_mode {
                prefs.ble = Some(mode.to_owned());
            }
            if let Some(seconds) = ble_expiry {
                prefs.ble_expiry = Some(seconds);
            }
        }
        state
            .save_prefs()
            .map_err(|e| CmdError::new("storage", e.to_string()))?;
        if let Some(mode) = ble_mode {
            crate::ble::set_mode(mode);
        }
        if let Some(seconds) = ble_expiry {
            crate::ble::set_expiry(seconds);
        }
    }
    // Updates: kept in ui.json; a change of what to look for checks again.
    let update_check = patch.get("updateCheck").and_then(Value::as_bool);
    let update_auto = patch.get("updateAuto").and_then(Value::as_bool);
    let update_beta = patch.get("updateBeta").and_then(Value::as_bool);
    if update_check.is_some() || update_auto.is_some() || update_beta.is_some() {
        let channel_changed = {
            let mut prefs = state.prefs.lock().unwrap();
            let before = prefs.update_beta;
            if let Some(on) = update_check {
                prefs.update_check = Some(on);
            }
            if let Some(on) = update_auto {
                prefs.update_auto = on;
            }
            if let Some(on) = update_beta {
                prefs.update_beta = on;
            }
            before != prefs.update_beta
        };
        state
            .save_prefs()
            .map_err(|e| CmdError::new("storage", e.to_string()))?;
        crate::update::settings_changed(&app, channel_changed);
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
    #[cfg(desktop)]
    tray::apply_locale(&app, &locale);
    #[cfg(not(desktop))]
    let _ = app;
    // Notifications are raised by the Kotlin side, in the language the UI shows.
    #[cfg(target_os = "android")]
    let _ = crate::android::call("locale", &locale);
}

/// "android" | "ios" | "windows" | "linux" | "macos": lets the UI hide what a platform does not have.
#[tauri::command]
pub fn get_platform() -> &'static str {
    std::env::consts::OS
}

/// Windows: whether the window has a Mica backdrop and the user's accent palette, for the
/// Fluent theme. Elsewhere `{ mica: false, accent: null }` (the UI keeps its own colours).
#[tauri::command]
pub fn get_system_theme() -> Value {
    #[cfg(windows)]
    return serde_json::to_value(crate::win_theme::system_theme()).unwrap_or(Value::Null);
    #[cfg(not(windows))]
    serde_json::json!({ "mica": false, "accent": null })
}

/// Android: UI requests handled by the Kotlin side (`Native.fromCore`), e.g. permission
/// status and prompts, the pending share, Shizuku. iOS: the same for the Swift side (only the
/// pending share, `ui.take_share`, so far). Only `ui.*` kinds are let through.
#[tauri::command]
pub async fn android_call(kind: String, payload: Option<String>) -> CmdResult<String> {
    if !kind.starts_with("ui.") {
        return Err(CmdError::new(
            "invalid_input",
            format!("not a UI request: {kind}"),
        ));
    }
    #[cfg(target_os = "android")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            crate::android::call(&kind, payload.as_deref().unwrap_or(""))
        })
        .await
        .map_err(|e| CmdError::new("io", e.to_string()))?
        .map_err(|e| CmdError::new("io", e))
    }
    #[cfg(target_os = "ios")]
    {
        tauri::async_runtime::spawn_blocking(move || {
            crate::ios::call(&kind, payload.as_deref().unwrap_or(""))
        })
        .await
        .map_err(|e| CmdError::new("io", e.to_string()))?
        .map_err(|e| CmdError::new("io", e))
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = payload;
        Err(CmdError::new(
            "invalid_state",
            "only available on Android and iOS",
        ))
    }
}

/// Android only: the FreeDrop keyboard's settings (`freedrop_keyboard::config::Config` as JSON).
#[tauri::command]
pub fn ime_get_config() -> CmdResult<Value> {
    #[cfg(target_os = "android")]
    {
        let c = crate::android_ime::get().map_err(|e| CmdError::new("io", e))?;
        serde_json::to_value(c).map_err(|e| CmdError::new("io", e.to_string()))
    }
    #[cfg(not(target_os = "android"))]
    Err(CmdError::new("invalid_state", "only available on Android"))
}

/// Android only: changes some of the keyboard's settings; returns all of them.
#[tauri::command]
pub fn ime_set_config(patch: Value) -> CmdResult<Value> {
    #[cfg(target_os = "android")]
    {
        let c = crate::android_ime::set(patch).map_err(|e| CmdError::new("invalid_input", e))?;
        serde_json::to_value(c).map_err(|e| CmdError::new("io", e.to_string()))
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = patch;
        Err(CmdError::new("invalid_state", "only available on Android"))
    }
}

/// Android only: deletes what the keyboard learned on this device.
#[tauri::command]
pub fn ime_clear_learned() -> CmdResult<()> {
    #[cfg(target_os = "android")]
    {
        crate::android_ime::clear().map_err(|e| CmdError::new("io", e))
    }
    #[cfg(not(target_os = "android"))]
    Err(CmdError::new("invalid_state", "only available on Android"))
}

// ---------------------------------------------------------------------------- updates

fn update_error(e: String) -> CmdError {
    CmdError::new(if e == "busy" { "update_busy" } else { "update" }, e)
}

#[tauri::command]
pub fn update_status(app: AppHandle) -> crate::update::UpdateStatus {
    crate::update::status(&app)
}

/// `manual`: the user pressed "check now" (ignores the daily interval and the switch).
#[tauri::command]
pub async fn update_check(app: AppHandle, manual: bool) -> CmdResult<crate::update::UpdateStatus> {
    crate::update::check(app, manual)
        .await
        .map_err(update_error)
}

#[tauri::command]
pub async fn update_download(app: AppHandle) -> CmdResult<crate::update::UpdateStatus> {
    crate::update::download(app, false)
        .await
        .map_err(update_error)
}

/// Desktop: does not return on Windows (the installer takes over) and restarts the app on Linux.
/// Android: "started" (the system asks to confirm) or "needs_permission" (the page for
/// "install unknown apps" was opened).
#[tauri::command]
pub async fn update_install(app: AppHandle) -> CmdResult<String> {
    crate::update::install(app).await.map_err(update_error)
}

/// `version`: do not remind me of this version (null: remind again).
#[tauri::command]
pub fn update_skip(app: AppHandle, version: Option<String>) -> crate::update::UpdateStatus {
    crate::update::skip(&app, version)
}

#[tauri::command]
pub async fn feedback_draft(app: AppHandle) -> crate::feedback::FeedbackDraft {
    crate::feedback::draft(&app).await
}

/// Opens a page of this project on GitHub in the browser (release notes, the prefilled issue).
/// Other addresses are refused.
#[tauri::command]
pub async fn open_link(app: AppHandle, url: String) -> CmdResult<()> {
    let allowed = format!("https://github.com/{}/", crate::update::verify::REPO);
    if !url.starts_with(&allowed) {
        return Err(CmdError::new(
            "invalid_input",
            "only this project's GitHub pages can be opened",
        ));
    }
    #[cfg(desktop)]
    {
        app.opener()
            .open_url(url, None::<&str>)
            .map_err(|e| CmdError::new("io", e.to_string()))
    }
    #[cfg(target_os = "android")]
    {
        let _ = app;
        tauri::async_runtime::spawn_blocking(move || crate::android::call("open_url", &url))
            .await
            .map_err(|e| CmdError::new("io", e.to_string()))?
            .map(drop)
            .map_err(|e| CmdError::new("io", e))
    }
    // iOS: the app shell has no way to open a web page yet.
    #[cfg(target_os = "ios")]
    {
        let _ = (app, url);
        Err(CmdError::new(
            "invalid_state",
            "opening web pages is not available on iOS yet",
        ))
    }
}

// ---------------------------------------------------------------------------- other vendors' protocols

/// One entry per protocol this build can speak with (empty where none is wired up, e.g. Android).
/// Changes arrive through `protocols_changed`.
#[tauri::command]
pub fn get_protocols(state: State<'_, AppState>) -> Value {
    model::protocols(&state.node.protocol_statuses())
}

/// The switch of one protocol in settings: starts or stops it now and remembers the choice.
#[tauri::command]
pub async fn set_protocol(
    state: State<'_, AppState>,
    protocol: String,
    enabled: bool,
) -> CmdResult<Value> {
    let id: freedrop_core::external::ProtocolId =
        serde_json::from_value(Value::String(protocol.clone()))
            .map_err(|_| Error::InvalidInput(format!("unknown protocol {protocol}")))?;
    let switch = state
        .protocols
        .iter()
        .find(|p| freedrop_core::external::ExternalProtocol::id(p.as_ref()) == id)
        .cloned()
        .ok_or_else(|| Error::InvalidInput(format!("{protocol} is not available here")))?;
    state.prefs.lock().unwrap().protocols.insert(id, enabled);
    state.save_prefs().map_err(Error::Io)?;
    switch.set_enabled(enabled).await;
    Ok(model::protocols(&state.node.protocol_statuses()))
}

fn xiaomi_json(account: &freedrop_interop::xiaomi::account::Account) -> Value {
    serde_json::json!({
        "account": freedrop_interop::xiaomi::mask(&account.uid),
        "region": account.region,
        "expires": account.expires(),
    })
}

/// Restart the Xiaomi module if it is switched on, so its state shows the new sign-in.
async fn restart_xiaomi(state: &AppState) {
    use freedrop_core::external::{ExternalProtocol, ProtocolId};
    if let Some(switch) = state
        .protocols
        .iter()
        .find(|p| p.id() == ProtocolId::Xiaomi)
    {
        if switch.enabled() {
            switch.set_enabled(false).await;
            switch.set_enabled(true).await;
        }
    }
}

/// The Xiaomi account this computer is signed in with, or null.
#[tauri::command]
pub async fn xiaomi_account(state: State<'_, AppState>) -> CmdResult<Value> {
    let dir = freedrop_interop::xiaomi::account_dir(&state.data_dir);
    match freedrop_interop::xiaomi::account::Account::load(&dir) {
        Ok(Some(account)) => Ok(xiaomi_json(&account)),
        Ok(None) => Ok(Value::Null),
        Err(err) => Ok(serde_json::json!({ "error": err.to_string() })),
    }
}

/// Start a Xiaomi sign-in: returns the QR code (a data URL) and how long it lasts.
#[tauri::command]
pub async fn xiaomi_login_start(state: State<'_, AppState>, region: String) -> CmdResult<Value> {
    let region = freedrop_interop::xiaomi::account::Region::parse(&region)
        .ok_or_else(|| Error::InvalidInput(format!("unknown Xiaomi region {region}")))?;
    if let Some(old) = state.xiaomi_login.lock().unwrap().take() {
        old.cancel();
    }
    let locale = state.locale.lock().unwrap().clone();
    let dir = freedrop_interop::xiaomi::account_dir(&state.data_dir);
    let login = freedrop_interop::xiaomi::Login::begin(dir, region, &locale)
        .await
        .map_err(freedrop_core::Error::from)?;
    use base64::Engine as _;
    let image = base64::engine::general_purpose::STANDARD.encode(&login.image);
    let expires_in = login.expires_in.as_secs();
    *state.xiaomi_login.lock().unwrap() = Some(std::sync::Arc::new(login));
    Ok(
        serde_json::json!({ "image": format!("data:image/png;base64,{image}"), "expiresIn": expires_in }),
    )
}

/// Wait for the phone to confirm the sign-in started last; then this computer is registered.
#[tauri::command]
pub async fn xiaomi_login_wait(state: State<'_, AppState>) -> CmdResult<Value> {
    let login = state
        .xiaomi_login
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| Error::InvalidInput("no Xiaomi sign-in in progress".into()))?;
    let result = login.finish().await;
    {
        let mut current = state.xiaomi_login.lock().unwrap();
        if current
            .as_ref()
            .is_some_and(|c| std::sync::Arc::ptr_eq(c, &login))
        {
            *current = None;
        }
    }
    let account = result.map_err(freedrop_core::Error::from)?;
    restart_xiaomi(&state).await;
    Ok(xiaomi_json(&account))
}

#[tauri::command]
pub async fn xiaomi_login_cancel(state: State<'_, AppState>) -> CmdResult<()> {
    if let Some(login) = state.xiaomi_login.lock().unwrap().take() {
        login.cancel();
    }
    Ok(())
}

/// Sign out: delete the account, key and certificates stored on this computer.
#[tauri::command]
pub async fn xiaomi_logout(state: State<'_, AppState>) -> CmdResult<()> {
    let dir = freedrop_interop::xiaomi::account_dir(&state.data_dir);
    freedrop_interop::xiaomi::account::Account::forget(&dir).map_err(freedrop_core::Error::from)?;
    restart_xiaomi(&state).await;
    Ok(())
}

/// The send sheet opened or closed: protocols that only look for devices while it is open
/// (LocalSend announces itself, AirDrop browses) start or stop.
#[tauri::command]
pub async fn set_browsing(state: State<'_, AppState>, on: bool) -> CmdResult<()> {
    state.node.set_browsing(on).await;
    Ok(())
}
