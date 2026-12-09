//! Platform clipboards for FreeDrop's shared clipboard.
//!
//! Every backend implements `freedrop_core::clipboard::ClipboardBackend`:
//!
//! | backend | platform | paste-time fetch |
//! |---------|----------|------------------|
//! | `WindowsClipboard` | Windows | delayed rendering (`WM_RENDERFORMAT`) |
//! | `MacClipboard` | macOS | promised data (`NSPasteboardItemDataProvider`) |
//! | `X11Clipboard` | Linux/BSD under X11 | selection ownership (`SelectionRequest`) |
//! | `WaylandClipboard` | Wayland compositors with `ext-data-control-v1` or `wlr-data-control-unstable-v1` | data source `send` |
//! | `AndroidClipboard` | Android and iOS (the app shell supplies the system calls) | images only; text is fetched when announced |
//! | `FileClipboard` | anywhere | a directory stands in for the clipboard (testing) |
//!
//! [`system_backend`] picks the right one for the running session and
//! reports clearly when there is none (for example GNOME on Wayland, which
//! offers no data-control protocol).

use std::fmt;
use std::sync::Arc;

use freedrop_core::Node;
use freedrop_core::clipboard::{ClipboardBackend, ClipboardStatus};

pub mod android;
pub mod file;
pub use android::{AndroidClipboard, AndroidPort, LocalCopy};
pub use file::FileClipboard;

#[cfg(windows)]
mod convert;
#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows;
#[cfg(windows)]
pub use windows::WindowsClipboard;

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub mod macos;
#[cfg(target_os = "macos")]
pub use macos::MacClipboard;

#[cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]
pub mod wayland;
#[cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]
pub mod x11;
#[cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]
pub use wayland::WaylandClipboard;
#[cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]
pub use x11::X11Clipboard;

/// Why a clipboard backend could not be set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupError {
    /// This session has no way to share the clipboard; the text says why and
    /// is meant to be shown to the user.
    Unsupported(String),
    /// The backend should work here but failed to start.
    Failed(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SetupError::Unsupported(reason) => {
                write!(f, "clipboard sharing is not supported here: {reason}")
            }
            SetupError::Failed(reason) => {
                write!(f, "the clipboard backend failed to start: {reason}")
            }
        }
    }
}

impl std::error::Error for SetupError {}

/// Which backend to use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Whatever fits the running session.
    Auto,
    /// The Windows clipboard.
    Windows,
    /// The macOS general pasteboard.
    MacOs,
    /// The X11 `CLIPBOARD` selection.
    X11,
    /// A Wayland data-control protocol.
    Wayland,
}

/// Create the clipboard backend for the running session.
///
/// On Linux a Wayland session (`WAYLAND_DISPLAY` set) uses a data-control
/// protocol and is reported as unsupported if the compositor has none; there
/// is deliberately no silent fallback to XWayland, whose clipboard bridge
/// does not see copies made in Wayland applications reliably. A plain X11
/// session (`DISPLAY` set) uses the X11 backend.
pub fn system_backend(choice: Choice) -> Result<Arc<dyn ClipboardBackend>, SetupError> {
    platform::backend(choice)
}

/// Attach the system clipboard to `node`, or record why that is impossible.
/// Returns the resulting status. Must be called from within the Tokio
/// runtime.
pub fn start_system_clipboard(node: &Node) -> ClipboardStatus {
    match system_backend(Choice::Auto) {
        Ok(backend) => {
            if let Err(err) = node.clipboard_start(backend) {
                node.clipboard_mark_unsupported(err.to_string());
            }
        }
        Err(err) => node.clipboard_mark_unsupported(err.to_string()),
    }
    node.clipboard_status()
}

#[cfg(windows)]
mod platform {
    use super::*;

    pub fn backend(choice: Choice) -> Result<Arc<dyn ClipboardBackend>, SetupError> {
        match choice {
            Choice::Auto | Choice::Windows => Ok(Arc::new(WindowsClipboard::new()?)),
            other => Err(SetupError::Unsupported(format!(
                "the {other:?} clipboard does not exist on Windows"
            ))),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn backend(choice: Choice) -> Result<Arc<dyn ClipboardBackend>, SetupError> {
        match choice {
            Choice::Auto | Choice::MacOs => Ok(Arc::new(MacClipboard::new()?)),
            other => Err(SetupError::Unsupported(format!(
                "the {other:?} clipboard does not exist on macOS"
            ))),
        }
    }
}

#[cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]
mod platform {
    use super::*;

    fn env_set(name: &str) -> bool {
        std::env::var_os(name).is_some_and(|value| !value.is_empty())
    }

    pub fn backend(choice: Choice) -> Result<Arc<dyn ClipboardBackend>, SetupError> {
        match choice {
            Choice::Wayland => Ok(Arc::new(WaylandClipboard::new()?)),
            Choice::X11 => Ok(Arc::new(X11Clipboard::new()?)),
            Choice::Auto if env_set("WAYLAND_DISPLAY") => Ok(Arc::new(WaylandClipboard::new()?)),
            Choice::Auto if env_set("DISPLAY") => Ok(Arc::new(X11Clipboard::new()?)),
            Choice::Auto => Err(SetupError::Unsupported(
                "no graphical session (neither WAYLAND_DISPLAY nor DISPLAY is set)".into(),
            )),
            Choice::Windows | Choice::MacOs => Err(SetupError::Unsupported(format!(
                "the {choice:?} clipboard does not exist on this system"
            ))),
        }
    }
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(unix, not(any(target_os = "android", target_vendor = "apple")))
)))]
mod platform {
    use super::*;

    pub fn backend(_choice: Choice) -> Result<Arc<dyn ClipboardBackend>, SetupError> {
        Err(SetupError::Unsupported(
            "there is no clipboard backend for this platform yet".into(),
        ))
    }
}
