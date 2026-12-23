//! JSON messages of the LocalSend protocol v2 (public specification,
//! `localsend/protocol` README, v2.2). Unknown fields are ignored and every
//! optional field may be missing or `null`, as the specification allows.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::DeviceKind;

/// The protocol version FreeDrop speaks.
pub const VERSION: &str = "2.1";

/// Device information: the multicast announcement, `/register` bodies and
/// the `info` part of `/prepare-upload`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceInfo {
    pub alias: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub device_model: Option<String>,
    #[serde(default)]
    pub device_type: Option<String>,
    #[serde(default)]
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol: Option<String>,
    #[serde(default)]
    pub download: Option<bool>,
    /// Only in multicast messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub announce: Option<bool>,
    /// FreeDrop's marker (ignored by other implementations): the sender is a
    /// FreeDrop device, see `docs/INTEROP.md` section 4.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub freedrop: Option<u8>,
}

fn default_version() -> String {
    "1.0".into()
}

impl DeviceInfo {
    pub fn is_https(&self) -> bool {
        // Missing means HTTPS: it is the default since LocalSend 1.9.
        self.protocol.as_deref().unwrap_or("https") == "https"
    }

    /// Best guess of the platform from the device type and model.
    pub fn kind(&self) -> DeviceKind {
        let model = self
            .device_model
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        match self.device_type.as_deref() {
            Some("mobile") if model.contains("iphone") => DeviceKind::Ios,
            Some("mobile") if model.contains("ipad") => DeviceKind::Ipados,
            Some("mobile") => DeviceKind::Android,
            _ if model.contains("windows") => DeviceKind::Windows,
            _ if model.contains("linux") => DeviceKind::Linux,
            _ if model.contains("mac") => DeviceKind::MacOs,
            _ => DeviceKind::Unknown,
        }
    }
}

pub fn device_type_for(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Android | DeviceKind::Ios | DeviceKind::Ipados | DeviceKind::Harmonyos => {
            "mobile"
        }
        _ => "desktop",
    }
}

/// Per-file metadata in `/prepare-upload`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDto {
    pub id: String,
    pub file_name: String,
    pub size: u64,
    #[serde(default)]
    pub file_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// For text messages: the text itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<FileMetadata>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accessed: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrepareUploadRequest {
    pub info: DeviceInfo,
    pub files: BTreeMap<String, FileDto>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrepareUploadResponse {
    pub session_id: String,
    pub files: BTreeMap<String, String>,
}

impl PrepareUploadRequest {
    /// LocalSend sends a text message as a single `text/plain` file whose
    /// `preview` is the text. Returns the text if this is such a message.
    pub fn as_text(&self) -> Option<&str> {
        if self.files.len() != 1 {
            return None;
        }
        let file = self.files.values().next()?;
        if file.file_type.starts_with("text/plain") {
            file.preview.as_deref()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_specification_examples() {
        let announce = r#"{"alias":"Nice Orange","version":"2.0","deviceModel":"Samsung",
            "deviceType":"mobile","fingerprint":"random string","port":53317,
            "protocol":"https","download":true,"announce":true}"#;
        let info: DeviceInfo = serde_json::from_str(announce).unwrap();
        assert_eq!(info.alias, "Nice Orange");
        assert!(info.is_https());
        assert_eq!(info.announce, Some(true));
        assert_eq!(info.kind(), DeviceKind::Android);

        let nulls = r#"{"alias":"x","version":"2.0","deviceModel":null,"deviceType":null,
            "fingerprint":"f","port":53317,"protocol":"http","download":null,"extra":1}"#;
        let info: DeviceInfo = serde_json::from_str(nulls).unwrap();
        assert!(!info.is_https());
        assert_eq!(info.kind(), DeviceKind::Unknown);

        let prepare = r#"{"info":{"alias":"Nice Orange","version":"2.0","deviceModel":"Samsung",
            "deviceType":"mobile","fingerprint":"random string","port":53317,"protocol":"https",
            "download":true},"files":{"some file id":{"id":"some file id","fileName":"my image.png",
            "size":324242,"fileType":"image/jpeg","sha256":"*sha256 hash*","preview":"*preview data*",
            "metadata":{"modified":"2021-01-01T12:34:56Z","accessed":"2021-01-01T12:34:56Z"}},
            "another file id":{"id":"another file id","fileName":"another image.jpg","size":1234,
            "fileType":"image/jpeg","sha256":"*sha256 hash*","preview":"*preview data*"}}}"#;
        let req: PrepareUploadRequest = serde_json::from_str(prepare).unwrap();
        assert_eq!(req.files.len(), 2);
        assert_eq!(req.as_text(), None);
    }

    #[test]
    fn freedrop_marker_is_optional_on_the_wire() {
        let info = DeviceInfo {
            alias: "a".into(),
            version: VERSION.into(),
            ..Default::default()
        };
        let json = serde_json::to_string(&info).unwrap();
        assert!(!json.contains("freedrop"));
        assert!(!json.contains("announce"));
    }
}
