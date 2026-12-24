#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
mod android_ime;
mod ble;
mod commands;
mod error;
mod events;
mod feedback;
#[cfg(target_os = "ios")]
mod ios;
#[cfg(target_os = "linux")]
mod linux_desktop;
mod model;
mod state;
#[cfg(desktop)]
mod tray;
mod update;
#[cfg(windows)]
mod win_theme;

#[cfg(not(target_os = "android"))]
use std::path::PathBuf;

#[cfg(not(target_os = "android"))]
use freedrop_core::ProfileConfig;
#[cfg(not(target_os = "android"))]
use freedrop_net::NetConfig;
#[cfg(desktop)]
use tauri::WindowEvent;
use tauri::{Manager, RunEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use state::AppState;

/// Start the core node. Development overrides (all optional):
///   FREEDROP_DATA_DIR      use this data directory instead of the app data directory
///   FREEDROP_PORT          UDP port for QUIC (default: any free port)
///   FREEDROP_DOWNLOAD_DIR  set (and persist) the download directory
///   FREEDROP_VISIBILITY    start as "off" | "mine" | "everyone" instead of the default
///   FREEDROP_THEME         desktop: "light" | "dark" forces the window theme (default: follow the system)
#[cfg(not(target_os = "android"))]
fn start_core(app: &tauri::App) -> Result<AppState, String> {
    let data_dir = match std::env::var_os("FREEDROP_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => app
            .path()
            .app_data_dir()
            .map_err(|e| format!("cannot find the app data directory: {e}"))?,
    };
    let port = std::env::var("FREEDROP_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    #[cfg(not(target_os = "ios"))]
    let profile = ProfileConfig {
        data_dir: Some(data_dir.clone()),
        device_name: None,
        download_dir: std::env::var_os("FREEDROP_DOWNLOAD_DIR").map(PathBuf::from),
    };
    // iOS: received files go to the app's Documents folder (shown in the Files app), whose
    // path changes with every reinstall or update, so it is set at every start.
    #[cfg(target_os = "ios")]
    let profile = {
        ios::attach_app(app.handle().clone());
        let documents = ios::documents_dir();
        let _ = std::fs::create_dir_all(&documents);
        ProfileConfig {
            data_dir: Some(data_dir.clone()),
            device_name: ios::first_device_name(&data_dir),
            download_dir: Some(documents),
        }
    };
    // Bluetooth LE discovery is always part of the node where a backend exists; whether it does
    // anything is the user's setting, applied through the switch `ble::init` returns.
    let window_open = !std::env::args().any(|a| a == "--minimized");
    let prefs = state::load_prefs(&data_dir);
    let ble_control = ble::init(&prefs, false, window_open);
    // Other vendors' protocols, each behind its switch in settings (all off by default). One mDNS
    // responder serves FreeDrop's own discovery and Quick Share.
    // iOS: none of them are wired up yet, and the app may not open multicast sockets (discovery
    // goes through the system's DNS-SD instead), so there is no hub either.
    #[cfg(target_os = "ios")]
    let (hub, protocols): (_, Vec<std::sync::Arc<freedrop_interop::switch::Switchable>>) =
        (None, Vec::new());
    #[cfg(not(target_os = "ios"))]
    let (hub, protocols) = {
        let hub = freedrop_net::MdnsHub::new().map_err(|e| e.to_string())?;
        let enabled = |p| prefs.protocols.get(&p).copied().unwrap_or(false);
        let mut protocols =
            freedrop_interop::switch::standard_modules(&data_dir, Some(hub.clone()), enabled);
        // AirDrop runs on the awdl0 interface of the FreeDrop AirDrop component; without it, it shows as
        // unavailable with the reason.
        let airdrop_dir = data_dir.join("interop").join("airdrop");
        protocols.insert(
            0,
            freedrop_interop::switch::Switchable::new(
                freedrop_core::external::ProtocolId::AirDrop,
                enabled(freedrop_core::external::ProtocolId::AirDrop),
                Box::new(move || {
                    std::sync::Arc::new(freedrop_proto_airdrop::AirDrop::new(
                        freedrop_proto_airdrop::AirDropConfig::new(airdrop_dir.clone()),
                    ))
                }),
            ),
        );
        (Some(hub), protocols)
    };
    let node = tauri::async_runtime::block_on(freedrop_net::start_node(
        profile,
        NetConfig {
            port,
            ble: ble::supported(),
            ble_control,
            // Only used for devices seen over Bluetooth that share no network with this one, and
            // only hosts when such a device asks (and would be let in).
            #[cfg(not(target_os = "ios"))]
            links: freedrop_link::platform_link().into_iter().collect(),
            #[cfg(target_os = "ios")]
            links: vec![ios::link()],
            mdns_hub: hub,
            external: protocols.iter().map(|p| p.clone() as _).collect(),
            ..NetConfig::default()
        },
    ))
    .map_err(|e| e.to_string())?;
    let visibility = match std::env::var("FREEDROP_VISIBILITY").as_deref() {
        Ok("off") => Some(freedrop_core::Visibility::Off),
        Ok("mine") => Some(freedrop_core::Visibility::Mine),
        Ok("everyone") => Some(freedrop_core::Visibility::Everyone),
        _ => None,
    };
    if let Some(mode) = visibility {
        tauri::async_runtime::block_on(async { node.set_visibility(mode) });
    }
    // Shared clipboard: attach this platform's clipboard. Whether it actually shares is the
    // core's `clipboard_sync` setting (applied immediately, persisted); an unsupported system is
    // recorded in the status (with a reason) instead of failing startup.
    #[cfg(not(target_os = "ios"))]
    let clipboard =
        tauri::async_runtime::block_on(async { freedrop_clipboard::start_system_clipboard(&node) });
    #[cfg(target_os = "ios")]
    let clipboard = tauri::async_runtime::block_on(async {
        ios::start_clipboard(&node);
        node.clipboard_status()
    });
    eprintln!(
        "freedrop: clipboard {:?} backend={:?} reason={:?}",
        clipboard.state, clipboard.backend, clipboard.reason
    );
    let mut state = AppState::new(node, data_dir);
    state.protocols = protocols;
    Ok(state)
}

/// Android: the application class already started the node (it must also run while no
/// activity exists, under the foreground service); see `android.rs`.
#[cfg(target_os = "android")]
fn start_core(app: &tauri::App) -> Result<AppState, String> {
    let (node, data_dir) = android::node()?;
    android::attach_app(app.handle().clone());
    Ok(AppState::new(node, data_dir))
}

/// Keep the reason start-up failed beyond the error dialog: on stderr, and on desktop appended
/// to `startup-error.log` in the app's log directory (the desktop app writes no other log).
/// On Android `android.rs` has already sent it to logcat.
fn log_start_error(app: &tauri::App, message: &str) {
    eprintln!("freedrop: could not start: {message}");
    #[cfg(not(desktop))]
    let _ = app;
    #[cfg(desktop)]
    if let Ok(dir) = app.path().app_log_dir() {
        use std::io::Write;
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(dir.join("startup-error.log"))
        {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or_default();
            let _ = writeln!(file, "{now} could not start: {message}");
        }
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // Before GTK starts: the window's app id has to match the desktop entry.
    #[cfg(target_os = "linux")]
    linux_desktop::init();

    #[allow(unused_mut)]
    let mut builder = tauri::Builder::default();

    // Must be the first plugin: a second launch wakes the running window and exits.
    #[cfg(desktop)]
    {
        builder = builder.plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            tray::show_main_window(app);
        }));
        builder = builder.plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ));
        builder = builder
            .plugin(tauri_plugin_notification::init())
            .plugin(tauri_plugin_opener::init());
        // Installs updates from the verified manifest only (src/update); no JS access.
        builder = builder.plugin(tauri_plugin_updater::Builder::new().build());
    }

    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![
            commands::get_self,
            commands::list_devices,
            commands::list_my_devices,
            commands::remove_device,
            commands::list_transfers,
            commands::send_files,
            commands::send_text,
            commands::respond_incoming,
            commands::cancel_transfer,
            commands::resend_transfer,
            commands::reveal_transfer,
            commands::open_network_settings,
            commands::get_visibility,
            commands::set_visibility,
            commands::pairing_start,
            commands::pairing_join,
            commands::pairing_cancel,
            commands::get_settings,
            commands::set_settings,
            commands::set_ui_locale,
            commands::get_clipboard_status,
            commands::get_protocols,
            commands::set_protocol,
            commands::set_browsing,
            commands::xiaomi_account,
            commands::xiaomi_login_start,
            commands::xiaomi_login_wait,
            commands::xiaomi_login_cancel,
            commands::xiaomi_logout,
            commands::get_platform,
            commands::get_system_theme,
            commands::android_call,
            commands::ime_get_config,
            commands::ime_set_config,
            commands::ime_clear_learned,
            commands::update_status,
            commands::update_check,
            commands::update_download,
            commands::update_install,
            commands::update_skip,
            commands::feedback_draft,
            commands::open_link,
        ])
        .setup(|app| {
            let state = match start_core(app) {
                Ok(state) => state,
                Err(message) => {
                    log_start_error(app, &message);
                    app.dialog()
                        .message(format!("FreeDrop could not start:\n\n{message}"))
                        .title("FreeDrop")
                        .kind(MessageDialogKind::Error)
                        .blocking_show();
                    std::process::exit(1);
                }
            };
            let node = state.node.clone();
            app.manage(state);
            app.manage(update::UpdateState::default());
            events::spawn(app.handle().clone(), node);
            #[cfg(desktop)]
            update::spawn_scheduler(app.handle().clone());

            #[cfg(desktop)]
            {
                tray::build(app.handle())?;
                let forced_theme = match std::env::var("FREEDROP_THEME").as_deref() {
                    Ok("light") => Some(tauri::Theme::Light),
                    Ok("dark") => Some(tauri::Theme::Dark),
                    _ => None,
                };
                if let (Some(theme), Some(w)) = (forced_theme, app.get_webview_window("main")) {
                    let _ = w.set_theme(Some(theme));
                }
                #[cfg(windows)]
                if let Some(w) = app.get_webview_window("main") {
                    win_theme::apply_backdrop(&w);
                }
                // Launched by the login item: stay in the tray.
                if std::env::args().any(|a| a == "--minimized") {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
                        ble::set_window_open(false);
                    }
                }
            }
            Ok(())
        })
        // Closing the window keeps the app running in the tray; "Quit" in the tray menu exits.
        .on_window_event(|window, event| {
            #[cfg(desktop)]
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
                ble::set_window_open(false);
                tray::hint_still_running(window.app_handle());
            }
            // Shown again (tray, second launch): showing the window also focuses it. A window
            // that is launched hidden ("--minimized") gets the focus for a moment, too - hence
            // the look at whether it is really there.
            #[cfg(desktop)]
            if let WindowEvent::Focused(true) = event {
                if window.is_visible().unwrap_or(false) {
                    ble::set_window_open(true);
                }
            }
            #[cfg(not(desktop))]
            let _ = (window, event);
        })
        .build(tauri::generate_context!())
        .expect("error while building FreeDrop");

    app.run(|app, event| {
        // macOS: clicking the Dock icon while the window is hidden brings it back.
        #[cfg(target_os = "macos")]
        if let RunEvent::Reopen { .. } = event {
            tray::show_main_window(app);
            ble::set_window_open(true);
        }
        if let RunEvent::Exit = event {
            // On Android the node outlives the window (foreground service).
            #[cfg(desktop)]
            if let Some(state) = app.try_state::<AppState>() {
                let node = state.node.clone();
                tauri::async_runtime::block_on(async move { node.shutdown().await });
                // "Automatic updates": a downloaded update goes in now (NSIS, AppImage).
                update::install_on_exit(app);
            }
            #[cfg(not(desktop))]
            let _ = app;
        }
    });
}
