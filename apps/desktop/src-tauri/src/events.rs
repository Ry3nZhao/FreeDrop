//! Forwards the core's event stream to the UI as the four contract events (plus
//! `visibility_changed` and `protocols_changed`), keeps the tray in sync and raises system notifications while the
//! window is not in front.

#[cfg(desktop)]
use freedrop_core::{Direction, TransferState};
use freedrop_core::{Event, IncomingRequest, Node, Transfer};
#[cfg(desktop)]
use tauri::Manager;
use tauri::{AppHandle, Emitter};
#[cfg(desktop)]
use tauri_plugin_notification::NotificationExt;
use tokio::sync::broadcast::error::RecvError;

use crate::model;
#[cfg(desktop)]
use crate::state::AppState;
#[cfg(desktop)]
use crate::tray;

pub fn spawn(app: AppHandle, node: Node) {
    let mut rx = node.subscribe();
    tauri::async_runtime::spawn(async move {
        loop {
            match rx.recv().await {
                Ok(event) => handle(&app, event),
                Err(RecvError::Lagged(skipped)) => {
                    eprintln!("freedrop: UI event stream lagged, {skipped} events dropped");
                    // The UI re-reads the device lists on this event; transfers resync on their next update.
                    let _ = app.emit("devices_changed", ());
                }
                Err(RecvError::Closed) => break,
            }
        }
    });
}

fn handle(app: &AppHandle, event: Event) {
    match event {
        Event::DevicesChanged(_) => {
            let _ = app.emit("devices_changed", ());
        }
        Event::TransferUpdated(t) => {
            let _ = app.emit("transfer_updated", model::transfer(&t, None, None));
            notify_received(app, &t);
        }
        Event::IncomingRequest(request) => {
            let _ = app.emit("incoming_request", model::incoming(&request));
            let IncomingRequest { transfer, .. } = request;
            notify_request(app, &transfer);
        }
        Event::PairingState(state) => {
            let _ = app.emit("pairing_state", model::pairing(&state));
        }
        Event::VisibilityChanged(state) => {
            #[cfg(desktop)]
            tray::sync_visibility(app, state.mode);
            let _ = app.emit("visibility_changed", model::visibility(&state));
        }
        Event::ProtocolsChanged(statuses) => {
            let _ = app.emit("protocols_changed", model::protocols(&statuses));
        }
    }
}

// Android raises its notifications on the Kotlin side (they must work without a window).
#[cfg(target_os = "android")]
fn notify_request(_app: &AppHandle, _t: &Transfer) {}

#[cfg(target_os = "android")]
fn notify_received(_app: &AppHandle, _t: &Transfer) {}

// iOS: Swift posts them (only while the app is not in front) and holds a background task while
// transfers run.
#[cfg(target_os = "ios")]
fn notify_request(app: &AppHandle, t: &Transfer) {
    crate::ios::incoming_request(app, t);
}

#[cfg(target_os = "ios")]
fn notify_received(app: &AppHandle, t: &Transfer) {
    crate::ios::transfer_updated(app, t);
}

#[cfg(desktop)]
fn window_in_front(app: &AppHandle) -> bool {
    app.get_webview_window("main")
        .map(|w| w.is_visible().unwrap_or(false) && w.is_focused().unwrap_or(false))
        .unwrap_or(false)
}

#[cfg(desktop)]
fn show(app: &AppHandle, title: String, body: String) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        eprintln!("freedrop: could not show notification: {e}");
    }
}

#[cfg(desktop)]
fn summary(t: &Transfer, zh: bool) -> String {
    match t.items.as_slice() {
        [one] => one.name.clone(),
        many if zh => format!("{} 个项目", many.len()),
        many => format!("{} items", many.len()),
    }
}

#[cfg(desktop)]
fn notify_request(app: &AppHandle, t: &Transfer) {
    if window_in_front(app) {
        return;
    }
    let zh = app.state::<AppState>().locale().starts_with("zh");
    let (title, body) = if zh {
        (format!("{} 想给你发送", t.peer_name), summary(t, true))
    } else {
        (
            format!("{} wants to send you", t.peer_name),
            summary(t, false),
        )
    };
    show(app, title, body);
}

#[cfg(desktop)]
fn notify_received(app: &AppHandle, t: &Transfer) {
    if t.direction != Direction::Receive || t.state != TransferState::Done {
        return;
    }
    if !app
        .state::<AppState>()
        .notified
        .lock()
        .unwrap()
        .insert(t.id.to_string())
        || window_in_front(app)
    {
        return;
    }
    let zh = app.state::<AppState>().locale().starts_with("zh");
    let (title, body) = if zh {
        (
            format!("已收到来自 {} 的内容", t.peer_name),
            summary(t, true),
        )
    } else {
        (format!("Received from {}", t.peer_name), summary(t, false))
    };
    show(app, title, body);
}
