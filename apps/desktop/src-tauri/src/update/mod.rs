//! "Check for updates + one-click install" (docs/UPDATER-DESIGN.md). No hot updates: the only
//! thing ever installed is a complete installer or APK of a release, signed with the updater key.
//!
//! Flow, the same on every platform:
//!
//!  1. find the channel's manifest: stable = GitHub's latest release, beta = the newest release
//!     including prereleases (`verify::pick_release`);
//!  2. fetch it and its `.sig`, verify both against the public key built into the app
//!     (`plugins.updater.pubkey` in tauri.conf.json), the version must be newer than this one;
//!  3. download: desktop through `tauri-plugin-updater` (fed with the verified manifest, so it
//!     never fetches one itself; it checks the installer's signature and signed version),
//!     Android through Kotlin into the app's cache, then SHA-256, signature, package and signer;
//!  4. install when the user says so; desktop with "automatic updates" on also when the app quits
//!     (NSIS and AppImage only: MSI asks for administrator rights, deb for a password).
//!
//!   commands: update_status, update_check, update_download, update_install, update_skip
//!   event:    update_status (payload: [`UpdateStatus`])
//!
//! iOS has no in-app updates: apps there are installed and updated only through the App Store or
//! TestFlight. The commands exist so the UI is the same, but [`configured`] is false, nothing is
//! checked and download and install fail.

// iOS uses only the shared state and status parts of this module.
#![cfg_attr(target_os = "ios", allow(dead_code, unused_imports, unused_variables))]

pub mod verify;

use std::sync::Mutex;
#[cfg(desktop)]
use std::time::Duration;
use std::time::{SystemTime, UNIX_EPOCH};

use semver::Version;
use serde::Serialize;
#[cfg(desktop)]
use serde_json::Value;
use tauri::{AppHandle, Emitter, Manager};

use crate::state::AppState;

/// The updater's public key (tauri.conf.json, read by build.rs). Empty: this build has no
/// updates (forks, builds before the key was made).
pub const PUBKEY: &str = env!("FREEDROP_UPDATER_PUBKEY");
const CHECK_INTERVAL_MS: u64 = 24 * 60 * 60 * 1000;
/// Answers above this size are not manifests.
#[cfg(desktop)]
const MAX_TEXT: usize = 2 * 1024 * 1024;

pub fn configured() -> bool {
    !PUBKEY.trim().is_empty() && !cfg!(target_os = "ios")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// How this copy of FreeDrop was installed, which decides how it can be updated.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "lowercase")]
// Android builds only make Apk; the desktop kinds are still reported by name.
#[cfg_attr(target_os = "android", allow(dead_code))]
pub enum InstallKind {
    Nsis,
    Msi,
    Appimage,
    Deb,
    Rpm,
    /// macOS .app (from the dmg)
    App,
    #[cfg_attr(desktop, allow(dead_code))]
    Apk,
    /// Not from an installer (a development or self-built binary): only told where to download.
    None,
}

impl InstallKind {
    /// The app can install the update itself. macOS waits for a decision (docs, Q6).
    pub fn can_install(self) -> bool {
        matches!(
            self,
            Self::Nsis | Self::Msi | Self::Appimage | Self::Deb | Self::Rpm | Self::Apk
        )
    }

    /// With "automatic updates" on, a downloaded update is installed silently when the app quits.
    pub fn installs_on_exit(self) -> bool {
        matches!(self, Self::Nsis | Self::Appimage)
    }
}

pub fn install_kind() -> InstallKind {
    #[cfg(target_os = "android")]
    return InstallKind::Apk;
    #[cfg(target_os = "ios")]
    return InstallKind::None;
    #[cfg(desktop)]
    {
        use tauri::utils::config::BundleType;
        // The bundler writes the package type into each binary it packs; a binary that was not
        // packed has none.
        match tauri::utils::platform::bundle_type() {
            Some(BundleType::Nsis) => InstallKind::Nsis,
            Some(BundleType::Msi) => InstallKind::Msi,
            Some(BundleType::AppImage) => InstallKind::Appimage,
            Some(BundleType::Deb) => InstallKind::Deb,
            Some(BundleType::Rpm) => InstallKind::Rpm,
            Some(BundleType::App | BundleType::Dmg) => InstallKind::App,
            _ => InstallKind::None,
        }
    }
}

#[derive(Clone, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Available {
    pub version: String,
    pub notes: Option<String>,
    pub date: Option<String>,
    /// The release page (shown for "what's new", and where to download when the app cannot install).
    pub page: String,
    pub prerelease: bool,
    /// Download size in bytes, when known (Android: from the manifest).
    pub size: Option<u64>,
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Serialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    #[default]
    Idle,
    Downloading,
    /// Downloaded and verified, waiting to be installed.
    Ready,
    Installing,
    Failed,
}

#[derive(Default)]
struct Inner {
    checking: bool,
    error: Option<String>,
    available: Option<Available>,
    phase: Phase,
    done: u64,
    total: Option<u64>,
    /// Percent last sent to the UI, to send progress at most once per percent.
    sent_percent: i32,
    /// The verified desktop manifest of `available`.
    #[cfg(desktop)]
    manifest: Option<Value>,
    #[cfg(desktop)]
    ready: Option<(tauri_plugin_updater::Update, Vec<u8>)>,
    /// Android: the package chosen for this device and its versionCode.
    #[cfg(target_os = "android")]
    apk: Option<(verify::Apk, i64)>,
    /// Android: the verified APK in the app's cache.
    #[cfg(target_os = "android")]
    apk_path: Option<String>,
}

/// Managed state: what the last check found and where the download stands.
#[derive(Default)]
pub struct UpdateState {
    inner: Mutex<Inner>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// This build knows the updater key (otherwise nothing is checked).
    configured: bool,
    current: String,
    /// "stable" | "beta"
    channel: &'static str,
    install: InstallKind,
    can_install: bool,
    installs_on_exit: bool,
    /// The user was not asked yet whether to check (first start).
    ask: bool,
    checking: bool,
    /// epoch ms of the last completed check, 0 = never
    last_check: u64,
    error: Option<String>,
    available: Option<Available>,
    /// The version the user chose to skip.
    skipped: Option<String>,
    phase: Phase,
    /// 0..1 while downloading, when the size is known
    progress: Option<f64>,
}

impl UpdateStatus {
    pub fn current_version(&self) -> &str {
        &self.current
    }
    pub fn channel_name(&self) -> &str {
        self.channel
    }
    pub fn last_check_ms(&self) -> u64 {
        self.last_check
    }
    pub fn error_text(&self) -> Option<&str> {
        self.error.as_deref()
    }
}

pub fn status(app: &AppHandle) -> UpdateStatus {
    let prefs = app.state::<AppState>().prefs.lock().unwrap().clone();
    let state = app.state::<UpdateState>();
    let inner = state.inner.lock().unwrap();
    let kind = install_kind();
    UpdateStatus {
        configured: configured(),
        current: app.package_info().version.to_string(),
        channel: if prefs.update_beta { "beta" } else { "stable" },
        install: kind,
        can_install: kind.can_install(),
        installs_on_exit: kind.installs_on_exit(),
        ask: configured() && prefs.update_check.is_none(),
        checking: inner.checking,
        last_check: prefs.update_last_check,
        error: inner.error.clone(),
        available: inner.available.clone(),
        skipped: prefs.update_skip.clone(),
        phase: inner.phase,
        progress: match (inner.phase, inner.total) {
            (Phase::Downloading, Some(total)) if total > 0 => {
                Some((inner.done as f64 / total as f64).min(1.0))
            }
            _ => None,
        },
    }
}

fn emit(app: &AppHandle) {
    let _ = app.emit("update_status", status(app));
}

fn with_inner<R>(app: &AppHandle, f: impl FnOnce(&mut Inner) -> R) -> R {
    let state = app.state::<UpdateState>();
    let mut inner = state.inner.lock().unwrap();
    f(&mut inner)
}

fn save_prefs(app: &AppHandle, f: impl FnOnce(&mut crate::state::UiPrefs)) {
    let state = app.state::<AppState>();
    f(&mut state.prefs.lock().unwrap());
    if let Err(e) = state.save_prefs() {
        eprintln!("freedrop: could not save preferences: {e}");
    }
}

#[cfg(desktop)]
fn zh(app: &AppHandle) -> bool {
    app.state::<AppState>()
        .locale
        .lock()
        .unwrap()
        .starts_with("zh")
}

/// A transfer is waiting or running: installing would end it.
pub fn busy(app: &AppHandle) -> bool {
    use freedrop_core::TransferState;
    app.state::<AppState>()
        .node
        .list_transfers()
        .iter()
        .any(|t| {
            matches!(
                t.state,
                TransferState::Waiting | TransferState::Transferring
            )
        })
}

// ---------------------------------------------------------------------------- fetching

#[cfg(desktop)]
async fn fetch_text(url: &str) -> Result<String, String> {
    if rustls::crypto::CryptoProvider::get_default().is_none() {
        let _ = rustls::crypto::ring::default_provider().install_default();
    }
    let client = reqwest::Client::builder()
        .user_agent(concat!("FreeDrop/", env!("CARGO_PKG_VERSION")))
        .https_only(true)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;
    let response = client
        .get(url)
        .header("Accept", "application/json, application/octet-stream")
        .send()
        .await
        .map_err(|e| format!("{url}: {e}"))?;
    if !response.status().is_success() {
        return Err(format!("{url}: HTTP {}", response.status().as_u16()));
    }
    let bytes = response.bytes().await.map_err(|e| e.to_string())?;
    if bytes.len() > MAX_TEXT {
        return Err(format!("{url}: answer too large"));
    }
    String::from_utf8(bytes.to_vec()).map_err(|_| format!("{url}: not text"))
}

/// Android: Kotlin fetches (HTTPS only, size-limited); see `Updater.kt`.
#[cfg(target_os = "android")]
async fn fetch_text(url: &str) -> Result<String, String> {
    let url = url.to_owned();
    tauri::async_runtime::spawn_blocking(move || crate::android::call("update.fetch", &url))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(target_os = "ios")]
async fn fetch_text(_url: &str) -> Result<String, String> {
    Err(NO_UPDATES_ON_IOS.into())
}

#[cfg(target_os = "ios")]
const NO_UPDATES_ON_IOS: &str = "iOS apps are updated through the App Store";

async fn locate(beta: bool, file: &str) -> Result<verify::Located, String> {
    if !beta {
        return Ok(verify::Located {
            manifest_url: verify::stable_url(file),
            signature_url: verify::stable_url(&format!("{file}.sig")),
        });
    }
    let listing = fetch_text(&verify::releases_api_url()).await?;
    let releases: serde_json::Value =
        serde_json::from_str(&listing).map_err(|e| format!("release list: {e}"))?;
    verify::pick_release(&releases, file)
        .ok_or_else(|| "no release with an update manifest".to_string())
}

/// The signed manifest of the channel, verified.
async fn fetch_manifest(beta: bool, file: &str) -> Result<verify::Manifest, String> {
    let located = locate(beta, file).await?;
    let bytes = fetch_text(&located.manifest_url).await?;
    let signature = fetch_text(&located.signature_url).await?;
    verify::open_manifest(bytes.as_bytes(), &signature, PUBKEY, file)
}

fn available(manifest: &verify::Manifest, size: Option<u64>) -> Available {
    Available {
        version: manifest.version.to_string(),
        notes: manifest.notes.clone(),
        date: manifest.pub_date.clone(),
        page: verify::release_page(&manifest.version.to_string()),
        prerelease: !manifest.version.pre.is_empty(),
        size,
    }
}

#[cfg(desktop)]
async fn find_update(
    app: &AppHandle,
    beta: bool,
    current: &Version,
) -> Result<Option<Available>, String> {
    let manifest = fetch_manifest(beta, verify::DESKTOP_MANIFEST).await?;
    if manifest.version <= *current {
        return Ok(None);
    }
    let found = available(&manifest, None);
    with_inner(app, |inner| {
        // A different version than the one downloaded: start over.
        if inner.available.as_ref().map(|a| &a.version) != Some(&found.version) {
            inner.ready = None;
            inner.phase = Phase::Idle;
        }
        inner.manifest = Some(manifest.json);
    });
    Ok(Some(found))
}

/// What Kotlin reports about this phone and app (`update.device`).
#[cfg(target_os = "android")]
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    abi: String,
    sdk: i64,
    version_code: i64,
    unmetered: bool,
}

#[cfg(target_os = "android")]
fn device() -> Result<Device, String> {
    let text = crate::android::call("update.device", "")?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

#[cfg(target_os = "android")]
async fn find_update(
    app: &AppHandle,
    beta: bool,
    current: &Version,
) -> Result<Option<Available>, String> {
    let manifest = fetch_manifest(beta, verify::ANDROID_MANIFEST).await?;
    let device = tauri::async_runtime::spawn_blocking(device)
        .await
        .map_err(|e| e.to_string())??;
    let android: verify::AndroidManifest =
        serde_json::from_value(manifest.json.clone()).map_err(|e| format!("manifest: {e}"))?;
    if verify::parse_version(&android.version).as_ref() != Some(&manifest.version) {
        return Err("manifest: inconsistent version".into());
    }
    if manifest.version <= *current || android.version_code <= device.version_code {
        return Ok(None);
    }
    if device.sdk < android.min_sdk {
        return Err(format!(
            "needs Android API {} (this phone: {})",
            android.min_sdk, device.sdk
        ));
    }
    let apk = verify::choose_apk(&android.apks, &device.abi)
        .ok_or_else(|| format!("no package for {}", device.abi))?
        .clone();
    let found = available(&manifest, Some(apk.size));
    with_inner(app, |inner| {
        if inner.available.as_ref().map(|a| &a.version) != Some(&found.version) {
            discard_apk(inner);
            inner.phase = Phase::Idle;
        }
        inner.apk = Some((apk, android.version_code));
    });
    Ok(Some(found))
}

#[cfg(target_os = "ios")]
async fn find_update(
    _app: &AppHandle,
    _beta: bool,
    _current: &Version,
) -> Result<Option<Available>, String> {
    Ok(None)
}

#[cfg(target_os = "android")]
fn discard_apk(inner: &mut Inner) {
    if let Some(path) = inner.apk_path.take() {
        let _ = crate::android::call("update.discard", &path);
    }
}

// ---------------------------------------------------------------------------- check

/// Checks for an update. Automatic checks (`manual == false`) only run when the user agreed to
/// them and the last one is a day old.
pub async fn check(app: AppHandle, manual: bool) -> Result<UpdateStatus, String> {
    let prefs = app.state::<AppState>().prefs.lock().unwrap().clone();
    if !manual
        && (prefs.update_check != Some(true)
            || now_ms().saturating_sub(prefs.update_last_check) < CHECK_INTERVAL_MS)
    {
        return Ok(status(&app));
    }
    if !configured() {
        return Err("this build has no update key".into());
    }
    let already = with_inner(&app, |inner| {
        let already =
            inner.checking || matches!(inner.phase, Phase::Downloading | Phase::Installing);
        if !already {
            inner.checking = true;
            inner.error = None;
        }
        already
    });
    if already {
        return Ok(status(&app));
    }
    emit(&app);

    let current = app.package_info().version.clone();
    let result = find_update(&app, prefs.update_beta, &current).await;
    save_prefs(&app, |p| p.update_last_check = now_ms());
    let found = with_inner(&app, |inner| {
        inner.checking = false;
        match result {
            Ok(found) => {
                if found.is_none() && inner.phase != Phase::Installing {
                    inner.phase = Phase::Idle;
                }
                inner.available = found.clone();
                found
            }
            Err(e) => {
                inner.error = Some(e);
                None
            }
        }
    });
    emit(&app);

    if let Some(found) = found {
        let skipped = prefs.update_skip.as_deref() == Some(found.version.as_str());
        if !skipped && prefs.update_notified.as_deref() != Some(found.version.as_str()) {
            notify_available(&app, &found);
            save_prefs(&app, |p| p.update_notified = Some(found.version.clone()));
        }
        if !skipped && prefs.update_auto && install_kind().can_install() && auto_download_allowed()
        {
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let _ = download(app, true).await;
            });
        }
    }
    let status = status(&app);
    match status.error.clone() {
        Some(e) if manual => Err(e),
        _ => Ok(status),
    }
}

/// Android downloads on its own only on an unmetered network.
fn auto_download_allowed() -> bool {
    #[cfg(target_os = "android")]
    return device().map(|d| d.unmetered).unwrap_or(false);
    #[cfg(target_os = "ios")]
    return false;
    #[cfg(desktop)]
    true
}

/// Desktop: checks a minute after start, then every hour whether a day has passed.
/// Android checks when the app comes to the front (the UI calls `update_check`).
#[cfg(desktop)]
pub fn spawn_scheduler(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(60)).await;
        loop {
            if let Err(e) = check(app.clone(), false).await {
                eprintln!("freedrop: update check failed: {e}");
            }
            tokio::time::sleep(Duration::from_secs(60 * 60)).await;
        }
    });
}

pub fn skip(app: &AppHandle, version: Option<String>) -> UpdateStatus {
    save_prefs(app, |p| p.update_skip = version);
    emit(app);
    status(app)
}

/// The user changed a setting that decides what to look for: look again soon.
pub fn settings_changed(app: &AppHandle, channel_changed: bool) {
    if channel_changed {
        save_prefs(app, |p| p.update_last_check = 0);
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let _ = check(app, false).await;
    });
}

// ---------------------------------------------------------------------------- notifications

#[cfg(desktop)]
fn notify_available(app: &AppHandle, found: &Available) {
    use tauri_plugin_notification::NotificationExt;
    let (title, body) = if zh(app) {
        (
            format!("FreeDrop {} 可用", found.version),
            "打开 FreeDrop 的设置即可更新。".to_string(),
        )
    } else {
        (
            format!("FreeDrop {} is available", found.version),
            "Open FreeDrop's settings to update.".to_string(),
        )
    };
    let _ = app.notification().builder().title(title).body(body).show();
}

#[cfg(target_os = "android")]
fn notify_available(_app: &AppHandle, found: &Available) {
    let _ = crate::android::call(
        "update.notify",
        &serde_json::json!({ "state": "available", "version": found.version }).to_string(),
    );
}

#[cfg(target_os = "ios")]
fn notify_available(_app: &AppHandle, _found: &Available) {}

// ---------------------------------------------------------------------------- download

fn progress(app: &AppHandle, chunk: u64, total: Option<u64>) {
    let send = with_inner(app, |inner| {
        inner.done += chunk;
        if total.is_some() {
            inner.total = total;
        }
        let percent = match inner.total {
            Some(t) if t > 0 => (inner.done * 100 / t) as i32,
            _ => (inner.done / (1024 * 1024)) as i32,
        };
        let send = percent != inner.sent_percent;
        inner.sent_percent = percent;
        send
    });
    if send {
        emit(app);
    }
}

/// Android: Kotlin reports download progress as "done total".
#[cfg(target_os = "android")]
pub fn android_progress(app: &AppHandle, payload: &str) {
    let mut parts = payload.split_whitespace().map(|p| p.parse::<u64>().ok());
    if let (Some(Some(done)), Some(total)) = (parts.next(), parts.next()) {
        let before = with_inner(app, |inner| inner.done);
        progress(app, done.saturating_sub(before), total.filter(|t| *t > 0));
    }
}

/// Downloads and verifies the available update.
pub async fn download(app: AppHandle, auto: bool) -> Result<UpdateStatus, String> {
    if !install_kind().can_install() {
        return Err("this installation cannot update itself".into());
    }
    let start = with_inner(&app, |inner| {
        if inner.available.is_none() {
            return Err("no update to download".to_string());
        }
        if matches!(
            inner.phase,
            Phase::Downloading | Phase::Ready | Phase::Installing
        ) {
            return Ok(false);
        }
        inner.phase = Phase::Downloading;
        inner.error = None;
        inner.done = 0;
        inner.total = None;
        inner.sent_percent = -1;
        Ok(true)
    })?;
    if !start {
        return Ok(status(&app));
    }
    emit(&app);
    let result = download_inner(&app).await;
    let ok = result.is_ok();
    with_inner(&app, |inner| match result {
        Ok(()) => inner.phase = Phase::Ready,
        Err(e) => {
            inner.phase = Phase::Failed;
            inner.error = Some(e);
        }
    });
    emit(&app);
    #[cfg(target_os = "android")]
    if ok && auto {
        if let Some(found) = status(&app).available {
            let _ = crate::android::call(
                "update.notify",
                &serde_json::json!({ "state": "ready", "version": found.version }).to_string(),
            );
        }
    }
    #[cfg(not(target_os = "android"))]
    let _ = auto;
    let status = status(&app);
    match status.error.clone() {
        Some(e) if !ok => Err(e),
        _ => Ok(status),
    }
}

#[cfg(desktop)]
fn updater(app: &AppHandle, for_exit: bool) -> Result<tauri_plugin_updater::Updater, String> {
    use tauri_plugin_updater::UpdaterExt;
    let endpoint = verify::stable_url(verify::DESKTOP_MANIFEST)
        .parse()
        .map_err(|e| format!("{e}"))?;
    let mut builder = app
        .updater_builder()
        .pubkey(PUBKEY)
        .endpoints(vec![endpoint])
        .map_err(|e| e.to_string())?
        .timeout(Duration::from_secs(15 * 60));
    if for_exit {
        // Quitting: no window, no restart.
        if install_kind() == InstallKind::Nsis {
            builder = builder.installer_arg("/S");
        }
    } else {
        // Windows ends the process right after starting the installer: stop the node first.
        let node = app.state::<AppState>().node.clone();
        builder = builder.on_before_exit(move || {
            let node = node.clone();
            tauri::async_runtime::block_on(async move { node.shutdown().await });
        });
    }
    builder.build().map_err(|e| e.to_string())
}

/// The plugin's update for the verified manifest. `restore_update` requests nothing and always
/// requires the installer's signature to name the announced version.
#[cfg(desktop)]
fn plugin_update(app: &AppHandle, for_exit: bool) -> Result<tauri_plugin_updater::Update, String> {
    let manifest = with_inner(app, |inner| inner.manifest.clone()).ok_or("no verified manifest")?;
    updater(app, for_exit)?
        .restore_update(manifest)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "no longer newer than this version".to_string())
}

#[cfg(desktop)]
async fn download_inner(app: &AppHandle) -> Result<(), String> {
    let update = plugin_update(app, false)?;
    let progress_app = app.clone();
    let bytes = update
        .download(
            move |chunk, total| progress(&progress_app, chunk as u64, total),
            || {},
        )
        .await
        .map_err(|e| e.to_string())?;
    with_inner(app, |inner| inner.ready = Some((update, bytes)));
    Ok(())
}

#[cfg(target_os = "ios")]
async fn download_inner(_app: &AppHandle) -> Result<(), String> {
    Err(NO_UPDATES_ON_IOS.into())
}

#[cfg(target_os = "android")]
async fn download_inner(app: &AppHandle) -> Result<(), String> {
    let (apk, version_code) =
        with_inner(app, |inner| inner.apk.clone()).ok_or("no package chosen")?;
    let version = with_inner(app, |inner| {
        inner
            .available
            .as_ref()
            .and_then(|a| verify::parse_version(&a.version))
    })
    .ok_or("no update")?;
    let request = serde_json::json!({ "url": apk.url, "size": apk.size, "name": apk.file_name() })
        .to_string();
    let path = tauri::async_runtime::spawn_blocking(move || {
        crate::android::call("update.download", &request)
    })
    .await
    .map_err(|e| e.to_string())??;
    let checked = (|| -> Result<(), String> {
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        verify::verify_apk(&bytes, &apk, &version, PUBKEY)?;
        drop(bytes);
        let info = crate::android::call("update.inspect", &path)?;
        let info: serde_json::Value = serde_json::from_str(&info).map_err(|e| e.to_string())?;
        if info.get("packageName").and_then(serde_json::Value::as_str)
            != Some("app.freedrop.android")
        {
            return Err("the package is not FreeDrop".into());
        }
        if info.get("versionCode").and_then(serde_json::Value::as_i64) != Some(version_code) {
            return Err("the package's versionCode differs from the manifest".into());
        }
        if info.get("sameSigner").and_then(serde_json::Value::as_bool) != Some(true) {
            return Err("the package is not signed by FreeDrop's key".into());
        }
        Ok(())
    })();
    match checked {
        Ok(()) => {
            with_inner(app, |inner| inner.apk_path = Some(path));
            Ok(())
        }
        Err(e) => {
            let _ = crate::android::call("update.discard", &path);
            Err(format!("verification failed: {e}"))
        }
    }
}

// ---------------------------------------------------------------------------- install

/// Installs the downloaded update. Desktop: Windows ends the app (the installer starts it
/// again); Linux restarts it. Android: the system asks the user to confirm.
pub async fn install(app: AppHandle) -> Result<String, String> {
    if busy(&app) {
        return Err("busy".into());
    }
    install_inner(app).await
}

#[cfg(desktop)]
async fn install_inner(app: AppHandle) -> Result<String, String> {
    let (update, bytes) =
        with_inner(&app, |inner| inner.ready.take()).ok_or("nothing downloaded")?;
    with_inner(&app, |inner| inner.phase = Phase::Installing);
    emit(&app);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let r = update.install(&bytes);
        (r, update, bytes)
    })
    .await
    .map_err(|e| e.to_string())?;
    match result {
        (Ok(()), _, _) => {
            // Windows does not get here. Linux: the new AppImage / package is in place.
            app.restart();
        }
        (Err(e), update, bytes) => {
            with_inner(&app, |inner| {
                inner.ready = Some((update, bytes));
                inner.phase = Phase::Ready;
                inner.error = Some(e.to_string());
            });
            emit(&app);
            Err(e.to_string())
        }
    }
}

#[cfg(target_os = "ios")]
async fn install_inner(_app: AppHandle) -> Result<String, String> {
    Err(NO_UPDATES_ON_IOS.into())
}

#[cfg(target_os = "android")]
async fn install_inner(app: AppHandle) -> Result<String, String> {
    let path = with_inner(&app, |inner| inner.apk_path.clone()).ok_or("nothing downloaded")?;
    let answer =
        tauri::async_runtime::spawn_blocking(move || crate::android::call("update.install", &path))
            .await
            .map_err(|e| e.to_string())??;
    if answer == "started" {
        with_inner(&app, |inner| inner.phase = Phase::Installing);
        emit(&app);
    }
    // "needs_permission": the system page for "install unknown apps" is open.
    Ok(answer)
}

/// Android: how the system installer ended ("cancelled" | "failed: ..."). Success ends this
/// process, so it is never reported.
#[cfg(target_os = "android")]
pub fn android_install_result(app: &AppHandle, result: &str) {
    with_inner(app, |inner| {
        inner.phase = Phase::Ready;
        if result != "cancelled" {
            inner.error = Some(result.trim_start_matches("failed: ").to_string());
        }
    });
    emit(app);
}

/// Desktop, the app is quitting: with "automatic updates" on, install what was downloaded
/// (NSIS silently, AppImage by replacing the file). The node is already shut down.
#[cfg(desktop)]
pub fn install_on_exit(app: &AppHandle) {
    let auto = app.state::<AppState>().prefs.lock().unwrap().update_auto;
    if !auto || !install_kind().installs_on_exit() {
        return;
    }
    let Some((_, bytes)) = with_inner(app, |inner| inner.ready.take()) else {
        return;
    };
    match plugin_update(app, true) {
        Ok(update) => {
            if let Err(e) = update.restart_after_install(false).install(&bytes) {
                eprintln!("freedrop: installing the update on exit failed: {e}");
            }
        }
        Err(e) => eprintln!("freedrop: installing the update on exit failed: {e}"),
    }
}
