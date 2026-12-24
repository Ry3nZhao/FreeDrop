//! System tray: open window, switch visibility, quit. Closing the window only hides it.

use std::sync::Mutex;

use freedrop_core::Visibility;
use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use crate::state::AppState;

pub struct TrayHandles {
    open: MenuItem<Wry>,
    off: CheckMenuItem<Wry>,
    mine: CheckMenuItem<Wry>,
    everyone: CheckMenuItem<Wry>,
    quit: MenuItem<Wry>,
}

/// Kept in managed state so visibility changes (from the UI or the core) can update the checkmarks.
pub struct TrayState(pub Mutex<Option<TrayHandles>>);

struct Labels {
    open: &'static str,
    off: &'static str,
    mine: &'static str,
    everyone: &'static str,
    quit: &'static str,
}

fn labels(locale: &str) -> Labels {
    if locale.starts_with("zh") {
        Labels {
            open: "打开 FreeDrop",
            off: "接收关闭",
            mine: "仅我的设备",
            everyone: "所有人（10 分钟）",
            quit: "退出",
        }
    } else {
        Labels {
            open: "Open FreeDrop",
            off: "Receiving off",
            mine: "My devices only",
            everyone: "Everyone (10 min)",
            quit: "Quit",
        }
    }
}

/// The first time the window is closed, say once that FreeDrop keeps running in the
/// notification area (as Windows apps that live in the tray do).
pub fn hint_still_running(app: &AppHandle) {
    use tauri_plugin_notification::NotificationExt;
    let state = app.state::<AppState>();
    {
        let mut prefs = state.prefs.lock().unwrap();
        if prefs.tray_hint_shown {
            return;
        }
        prefs.tray_hint_shown = true;
    }
    if let Err(e) = state.save_prefs() {
        eprintln!("freedrop: could not save ui.json: {e}");
    }
    let zh = state.locale().starts_with("zh");
    let (title, body) = if cfg!(target_os = "macos") {
        if zh {
            (
                "FreeDrop 仍在运行",
                "接收文件和共享剪贴板会继续工作。可以从菜单栏的图标重新打开或退出。",
            )
        } else {
            ("FreeDrop is still running", "Receiving and the shared clipboard keep working. Open or quit it from its icon in the menu bar.")
        }
    } else if zh {
        (
            "FreeDrop 仍在运行",
            "接收文件和共享剪贴板会继续工作。可以从通知区域的图标重新打开或退出。",
        )
    } else {
        ("FreeDrop is still running", "Receiving and the shared clipboard keep working. Open or quit it from its icon in the notification area.")
    };
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("freedrop: could not show notification: {e}");
    }
}

pub fn show_main_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

fn set_visibility(app: &AppHandle, mode: Visibility) {
    // The core emits `visibility_changed`, which updates the checkmarks and tells the UI.
    // Menu events arrive on the main thread; the core needs a Tokio runtime context.
    let node = app.state::<AppState>().node.clone();
    tauri::async_runtime::spawn(async move {
        node.set_visibility(mode);
    });
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let l = labels("en");
    let open = MenuItem::with_id(app, "open", l.open, true, None::<&str>)?;
    let off = CheckMenuItem::with_id(app, "vis_off", l.off, true, false, None::<&str>)?;
    let mine = CheckMenuItem::with_id(app, "vis_mine", l.mine, true, true, None::<&str>)?;
    let everyone =
        CheckMenuItem::with_id(app, "vis_everyone", l.everyone, true, false, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", l.quit, true, None::<&str>)?;
    let sep1 = PredefinedMenuItem::separator(app)?;
    let sep2 = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&open, &sep1, &off, &mine, &everyone, &sep2, &quit])?;

    let mut builder = TrayIconBuilder::with_id("main-tray")
        .tooltip("FreeDrop")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_main_window(app),
            "vis_off" => set_visibility(app, Visibility::Off),
            "vis_mine" => set_visibility(app, Visibility::Mine),
            "vis_everyone" => set_visibility(app, Visibility::Everyone),
            "quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main_window(tray.app_handle());
            }
        });
    // macOS: a monochrome template image, tinted by the system like every other menu bar icon.
    #[cfg(target_os = "macos")]
    {
        builder = builder
            .icon(tauri::image::Image::from_bytes(include_bytes!(
                "../icons/tray/tray-dark-32.png"
            ))?)
            .icon_as_template(true);
    }
    #[cfg(not(target_os = "macos"))]
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;

    app.manage(TrayState(Mutex::new(Some(TrayHandles {
        open,
        off,
        mine,
        everyone,
        quit,
    }))));
    sync_visibility(app, app.state::<AppState>().node.get_visibility().mode);
    Ok(())
}

/// Tick the checkmark that matches the current visibility mode.
pub fn sync_visibility(app: &AppHandle, mode: Visibility) {
    if let Some(state) = app.try_state::<TrayState>() {
        if let Some(h) = state.0.lock().unwrap().as_ref() {
            let _ = h.off.set_checked(mode == Visibility::Off);
            let _ = h.mine.set_checked(mode == Visibility::Mine);
            let _ = h.everyone.set_checked(mode == Visibility::Everyone);
        }
    }
}

pub fn apply_locale(app: &AppHandle, locale: &str) {
    let l = labels(locale);
    if let Some(state) = app.try_state::<TrayState>() {
        if let Some(h) = state.0.lock().unwrap().as_ref() {
            let _ = h.open.set_text(l.open);
            let _ = h.off.set_text(l.off);
            let _ = h.mine.set_text(l.mine);
            let _ = h.everyone.set_text(l.everyone);
            let _ = h.quit.set_text(l.quit);
        }
    }
}
