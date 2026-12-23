//! The control protocol between FreeDrop and the service
//! (`docs/AIRDROP.md` section 4.2): one JSON object per line, on
//! `\\.\pipe\freedrop-airdropd` (Windows) or `/run/freedrop/airdropd.sock`.

use serde::{Deserialize, Serialize};

/// The protocol version `hello` reports.
pub const API: u32 = 1;
pub const PIPE_NAME: &str = r"\\.\pipe\freedrop-airdropd";
pub const SOCKET_PATH: &str = "/run/freedrop/airdropd.sock";
/// The longest request line accepted.
pub const MAX_LINE: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello {
        api: u32,
    },
    /// Use AWDL for `lease_ms`; repeat before it runs out to keep it.
    /// Closing the connection drops the lease.
    Acquire {
        reason: Reason,
        lease_ms: u64,
    },
    Release,
    SetMode {
        mode: Mode,
    },
    /// Give the card back now and stop taking it (`docs/AIRDROP.md`
    /// section 7).
    RestoreWindowsWifi,
    /// Push `event` lines from now on.
    Subscribe,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    /// The send sheet is open.
    Send,
    /// Visible to everyone and an Apple device asked over Bluetooth.
    Receive,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Never take the card.
    Off,
    /// Take it while a lease is held, give it back after the idle time.
    #[default]
    OnDemand,
}

/// Who holds the card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RadioState {
    /// Windows' own driver has it (or no supported card).
    #[default]
    Windows,
    Taking,
    /// AWDL is up on `awdl0`.
    Up,
    Returning,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardInfo {
    pub name: String,
    /// `PCI\VEN_8086&DEV_2725` or `USB\VID_2357&PID_0150`.
    pub hardware_id: String,
    pub backend: String,
    pub bus: Bus,
    /// The driver package is in the driver store (PCIe cards).
    pub driver_installed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Bus {
    Pci,
    Usb,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
    Hello {
        api: u32,
        version: String,
        card: Option<CardInfo>,
        /// Why there is no usable card, when there is none.
        unsupported: Option<String>,
        mode: Mode,
    },
    Ok,
    Error {
        code: ErrorCode,
        message: String,
    },
    Event(Event),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    BadRequest,
    NoCard,
    ModeOff,
    Radio,
    Driver,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    Radio {
        state: RadioState,
    },
    Awdl {
        interface_index: u32,
        /// The AWDL MAC address, `aa:bb:cc:dd:ee:ff`.
        address: String,
    },
    PeerCount {
        count: usize,
    },
    Error {
        code: ErrorCode,
        message: String,
    },
}

impl Reply {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Reply::Error {
            code,
            message: message.into(),
        }
    }

    pub fn to_line(&self) -> String {
        let mut line = serde_json::to_string(self).expect("replies serialize");
        line.push('\n');
        line
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_shapes() {
        let request: Request =
            serde_json::from_str(r#"{"op":"acquire","reason":"send","lease_ms":30000}"#).unwrap();
        assert_eq!(
            request,
            Request::Acquire {
                reason: Reason::Send,
                lease_ms: 30000
            }
        );
        assert_eq!(
            serde_json::from_str::<Request>(r#"{"op":"set_mode","mode":"on_demand"}"#).unwrap(),
            Request::SetMode {
                mode: Mode::OnDemand
            }
        );
        assert_eq!(
            Reply::Event(Event::Radio {
                state: RadioState::Up
            })
            .to_line(),
            "{\"type\":\"event\",\"event\":\"radio\",\"state\":\"up\"}\n"
        );
        assert!(serde_json::from_str::<Request>(r#"{"op":"format_disk"}"#).is_err());
    }
}
