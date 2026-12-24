//! Android glue between the core and the Kotlin side (`gen/android/.../Native.kt`).
//!
//! On Android the node does not belong to the Tauri window: the process may be alive with only
//! the foreground service (no activity, no webview), and it must still be discoverable and able
//! to receive. So `FreeDropApp.onCreate` starts the node through [`Java_app_freedrop_android_Native_start`]
//! before any activity exists, and the Tauri setup just picks it up ([`node`]).
//!
//! The bridge is deliberately small and string based:
//!
//!   Kotlin -> Rust   `Native.start(config)`, `Native.toCore(kind, payload)`,
//!                    `Native.clipboardCopied(text, png, sensitive)`, `Native.clipboardImage(token)`,
//!                    `Native.bleReceived(payload, address)`, `Native.bleStatus(advertising, scanning)`,
//!                    `Native.bleWritten(client, offset, value)`, `Native.bleRead(client, offset)`,
//!                    `Native.bleGone(client)`
//!   Rust -> Kotlin   `Native.fromCore(kind, payload): String`   (see [`call`])
//!
//! Payloads are JSON or plain strings; clipboard images travel as byte arrays.

use std::fs::File;
use std::os::fd::FromRawFd;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use freedrop_ble::{AdvertisingStatus, Radio, RadioSink};
use freedrop_clipboard::{AndroidClipboard, AndroidPort, LocalCopy};
use freedrop_core::{
    Direction, Event, Node, PairingState, ProfileConfig, SendFile, Transfer, TransferId,
    TransferState, Visibility,
};
use freedrop_net::NetConfig;
use jni::objects::{GlobalRef, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jbyteArray, jint, jlong, jstring};
use jni::{JNIEnv, JavaVM};
use serde::Deserialize;
use serde_json::{json, Value};
use tauri::{AppHandle, Emitter};
use tokio::sync::broadcast::error::RecvError;

use crate::model;

const FROM_CORE_SIG: &str = "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;";

struct Bridge {
    vm: JavaVM,
    /// `app.freedrop.android.Native`. Cached because `FindClass` on a native thread only sees
    /// system classes.
    class: GlobalRef,
}

struct Core {
    node: Node,
    data_dir: PathBuf,
    clipboard: Arc<AndroidClipboard>,
}

static BRIDGE: OnceLock<Bridge> = OnceLock::new();
static CORE: OnceLock<Core> = OnceLock::new();
/// `filesDir/core`, known even when the core failed to start.
static DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn data_dir() -> Option<PathBuf> {
    DATA_DIR.get().cloned()
}
static START_ERROR: Mutex<Option<String>> = Mutex::new(None);
static APP: Mutex<Option<AppHandle>> = Mutex::new(None);

/// The node started by the Android application class, with its data directory.
pub fn node() -> Result<(Node, PathBuf), String> {
    match CORE.get() {
        Some(core) => Ok((core.node.clone(), core.data_dir.clone())),
        None => Err(START_ERROR
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_else(|| "the FreeDrop core was not started by the application".into())),
    }
}

/// Lets Kotlin-originated events reach the webview.
pub fn attach_app(app: AppHandle) {
    *APP.lock().unwrap() = Some(app);
}

// ---------------------------------------------------------------------------- Rust -> Kotlin

/// Call `Native.fromCore(kind, payload)` and return its result. Blocks for as long as the Kotlin
/// handler takes; do not call it from an async task for the slow kinds (`publish`, `open_uris`).
pub fn call(kind: &str, payload: &str) -> Result<String, String> {
    let bridge = BRIDGE
        .get()
        .ok_or("the Android bridge is not initialised")?;
    let mut env = bridge
        .vm
        .attach_current_thread()
        .map_err(|e| format!("cannot attach to the JVM: {e}"))?;
    let result = env.with_local_frame(8, |env| -> jni::errors::Result<String> {
        let kind = env.new_string(kind)?;
        let payload = env.new_string(payload)?;
        let class: &JClass = bridge.class.as_obj().into();
        let value = env
            .call_static_method(
                class,
                "fromCore",
                FROM_CORE_SIG,
                &[JValue::Object(&kind), JValue::Object(&payload)],
            )?
            .l()?;
        if value.is_null() {
            return Ok(String::new());
        }
        let text: String = env.get_string(&JString::from(value))?.into();
        Ok(text)
    });
    if env.exception_check().unwrap_or(false) {
        let _ = env.exception_describe();
        let _ = env.exception_clear();
    }
    result.map_err(|e| format!("Native.fromCore({kind}) failed: {e}"))
}

fn log(message: &str) {
    let _ = call("log", message);
}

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

// ---------------------------------------------------------------------------- Bluetooth LE

/// The radio of the `ble` discovery backend is `BleRadio.kt`: Android's Bluetooth API is a Java
/// API. Commands go out through [`call`] (Kotlin only notes the wish and returns); advertisements
/// and status come back through `Native.bleReceived` / `Native.bleStatus`.
struct KotlinRadio;

static BLE_SINK: OnceLock<RadioSink> = OnceLock::new();

impl Radio for KotlinRadio {
    fn attach(&self, sink: RadioSink) {
        let _ = BLE_SINK.set(sink);
    }

    fn advertise(&self, payload: Option<&[u8]>) -> Result<(), String> {
        let hex: String = payload
            .unwrap_or_default()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        call("ble.advertise", &hex).map(drop)
    }

    fn scan(&self, on: bool) -> Result<(), String> {
        call("ble.scan", if on { "1" } else { "0" }).map(drop)
    }

    /// Blocks until `BleGatt.exchange` is through (a few seconds at most).
    fn exchange(&self, address: u64, written: &[u8]) -> Result<Vec<u8>, String> {
        let hex: String = written.iter().map(|byte| format!("{byte:02x}")).collect();
        let answer = call("ble.exchange", &format!("{address:012x}:{hex}"))?;
        (0..answer.len() / 2)
            .map(|at| {
                u8::from_str_radix(&answer[at * 2..at * 2 + 2], 16).map_err(|e| e.to_string())
            })
            .collect()
    }

    fn connectable(&self, address: u64) -> Option<bool> {
        match call("ble.connectable", &format!("{address:012x}"))
            .ok()?
            .as_str()
        {
            "1" => Some(true),
            "0" => Some(false),
            _ => None,
        }
    }

    fn servers(&self) -> Vec<u64> {
        call("ble.servers", "")
            .unwrap_or_default()
            .split(',')
            .filter_map(|address| u64::from_str_radix(address, 16).ok())
            .collect()
    }
}

// ---------------------------------------------------------------------------- Wi-Fi Direct

/// Direct links (S2b-2) go through `WifiLink.kt`: Android's Wi-Fi Direct API is a Java API. Each
/// call blocks until the group is up, joined or gone (or has failed); errors come back as the
/// exception text.
struct KotlinLink;

impl freedrop_link::LinkDriver for KotlinLink {
    fn can_host(&self) -> bool {
        true
    }

    fn can_join(&self) -> bool {
        true
    }

    fn host(
        &self,
        ssid: &str,
        passphrase: &str,
    ) -> Result<freedrop_core::backend::HostedLink, String> {
        let request = serde_json::json!({ "ssid": ssid, "passphrase": passphrase });
        let answer: serde_json::Value =
            serde_json::from_str(&call("wifi.host", &request.to_string())?)
                .map_err(|e| e.to_string())?;
        let address = answer["address"]
            .as_str()
            .and_then(|a| a.parse().ok())
            .ok_or("no group address")?;
        Ok(freedrop_core::backend::HostedLink {
            ssid: answer["ssid"].as_str().unwrap_or(ssid).to_owned(),
            passphrase: answer["passphrase"]
                .as_str()
                .unwrap_or(passphrase)
                .to_owned(),
            address,
            prefix: answer["prefix"]
                .as_u64()
                .and_then(|p| u8::try_from(p).ok())
                .unwrap_or(24),
            frequency: answer["frequency"]
                .as_u64()
                .and_then(|f| u16::try_from(f).ok())
                .filter(|f| *f > 0),
        })
    }

    fn join(&self, credentials: &freedrop_core::link::LinkCredentials) -> Result<(), String> {
        let request = serde_json::json!({
            "ssid": credentials.ssid,
            "passphrase": credentials.passphrase,
            "frequency": credentials.frequency.unwrap_or(0),
            "host": credentials.endpoint.ip().to_string(),
        });
        call("wifi.join", &request.to_string()).map(drop)
    }

    fn release(&self) {
        let _ = call("wifi.release", "");
    }
}

// ---------------------------------------------------------------------------- logging

/// Sends what the FreeDrop crates log through `tracing` to logcat: warnings and errors, plus the
/// debug output of the Bluetooth backend (rare: one line per device found or lost).
struct Logcat;

struct LogLine(String);

impl tracing::field::Visit for LogLine {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        use std::fmt::Write;
        let _ = match field.name() {
            "message" => write!(self.0, "{value:?}"),
            name => write!(self.0, " {name}={value:?}"),
        };
    }
}

impl tracing::Subscriber for Logcat {
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        let (level, target) = (*metadata.level(), metadata.target());
        // Clipboard lines name types, sizes and offer ids, never content (protocol 8.3).
        (level <= tracing::Level::WARN && target.starts_with("freedrop_"))
            || (level <= tracing::Level::DEBUG
                && [
                    "freedrop_ble",
                    "freedrop_core::node::clip",
                    "freedrop_clipboard",
                ]
                .iter()
                .any(|prefix| target.starts_with(prefix)))
    }

    fn event(&self, event: &tracing::Event<'_>) {
        let metadata = event.metadata();
        let mut line = LogLine(format!("{} {}: ", metadata.level(), metadata.target()));
        event.record(&mut line);
        log(&line.0);
    }

    // Spans are not shown.
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

// ---------------------------------------------------------------------------- start-up

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StartConfig {
    data_dir: String,
    /// Where the core stores received files before Kotlin publishes them through MediaStore.
    incoming_dir: String,
    device_name: String,
    /// The debugging switch from before Bluetooth discovery had a setting (`BleRadio.enabled`).
    /// Only counts until the user picks a mode in the settings; see `ble.rs`.
    #[serde(default)]
    ble: bool,
}

fn start(config: &str) -> Result<(), String> {
    if CORE.get().is_some() {
        return Ok(());
    }
    let config: StartConfig =
        serde_json::from_str(config).map_err(|e| format!("bad start configuration: {e}"))?;
    let _ = tracing::subscriber::set_global_default(Logcat);
    let data_dir = PathBuf::from(&config.data_dir);
    let _ = DATA_DIR.set(data_dir.clone());
    // The Bluetooth backend is always part of the node; whether it does anything is the user's
    // setting, applied through the switch. While it is off the radio (BleRadio.kt) is never asked
    // for anything. No window yet: the application class starts the node.
    freedrop_ble::install_radio(Arc::new(KotlinRadio));
    let ble_control = crate::ble::init(&crate::state::load_prefs(&data_dir), config.ble, false);
    let link: Arc<dyn freedrop_core::backend::Link> =
        Arc::new(freedrop_link::BridgedLink::new(Arc::new(KotlinLink)));
    let net = NetConfig {
        ble: true,
        ble_control,
        links: vec![link],
        ..NetConfig::default()
    };
    // The core's default name comes from the host name, which is "localhost" on Android. Only a
    // fresh profile gets the model name; later the name is whatever the user set.
    let fresh = !data_dir.join("settings.json").exists();
    let profile = ProfileConfig {
        data_dir: Some(data_dir.clone()),
        device_name: fresh.then(|| config.device_name.clone()),
        download_dir: Some(PathBuf::from(&config.incoming_dir)),
    };
    let (node, clipboard) = tauri::async_runtime::block_on(async {
        let node = match freedrop_net::start_node(profile.clone(), net.clone()).await {
            Ok(node) => node,
            // A model name the core refuses must not keep the app from starting.
            Err(freedrop_core::Error::InvalidInput(_)) if fresh => freedrop_net::start_node(
                ProfileConfig {
                    device_name: Some("Android".into()),
                    ..profile
                },
                net,
            )
            .await
            .map_err(|e| e.to_string())?,
            Err(e) => return Err(e.to_string()),
        };
        let clipboard = Arc::new(AndroidClipboard::new(Arc::new(Port)));
        if let Err(e) = node.clipboard_start(clipboard.clone()) {
            node.clipboard_mark_unsupported(e.to_string());
        }
        Ok::<_, String>((node, clipboard))
    })?;
    spawn_event_pump(node.clone());
    let _ = CORE.set(Core {
        node,
        data_dir,
        clipboard,
    });
    Ok(())
}

/// What the foreground service needs to decide whether it should run and what to show.
fn state_json(node: &Node) -> Value {
    let visibility = node.get_visibility();
    let mine = node.list_my_devices();
    let me = node.get_self();
    let active = node
        .list_transfers()
        .iter()
        .filter(|t| !t.state.is_final())
        .count();
    json!({
        "visibility": match visibility.mode {
            Visibility::Off => "off",
            Visibility::Mine => "mine",
            Visibility::Everyone => "everyone",
        },
        "expiresAt": visibility.everyone_until,
        "deviceName": me.name,
        "myDevices": mine.iter().filter(|d| d.id != me.id).count(),
        "onlineMine": mine.iter().filter(|d| d.id != me.id && d.online).count(),
        "activeTransfers": active,
        "pairing": matches!(node.pairing_state(), PairingState::Hosting { .. } | PairingState::Joining),
        "clipboard": node.clipboard_status().enabled,
    })
}

fn transfer_json(t: &Transfer, text: Option<&str>) -> String {
    serde_json::to_string(&model::transfer(t, text, None)).unwrap_or_default()
}

/// Forwards core events to Kotlin (service state, notifications) whether or not a webview
/// exists. JNI calls happen on one dedicated, permanently attached thread.
fn spawn_event_pump(node: Node) {
    let (tx, rx) = mpsc::channel::<(&'static str, String)>();
    std::thread::Builder::new()
        .name("freedrop-bridge".into())
        .spawn(move || {
            if let Some(bridge) = BRIDGE.get() {
                let _ = bridge.vm.attach_current_thread_permanently();
            }
            while let Ok((kind, payload)) = rx.recv() {
                let _ = call(kind, &payload);
            }
        })
        .expect("cannot start the bridge thread");

    let mut events = node.subscribe();
    tauri::async_runtime::spawn(async move {
        let mut last_state = String::new();
        let mut push_state = |tx: &mpsc::Sender<(&'static str, String)>| {
            let state = state_json(&node).to_string();
            if state != last_state {
                last_state.clone_from(&state);
                let _ = tx.send(("event.state", state));
            }
        };
        push_state(&tx);
        loop {
            match events.recv().await {
                Ok(Event::TransferUpdated(t)) => {
                    let _ = tx.send(("event.transfer", transfer_json(&t, None)));
                    if t.direction == Direction::Receive
                        && t.state == TransferState::Done
                        && !t.saved_paths.is_empty()
                    {
                        publish(&t);
                    }
                    push_state(&tx);
                }
                Ok(Event::IncomingRequest(request)) => {
                    let _ = tx.send((
                        "event.incoming",
                        transfer_json(&request.transfer, request.text_preview.as_deref()),
                    ));
                    push_state(&tx);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => push_state(&tx),
                Err(RecvError::Closed) => break,
            }
        }
    });
}

/// Received files sit in the app's private "incoming" directory; Kotlin moves them into the
/// shared Download / Pictures / Movies collections through MediaStore and notifies the user.
fn publish(t: &Transfer) {
    let payload = json!({
        "id": t.id.to_string(),
        "peerName": t.peer_name,
        "paths": t.saved_paths.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>(),
    })
    .to_string();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(e) = call("publish", &payload) {
            log(&format!("publishing received files failed: {e}"));
        }
        emit_ui("android_received", Value::Null);
    });
}

fn emit_ui(event: &str, payload: Value) {
    if let Some(app) = APP.lock().unwrap().as_ref() {
        let _ = app.emit(event, payload);
    }
}

// ---------------------------------------------------------------------------- used by commands.rs

#[derive(Deserialize)]
struct OpenedUri {
    #[serde(default)]
    fd: i32,
    #[serde(default)]
    name: String,
    #[serde(default)]
    mtime: Option<i64>,
    #[serde(default)]
    error: Option<String>,
}

/// Turn `content://` URIs into open files. Kotlin opens them with the ContentResolver (which is
/// what holds the permission grant) and hands over detached file descriptors; the bytes are then
/// streamed from the descriptor like any file. Blocking.
pub fn open_uris(uris: &[String]) -> Result<Vec<SendFile>, String> {
    let request = serde_json::to_string(uris).map_err(|e| e.to_string())?;
    let opened: Vec<OpenedUri> = serde_json::from_str(&call("open_uris", &request)?)
        .map_err(|e| format!("bad open_uris reply: {e}"))?;
    // Take ownership of every descriptor first so none leaks if one entry failed.
    let mut files = Vec::new();
    let mut failure = None;
    for entry in opened {
        match entry.error {
            Some(error) => failure = Some(error),
            None if entry.fd >= 0 => {
                // SAFETY: Kotlin detached this descriptor (`ParcelFileDescriptor.detachFd`) for us;
                // nothing else owns it.
                let file = unsafe { File::from_raw_fd(entry.fd) };
                files.push(SendFile {
                    name: entry.name,
                    file,
                    mtime: entry.mtime,
                });
            }
            None => failure = Some("no file descriptor".into()),
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(files),
    }
}

// ---------------------------------------------------------------------------- Kotlin -> Rust

fn to_core(kind: &str, payload: &str) -> Result<String, String> {
    if kind == "ui_event" {
        let value: Value = serde_json::from_str(payload).unwrap_or(Value::Null);
        let event = value
            .get("event")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        emit_ui(&event, value.get("payload").cloned().unwrap_or(Value::Null));
        return Ok(String::new());
    }
    if kind == "ime_relay" {
        return Ok(if crate::android_ime::relay() {
            "1"
        } else {
            "0"
        }
        .into());
    }
    if kind == "window" {
        // The window came on screen ("1") or left it: Bluetooth discovery may follow it.
        crate::ble::set_window_open(payload == "1");
        return Ok(String::new());
    }
    // Updates (Updater.kt): download progress "done total", and how the system installer ended.
    if kind == "update_progress" || kind == "update_result" {
        if let Some(app) = APP.lock().unwrap().clone() {
            if kind == "update_progress" {
                crate::update::android_progress(&app, payload);
            } else {
                crate::update::android_install_result(&app, payload);
            }
        }
        return Ok(String::new());
    }
    let core = CORE.get().ok_or("the core is not running")?;
    let node = &core.node;
    // The core's facade may spawn tasks; give this (non-runtime) thread a runtime context.
    let _guard = tauri::async_runtime::handle().inner().enter();
    match kind {
        "state" => Ok(state_json(node).to_string()),
        "set_visibility" => {
            let mode = match payload {
                "off" => Visibility::Off,
                "mine" => Visibility::Mine,
                "everyone" => Visibility::Everyone,
                other => return Err(format!("unknown visibility mode: {other}")),
            };
            node.set_visibility(mode);
            Ok(String::new())
        }
        "respond" => {
            let value: Value = serde_json::from_str(payload).map_err(|e| e.to_string())?;
            let id: TransferId = value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .parse()
                .map_err(|_| "bad transfer id")?;
            let accept = value
                .get("accept")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            node.respond_incoming(id, accept)
                .map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        "cancel" => {
            let id: TransferId = payload.parse().map_err(|_| "bad transfer id")?;
            node.cancel_transfer(id).map_err(|e| e.to_string())?;
            Ok(String::new())
        }
        "network_changed" => {
            let node = node.clone();
            tauri::async_runtime::spawn(async move { node.network_changed().await });
            Ok(String::new())
        }
        other => Err(format!("unknown request: {other}")),
    }
}

fn java_string(env: &mut JNIEnv, value: &JString) -> String {
    if value.is_null() {
        return String::new();
    }
    env.get_string(value).map(Into::into).unwrap_or_default()
}

fn new_java_string(env: &mut JNIEnv, value: &str) -> jstring {
    env.new_string(value)
        .map(|s| s.into_raw())
        .unwrap_or(std::ptr::null_mut())
}

/// `Native.start(config: String): String` - returns "" or the reason the core could not start.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_start<'l>(
    mut env: JNIEnv<'l>,
    class: JClass<'l>,
    config: JString<'l>,
) -> jstring {
    if BRIDGE.get().is_none() {
        if let (Ok(vm), Ok(class)) = (env.get_java_vm(), env.new_global_ref(&class)) {
            let _ = BRIDGE.set(Bridge { vm, class });
        }
    }
    let config = java_string(&mut env, &config);
    let result = catch_unwind(AssertUnwindSafe(|| start(&config)))
        .unwrap_or_else(|_| Err("the core panicked while starting".into()));
    let message = match result {
        Ok(()) => String::new(),
        Err(message) => {
            // Also to logcat: the dialog alone is gone once dismissed.
            log(&format!(
                "ERROR freedrop: the core could not start: {message}"
            ));
            *START_ERROR.lock().unwrap() = Some(message.clone());
            message
        }
    };
    new_java_string(&mut env, &message)
}

/// `Native.toCore(kind: String, payload: String): String` - the result, or "error: ..." .
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_toCore<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    kind: JString<'l>,
    payload: JString<'l>,
) -> jstring {
    let kind = java_string(&mut env, &kind);
    let payload = java_string(&mut env, &payload);
    let result = catch_unwind(AssertUnwindSafe(|| to_core(&kind, &payload)))
        .unwrap_or_else(|_| Err("panic".into()));
    let reply = result.unwrap_or_else(|e| format!("error: {e}"));
    new_java_string(&mut env, &reply)
}

/// `Native.clipboardCopied(text: String?, png: ByteArray?, sensitive: Boolean)` - the user copied
/// something on this device (never called for clips FreeDrop wrote).
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_clipboardCopied<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    text: JString<'l>,
    png: JByteArray<'l>,
    sensitive: jboolean,
) {
    let Some(core) = CORE.get() else { return };
    let text = (!text.is_null()).then(|| java_string(&mut env, &text));
    let png = if png.is_null() {
        None
    } else {
        env.convert_byte_array(&png).ok()
    };
    let copy = LocalCopy {
        text,
        png,
        sensitive: sensitive != 0,
    };
    let _ = catch_unwind(AssertUnwindSafe(|| core.clipboard.local_copy(copy)));
}

/// `Native.clipboardImage(token: String): ByteArray?` - the PNG behind a clipboard URI, fetched
/// from the device that offered it. Blocks on the network; null when the offer is gone.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_clipboardImage<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    token: JString<'l>,
) -> jbyteArray {
    let token = java_string(&mut env, &token);
    let data = CORE
        .get()
        .and_then(|core| catch_unwind(AssertUnwindSafe(|| core.clipboard.read_image(&token))).ok())
        .and_then(Result::ok);
    match data.and_then(|data| env.byte_array_from_slice(&data).ok()) {
        Some(array) => array.into_raw(),
        None => JObject::null().into_raw(),
    }
}

/// `Native.bleReceived(payload: ByteArray, address: Long)` - a FreeDrop advertisement arrived.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_bleReceived<'l>(
    env: JNIEnv<'l>,
    _class: JClass<'l>,
    payload: JByteArray<'l>,
    address: jlong,
) {
    let Some(sink) = BLE_SINK.get() else { return };
    if payload.is_null() {
        return;
    }
    if let Ok(payload) = env.convert_byte_array(&payload) {
        let _ = catch_unwind(AssertUnwindSafe(|| sink.received(&payload, address as u64)));
    }
}

/// `Native.bleWritten(client: String, offset: Int, value: ByteArray): Boolean` - a connected
/// device wrote to the FreeDrop characteristic.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_bleWritten<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    client: JString<'l>,
    offset: jint,
    value: JByteArray<'l>,
) -> jboolean {
    let Some(sink) = BLE_SINK.get() else { return 0 };
    let client = java_string(&mut env, &client);
    let (Ok(offset), false) = (usize::try_from(offset), value.is_null()) else {
        return 0;
    };
    let Ok(value) = env.convert_byte_array(&value) else {
        return 0;
    };
    let accepted =
        catch_unwind(AssertUnwindSafe(|| sink.written(&client, offset, &value))).unwrap_or(false);
    jboolean::from(accepted)
}

/// `Native.bleRead(client: String, offset: Int): ByteArray?` - a connected device reads the
/// FreeDrop characteristic.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_bleRead<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    client: JString<'l>,
    offset: jint,
) -> jbyteArray {
    let client = java_string(&mut env, &client);
    let value = BLE_SINK
        .get()
        .zip(usize::try_from(offset).ok())
        .and_then(|(sink, offset)| {
            catch_unwind(AssertUnwindSafe(|| sink.read(&client, offset))).ok()
        });
    match value.and_then(|value| env.byte_array_from_slice(&value).ok()) {
        Some(array) => array.into_raw(),
        None => JObject::null().into_raw(),
    }
}

/// `Native.bleGone(client: String)` - a connected device disconnected.
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_bleGone<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    client: JString<'l>,
) {
    let Some(sink) = BLE_SINK.get() else { return };
    let client = java_string(&mut env, &client);
    let _ = catch_unwind(AssertUnwindSafe(|| sink.gone(&client)));
}

/// `Native.bleStatus(advertising: String, scanning: Boolean)` - what the radio does now;
/// `advertising` is "off", "starting", "on" or "failed: reason".
#[no_mangle]
pub extern "system" fn Java_app_freedrop_android_Native_bleStatus<'l>(
    mut env: JNIEnv<'l>,
    _class: JClass<'l>,
    advertising: JString<'l>,
    scanning: jboolean,
) {
    let Some(sink) = BLE_SINK.get() else { return };
    let advertising = java_string(&mut env, &advertising);
    let status = match advertising.as_str() {
        "on" => AdvertisingStatus::On,
        "starting" => AdvertisingStatus::Starting,
        "off" => AdvertisingStatus::Off,
        other => {
            AdvertisingStatus::Failed(other.strip_prefix("failed: ").unwrap_or(other).to_owned())
        }
    };
    let _ = catch_unwind(AssertUnwindSafe(|| {
        sink.advertising(status);
        sink.scanning(scanning != 0);
    }));
}
