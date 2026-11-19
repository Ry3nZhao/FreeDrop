mod commands;
mod error;
mod events;
mod model;
mod state;
mod tray;

use std::path::PathBuf;

use freedrop_core::ProfileConfig;
use freedrop_net::NetConfig;
use tauri::{Manager, RunEvent, WindowEvent};
use tauri_plugin_dialog::{DialogExt, MessageDialogKind};

use state::AppState;

/// Start the core node. Development overrides (all optional):
///   FREEDROP_DATA_DIR      use this data directory instead of the app data directory
///   FREEDROP_PORT          UDP port for QUIC (default: any free port)
///   FREEDROP_DOWNLOAD_DIR  set (and persist) the download directory
fn start_core(app: &tauri::App) -> Result<AppState, String> {
    let data_dir = match std::env::var_os("FREEDROP_DATA_DIR") {
        Some(dir) => PathBuf::from(dir),
        None => app.path().app_data_dir().map_err(|e| format!("cannot find the app data directory: {e}"))?,
    };
    let port = std::env::var("FREEDROP_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(0);
    let profile = ProfileConfig {
        data_dir: Some(data_dir.clone()),
        device_name: None,
        download_dir: std::env::var_os("FREEDROP_DOWNLOAD_DIR").map(PathBuf::from),
    };
    let node = tauri::async_runtime::block_on(freedrop_net::start_node(
        profile,
        NetConfig { port, ..NetConfig::default() },
    ))
    .map_err(|e| e.to_string())?;
    // Shared clipboard: attach this platform's clipboard. Whether it actually shares is the
    // core's `clipboard_sync` setting (applied immediately, persisted); an unsupported system is
    // recorded in the status (with a reason) instead of failing startup.
    let clipboard = tauri::async_runtime::block_on(async { freedrop_clipboard::start_system_clipboard(&node) });
    eprintln!("freedrop: clipboard {:?} backend={:?} reason={:?}", clipboard.state, clipboard.backend, clipboard.reason);
    Ok(AppState::new(node, data_dir))
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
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
    }

    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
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
            commands::reveal_transfer,
            commands::get_visibility,
            commands::set_visibility,
            commands::pairing_start,
            commands::pairing_join,
            commands::pairing_cancel,
            commands::get_settings,
            commands::set_settings,
            commands::set_ui_locale,
            commands::get_clipboard_status,
        ])
        .setup(|app| {
            let state = match start_core(app) {
                Ok(state) => state,
                Err(message) => {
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
            events::spawn(app.handle().clone(), node);

            #[cfg(desktop)]
            {
                tray::build(app.handle())?;
                // Launched by the login item: stay in the tray.
                if std::env::args().any(|a| a == "--minimized") {
                    if let Some(w) = app.get_webview_window("main") {
                        let _ = w.hide();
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
            }
            #[cfg(not(desktop))]
            let _ = (window, event);
        })
        .build(tauri::generate_context!())
        .expect("error while building FreeDrop");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            if let Some(state) = app.try_state::<AppState>() {
                let node = state.node.clone();
                tauri::async_runtime::block_on(async move { node.shutdown().await });
            }
        }
    });
}
