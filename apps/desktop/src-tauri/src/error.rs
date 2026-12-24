//! Errors returned to the UI.
//!
//! Commands reject with `{ code, message }`. The UI shows a translated text for the `code`
//! and falls back to `message` (the core library's English text) when it has none.

use freedrop_core::Error;
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct CmdError {
    pub code: &'static str,
    pub message: String,
}

impl CmdError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl From<Error> for CmdError {
    fn from(err: Error) -> Self {
        let code = match &err {
            Error::Io(_) => "io",
            Error::Protocol(_) => "protocol",
            Error::Remote { .. } => "remote",
            Error::Version { .. } => "version",
            Error::DeviceNotFound(_) => "device_not_found",
            Error::Offline => "offline",
            Error::TransferNotFound => "transfer_not_found",
            Error::InvalidState(_) => "invalid_state",
            Error::InvalidInput(_) => "invalid_input",
            Error::Pairing(_) => "pairing",
            Error::Crypto(_) => "crypto",
            Error::Transport(_) => "transport",
            Error::Discovery(_) => "discovery",
            Error::Storage(_) => "storage",
            Error::UnsafePath(_) => "unsafe_path",
            Error::Cancelled => "cancelled",
            Error::Timeout => "timeout",
        };
        // The core's Display text repeats the category ("invalid input: ..."); the UI already shows it.
        let message = match err {
            Error::InvalidInput(m)
            | Error::InvalidState(m)
            | Error::UnsafePath(m)
            | Error::Storage(m)
            | Error::Transport(m)
            | Error::Pairing(m)
            | Error::Discovery(m)
            | Error::Crypto(m)
            | Error::Protocol(m)
            | Error::DeviceNotFound(m) => m,
            other => other.to_string(),
        };
        Self { code, message }
    }
}

pub type CmdResult<T> = Result<T, CmdError>;
