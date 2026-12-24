//! Data model exposed to front ends.
//!
//! Every type here serialises to plain JSON with `snake_case` names so that a
//! user interface (for example the Tauri desktop shell) can pass values
//! through without mapping code.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::external::{PeerAuth, PeerCaps, ProtocolId, ProtocolStatus};
use crate::id::{DeviceId, TransferId};

/// Platform family of a device, used for icons.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    Windows,
    Linux,
    Android,
    #[serde(rename = "macos")]
    MacOs,
    /// iPhone, and iPad running FreeDrop's own app. Also seen through AirDrop.
    #[serde(rename = "ios")]
    Ios,
    /// iPad, as other vendors' protocols report it.
    Ipados,
    /// Huawei devices on HarmonyOS.
    Harmonyos,
    /// A platform this build does not know about yet.
    #[serde(other)]
    Unknown,
}

impl DeviceKind {
    /// Wire/text name, identical to the serde representation.
    pub fn as_str(self) -> &'static str {
        match self {
            DeviceKind::Windows => "windows",
            DeviceKind::Linux => "linux",
            DeviceKind::Android => "android",
            DeviceKind::MacOs => "macos",
            DeviceKind::Ios => "ios",
            DeviceKind::Ipados => "ipados",
            DeviceKind::Harmonyos => "harmonyos",
            DeviceKind::Unknown => "unknown",
        }
    }

    /// Inverse of [`Self::as_str`]; unknown names map to `Unknown`.
    pub fn parse(text: &str) -> Self {
        match text {
            "windows" => DeviceKind::Windows,
            "linux" => DeviceKind::Linux,
            "android" => DeviceKind::Android,
            "macos" => DeviceKind::MacOs,
            "ios" => DeviceKind::Ios,
            "ipados" => DeviceKind::Ipados,
            "harmonyos" => DeviceKind::Harmonyos,
            _ => DeviceKind::Unknown,
        }
    }

    /// The platform this binary was compiled for.
    pub fn current() -> Self {
        if cfg!(target_os = "windows") {
            DeviceKind::Windows
        } else if cfg!(target_os = "android") {
            DeviceKind::Android
        } else if cfg!(target_os = "linux") {
            DeviceKind::Linux
        } else if cfg!(target_os = "macos") {
            DeviceKind::MacOs
        } else if cfg!(target_os = "ios") {
            DeviceKind::Ios
        } else {
            DeviceKind::Unknown
        }
    }
}

/// How much the local user trusts a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trust {
    /// Paired: a member of the "my devices" group. Transfers are auto-accepted.
    Mine,
    /// Not paired, but the user exchanged something with it before.
    Known,
    /// Never seen before.
    Stranger,
}

/// A device as shown in device lists.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub kind: DeviceKind,
    pub trust: Trust,
    pub online: bool,
    /// The protocol the device is reached over; omitted for FreeDrop's own.
    /// See `docs/EXTERNAL-PROTOCOLS.md`.
    #[serde(default, skip_serializing_if = "ProtocolId::is_freedrop")]
    pub protocol: ProtocolId,
    /// Model as the device states it (external protocols), for display.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What the device accepts (external protocols); `None` means everything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<PeerCaps>,
    /// What the external protocol proves about the device; `None` for
    /// FreeDrop devices (mutually authenticated TLS).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<PeerAuth>,
}

impl Device {
    /// A FreeDrop device.
    pub fn native(
        id: DeviceId,
        name: String,
        kind: DeviceKind,
        trust: Trust,
        online: bool,
    ) -> Self {
        Device {
            id,
            name,
            kind,
            trust,
            online,
            protocol: ProtocolId::FreeDrop,
            model: None,
            caps: None,
            auth: None,
        }
    }
}

/// The local device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelfInfo {
    pub id: DeviceId,
    pub name: String,
    pub kind: DeviceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Send,
    Receive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemKind {
    File,
    Folder,
    Text,
}

/// One top-level thing in a transfer (a file, a folder or a text snippet).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferItem {
    pub name: String,
    /// Total size in bytes (for folders: the sum of all contained files).
    pub size: u64,
    pub kind: ItemKind,
    /// Number of files (1 for files and text, recursive count for folders).
    #[serde(default)]
    pub file_count: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    /// Waiting for the receiver to accept or decline.
    Waiting,
    Transferring,
    Done,
    Declined,
    Cancelled,
    Failed,
}

impl TransferState {
    /// True once the transfer can no longer change.
    pub fn is_final(self) -> bool {
        !matches!(self, TransferState::Waiting | TransferState::Transferring)
    }
}

/// A transfer in either direction.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Transfer {
    pub id: TransferId,
    pub direction: Direction,
    pub peer_id: DeviceId,
    pub peer_name: String,
    pub items: Vec<TransferItem>,
    pub state: TransferState,
    pub bytes_done: u64,
    pub bytes_total: u64,
    /// Human readable failure reason when `state` is `failed` or `declined`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Received text, available once a text transfer is `done`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Where received files and folders ended up, once `done`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub saved_paths: Vec<PathBuf>,
    /// Creation time, milliseconds since the Unix epoch.
    pub created_at: u64,
    /// Bytes that were not sent again because an earlier, interrupted
    /// attempt had already delivered them (included in `bytes_done`).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub resumed_bytes: u64,
    /// The transfer stopped early and can continue where it stopped. For a
    /// received transfer the part already received is kept; for a sent one,
    /// `Node::resend_transfer` offers the same files again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resumable: bool,
    /// The transfer runs over a direct link this node set up or joined
    /// (Wi-Fi Direct) rather than a network both devices were already on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub direct: bool,
    /// The protocol of the transfer; omitted for FreeDrop's own.
    #[serde(default, skip_serializing_if = "ProtocolId::is_freedrop")]
    pub protocol: ProtocolId,
    /// Outgoing transfers over external protocols that show a code on both
    /// screens (`PeerAuth::CompareCode`): the code to compare.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Small preview image attached to an offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thumbnail {
    pub mime: String,
    #[serde(with = "crate::util::bytes")]
    pub data: Vec<u8>,
}

/// A transfer that waits for the local user's decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingRequest {
    pub transfer: Transfer,
    pub peer: Device,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<Thumbnail>,
    /// External protocols: code to compare with the sender's screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_code: Option<String>,
    /// External protocols: a known name with a new key (possible impostor).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub identity_changed: bool,
}

/// Who may see this device and send to it. Mirrors AirDrop's three settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    /// Not announced, nothing is received.
    Off,
    /// Only paired devices can see and reach this device.
    Mine,
    /// Everyone nearby, for a limited time.
    Everyone,
}

/// Current visibility plus the moment `everyone` falls back to `mine`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisibilityState {
    pub mode: Visibility,
    /// Milliseconds since the Unix epoch; only set while `mode` is `everyone`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everyone_until: Option<u64>,
}

/// User adjustable settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub device_name: String,
    pub download_dir: PathBuf,
    /// Reserved for the clipboard feature; stored but not acted upon yet.
    #[serde(default)]
    pub clipboard_sync: bool,
    /// Still talk to devices from before protocol version 2 (FreeDrop 1.1
    /// and older) over side channels, whose introduction answers are neither
    /// sealed nor signed. Connections themselves are always encrypted and
    /// mutually authenticated; this only concerns the Bluetooth introduction
    /// and the Wi-Fi Direct hand-over (`docs/SECURITY-TRANSPORT.md`).
    /// Off by default, also for settings saved by older versions.
    #[serde(default)]
    pub allow_legacy_peers: bool,
}

/// Progress of the pairing flow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingState {
    Idle,
    /// This device shows `code` and waits for another device to enter it.
    Hosting {
        code: String,
        expires_at: u64,
    },
    /// This device entered a code and is looking for the host.
    Joining,
    Completed {
        device: Device,
    },
    Failed {
        reason: String,
    },
}

/// Events pushed to front ends.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", content = "payload", rename_all = "snake_case")]
pub enum Event {
    DevicesChanged(Vec<Device>),
    TransferUpdated(Transfer),
    IncomingRequest(IncomingRequest),
    PairingState(PairingState),
    VisibilityChanged(VisibilityState),
    /// The state of an external protocol changed (`docs/EXTERNAL-PROTOCOLS.md`).
    ProtocolsChanged(Vec<ProtocolStatus>),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_shapes_match_the_ui_contract() {
        let device = Device::native(
            DeviceId::from_public_key(&[1; 32]),
            "Laptop".into(),
            DeviceKind::Windows,
            Trust::Mine,
            true,
        );
        let json = serde_json::to_value(&device).unwrap();
        assert_eq!(json["kind"], "windows");
        assert_eq!(json["trust"], "mine");
        assert_eq!(json["online"], true);
        assert!(json["id"].is_string());
        // FreeDrop devices keep the shape older front ends know.
        assert!(json.get("protocol").is_none());
        assert!(json.get("model").is_none());
        assert!(json.get("caps").is_none());

        let event = Event::PairingState(PairingState::Hosting {
            code: "123456".into(),
            expires_at: 1,
        });
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["event"], "pairing_state");
        assert_eq!(json["payload"]["state"], "hosting");
        assert_eq!(json["payload"]["code"], "123456");

        let vis = VisibilityState {
            mode: Visibility::Everyone,
            everyone_until: Some(5),
        };
        let json = serde_json::to_value(vis).unwrap();
        assert_eq!(json["mode"], "everyone");
        assert_eq!(json["everyone_until"], 5);
    }

    #[test]
    fn device_kind_names_round_trip() {
        for kind in [
            DeviceKind::Windows,
            DeviceKind::Linux,
            DeviceKind::Android,
            DeviceKind::MacOs,
            DeviceKind::Ios,
            DeviceKind::Unknown,
        ] {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json, kind.as_str());
            assert_eq!(DeviceKind::parse(kind.as_str()), kind);
        }
    }

    #[test]
    fn unknown_device_kind_is_tolerated() {
        let kind: DeviceKind = serde_json::from_str("\"toaster\"").unwrap();
        assert_eq!(kind, DeviceKind::Unknown);
    }
}
