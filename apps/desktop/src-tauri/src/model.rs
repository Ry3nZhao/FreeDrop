//! Adapters from the core library's model (snake_case, a few different shapes) to the JSON the UI
//! contract in `src/backend/types.ts` expects (camelCase).

use base64::Engine;
use freedrop_core as core;
use serde::Serialize;
use serde_json::{json, Value};

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UiItem {
    name: String,
    size: u64,
    kind: &'static str,
    file_count: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UiTransfer {
    id: String,
    direction: &'static str,
    peer_id: String,
    peer_name: String,
    items: Vec<UiItem>,
    state: &'static str,
    bytes_done: u64,
    bytes_total: u64,
    created_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    saved_paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thumbnail: Option<String>,
    #[serde(skip_serializing_if = "is_zero")]
    resumed_bytes: u64,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    resumable: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    direct: bool,
    /// Set for transfers over another vendor's protocol (`airdrop`, `localsend`, ...).
    #[serde(skip_serializing_if = "Option::is_none")]
    protocol: Option<&'static str>,
    /// Code both screens show, to compare before accepting.
    #[serde(skip_serializing_if = "Option::is_none")]
    verification_code: Option<String>,
    /// Incoming only: the sender uses a known name with a different key.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    identity_changed: bool,
    /// Incoming only: the protocol does not prove who the sender is.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    unverified: bool,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "bmp", "heic", "avif", "svg",
];

fn is_image(name: &str) -> bool {
    name.rsplit_once('.')
        .map(|(_, ext)| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// `text` is the received text (done) or the preview (incoming request); `thumbnail` comes with requests.
pub fn transfer(
    t: &core::Transfer,
    text: Option<&str>,
    thumbnail: Option<&core::Thumbnail>,
) -> UiTransfer {
    let items = t
        .items
        .iter()
        .map(|i| {
            let kind = match i.kind {
                core::ItemKind::Folder => "folder",
                core::ItemKind::Text => "text",
                core::ItemKind::File if is_image(&i.name) => "image",
                core::ItemKind::File => "file",
            };
            UiItem {
                name: i.name.clone(),
                size: i.size,
                kind,
                file_count: i.file_count,
                text: (i.kind == core::ItemKind::Text)
                    .then(|| t.text.clone().or_else(|| text.map(str::to_owned)))
                    .flatten(),
            }
        })
        .collect();
    UiTransfer {
        id: t.id.to_string(),
        direction: match t.direction {
            core::Direction::Send => "send",
            core::Direction::Receive => "receive",
        },
        peer_id: t.peer_id.to_string(),
        peer_name: t.peer_name.clone(),
        items,
        state: match t.state {
            core::TransferState::Waiting => "waiting",
            core::TransferState::Transferring => "transferring",
            core::TransferState::Done => "done",
            core::TransferState::Declined => "declined",
            core::TransferState::Cancelled => "cancelled",
            core::TransferState::Failed => "failed",
        },
        bytes_done: t.bytes_done,
        bytes_total: t.bytes_total,
        created_at: t.created_at,
        error: t.error.clone(),
        saved_paths: t
            .saved_paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        thumbnail: thumbnail.map(|th| {
            format!(
                "data:{};base64,{}",
                th.mime,
                base64::engine::general_purpose::STANDARD.encode(&th.data)
            )
        }),
        resumed_bytes: t.resumed_bytes,
        resumable: t.resumable,
        direct: t.direct,
        protocol: (!t.protocol.is_freedrop()).then(|| t.protocol.as_str()),
        verification_code: t.verification_code.clone(),
        identity_changed: false,
        unverified: false,
    }
}

/// An incoming request, with the warnings the prompt has to show.
pub fn incoming(r: &core::IncomingRequest) -> UiTransfer {
    let mut ui = transfer(&r.transfer, r.text_preview.as_deref(), r.thumbnail.as_ref());
    ui.identity_changed = r.identity_changed;
    ui.unverified = r.peer.auth.is_some_and(|auth| auth.warns());
    if ui.verification_code.is_none() {
        ui.verification_code = r.verification_code.clone();
    }
    ui
}

pub fn protocols(statuses: &[core::external::ProtocolStatus]) -> Value {
    serde_json::to_value(statuses).unwrap_or(Value::Null)
}

pub fn visibility(v: &core::VisibilityState) -> Value {
    json!({
        "mode": match v.mode {
            core::Visibility::Off => "off",
            core::Visibility::Mine => "mine",
            core::Visibility::Everyone => "everyone",
        },
        "expiresAt": v.everyone_until,
    })
}

/// The core reports pairing failures as free text only; classify the ones the UI shows specially.
pub fn pairing(state: &core::PairingState) -> Value {
    match state {
        core::PairingState::Idle => json!({ "phase": "idle" }),
        core::PairingState::Hosting { code, expires_at } => {
            json!({ "phase": "showing_code", "code": code, "expiresAt": expires_at })
        }
        core::PairingState::Joining => json!({ "phase": "joining" }),
        core::PairingState::Completed { device } => json!({ "phase": "success", "peer": device }),
        core::PairingState::Failed { reason } => {
            let lower = reason.to_ascii_lowercase();
            let phase = if lower.contains("does not match") {
                "wrong_code"
            } else if lower.contains("expired")
                || lower.contains("too many failed")
                || lower.contains("timed out")
            {
                "timeout"
            } else {
                "failed"
            };
            json!({ "phase": phase, "reason": reason })
        }
    }
}
