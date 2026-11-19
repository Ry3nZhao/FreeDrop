//! Shared clipboard between "my devices": types and the platform interface.
//!
//! The behaviour follows Apple's Universal Clipboard: copying on one device
//! only *announces* the new content (types, sizes, time) to the other paired
//! devices. The content itself travels when - and only when - something is
//! pasted there. An announcement expires after [`OFFER_TTL`]; afterwards the
//! other devices are back to whatever their own clipboard held.
//!
//! The sync engine lives in the node (`Node::clipboard_start`). It talks to
//! the operating system through [`ClipboardBackend`], implemented per
//! platform in the `freedrop-clipboard` crate, and backends talk back through
//! [`ClipboardHost`]. [`MemoryClipboard`] is an in-process backend for tests.

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::id::DeviceId;
use crate::{Error, Result};

/// Canonical type of text content (UTF-8).
pub const MIME_TEXT: &str = "text/plain;charset=utf-8";
/// Canonical type of image content.
pub const MIME_PNG: &str = "image/png";
/// Content types the engine syncs.
pub const SUPPORTED_MIMES: [&str; 2] = [MIME_TEXT, MIME_PNG];

/// How long an announced clipboard stays available on other devices. This is
/// the default and at the same time the protocol maximum.
pub const OFFER_TTL: Duration = Duration::from_secs(120);
/// Default upper bound for one clipboard content (all types together).
pub const DEFAULT_MAX_BYTES: u64 = 16 * 1024 * 1024;

/// Identifies one announced clipboard content.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct OfferId(pub [u8; 16]);

impl fmt::Debug for OfferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "OfferId({})",
            &data_encoding::HEXLOWER.encode(&self.0)[..8]
        )
    }
}

/// One representation of a clipboard content.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipboardItem {
    /// [`MIME_TEXT`] or [`MIME_PNG`].
    pub mime: String,
    pub data: Vec<u8>,
}

impl ClipboardItem {
    pub fn text(text: &str) -> Self {
        ClipboardItem {
            mime: MIME_TEXT.to_string(),
            data: text.as_bytes().to_vec(),
        }
    }

    pub fn png(data: Vec<u8>) -> Self {
        ClipboardItem {
            mime: MIME_PNG.to_string(),
            data,
        }
    }
}

impl fmt::Debug for ClipboardItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never log clipboard contents.
        write!(f, "ClipboardItem({}, {} bytes)", self.mime, self.data.len())
    }
}

/// Why a local copy is not synced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The source application marked the content as private (password
    /// managers do this).
    Sensitive,
    /// Larger than the configured limit.
    TooLarge,
    /// Neither text nor an image.
    Unsupported,
    /// The clipboard was cleared.
    Empty,
}

/// What a backend reports when the user copied something on this device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalChange {
    /// New content that may be synced, in canonical types.
    Content(Vec<ClipboardItem>),
    /// New content that must not or cannot be synced.
    Skipped(SkipReason),
}

/// Type and size of one representation another device offers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferedKind {
    pub mime: String,
    pub size: u64,
}

/// Clipboard content another paired device announced.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteOffer {
    pub id: OfferId,
    pub from: DeviceId,
    pub kinds: Vec<OfferedKind>,
}

/// The engine as seen by a backend. All methods may be called from any
/// thread **except** threads of the async runtime.
pub trait ClipboardHost: Send + Sync + 'static {
    /// The user copied something locally. Must not be called for clipboard
    /// changes the backend made itself (offers, restores).
    fn local_change(&self, change: LocalChange);

    /// Get the content of a remote offer. Blocks while the content is
    /// fetched from the other device; call it only when something is
    /// actually pasted.
    fn fetch(&self, offer: &OfferId, mime: &str) -> Result<Vec<u8>>;

    /// Current size limit; backends should not even read larger content.
    fn max_bytes(&self) -> u64;
}

/// A platform clipboard.
///
/// Contract:
///
/// * After [`start`](Self::start) the backend watches the system clipboard
///   and reports copies made by the user through
///   [`ClipboardHost::local_change`], translating content to the canonical
///   types and honouring the platform's "do not record / do not sync"
///   markers ([`SkipReason::Sensitive`]).
/// * [`offer`](Self::offer) makes remote content pasteable. Platforms with
///   promise support (Windows delayed rendering, X11 selections, Wayland data
///   sources) claim the clipboard without data and call
///   [`ClipboardHost::fetch`] at paste time. Platforms without it (Android)
///   may fetch right away inside `offer` and set the content normally.
///   Whatever was on the clipboard before should be remembered.
/// * [`withdraw`](Self::withdraw) ends an offer: if it is still what the
///   clipboard holds, the previous local content is put back.
/// * Changes caused by `offer`/`withdraw` must not be reported as local
///   copies (that would echo content between devices forever).
pub trait ClipboardBackend: Send + Sync + 'static {
    /// Short name for status displays, e.g. `"windows"`, `"x11"`.
    fn name(&self) -> &'static str;

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()>;

    fn offer(&self, offer: RemoteOffer) -> Result<()>;

    fn withdraw(&self, offer: &OfferId) -> Result<()>;

    /// Stop watching and release the clipboard (withdrawing a pending offer).
    fn stop(&self);
}

/// User adjustable clipboard options.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardConfig {
    /// Largest content that is announced or accepted, in bytes.
    pub max_bytes: u64,
    /// How long content copied on this device stays available to the others,
    /// in seconds (at most [`OFFER_TTL`]).
    #[serde(default = "default_ttl_secs")]
    pub ttl_secs: u64,
}

fn default_ttl_secs() -> u64 {
    OFFER_TTL.as_secs()
}

impl Default for ClipboardConfig {
    fn default() -> Self {
        ClipboardConfig {
            max_bytes: DEFAULT_MAX_BYTES,
            ttl_secs: default_ttl_secs(),
        }
    }
}

/// Lifecycle of the clipboard engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardState {
    /// No backend attached.
    Stopped,
    /// Watching the clipboard.
    Running,
    /// This system has no usable clipboard backend; see `reason`.
    Unsupported,
}

/// Snapshot for user interfaces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardStatus {
    pub state: ClipboardState,
    /// True if a backend exists for this system (running or not).
    pub supported: bool,
    /// The user's on/off switch (`Settings::clipboard_sync`).
    pub enabled: bool,
    /// Name of the attached backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    /// Why the clipboard is unsupported, if it is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Last time content was actually transferred in either direction
    /// (milliseconds since the Unix epoch).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_sync_at: Option<u64>,
    pub max_bytes: u64,
}

// --------------------------------------------------------------- memory

#[derive(Default)]
struct MemoryState {
    host: Option<Arc<dyn ClipboardHost>>,
    /// Local content (what the "user" copied on this device).
    local: Vec<ClipboardItem>,
    /// A remote offer currently standing in for the local content.
    remote: Option<RemoteOffer>,
    /// Number of fetches performed, for tests that check laziness.
    fetches: u64,
}

/// An in-process clipboard for tests and headless use.
///
/// It behaves like a system clipboard with promise support: remote offers
/// replace the visible content without transferring anything, pasting
/// fetches, and withdrawing brings the local content back.
#[derive(Clone, Default)]
pub struct MemoryClipboard {
    state: Arc<Mutex<MemoryState>>,
}

impl MemoryClipboard {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemoryState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn user_copied(&self, items: Vec<ClipboardItem>, sensitive: bool) {
        let (host, change) = {
            let mut state = self.lock();
            state.remote = None;
            state.local = items.clone();
            let Some(host) = state.host.clone() else {
                return;
            };
            let total: u64 = items.iter().map(|item| item.data.len() as u64).sum();
            let change = if sensitive {
                LocalChange::Skipped(SkipReason::Sensitive)
            } else if items.is_empty() {
                LocalChange::Skipped(SkipReason::Empty)
            } else if total > host.max_bytes() {
                LocalChange::Skipped(SkipReason::TooLarge)
            } else {
                LocalChange::Content(items)
            };
            (host, change)
        };
        host.local_change(change);
    }

    /// Simulate the user copying `items`.
    pub fn copy(&self, items: Vec<ClipboardItem>) {
        self.user_copied(items, false);
    }

    /// Simulate a password manager copying `items` with a privacy marker.
    pub fn copy_sensitive(&self, items: Vec<ClipboardItem>) {
        self.user_copied(items, true);
    }

    /// Types currently available for pasting, without fetching anything.
    pub fn available(&self) -> Vec<String> {
        let state = self.lock();
        match &state.remote {
            Some(offer) => offer.kinds.iter().map(|kind| kind.mime.clone()).collect(),
            None => state.local.iter().map(|item| item.mime.clone()).collect(),
        }
    }

    /// The remote offer currently on the clipboard, if any.
    pub fn remote_offer(&self) -> Option<RemoteOffer> {
        self.lock().remote.clone()
    }

    /// How many times content was fetched from another device.
    pub fn fetch_count(&self) -> u64 {
        self.lock().fetches
    }

    /// Simulate a paste. Blocks while remote content is fetched, so do not
    /// call it from an async task (use `spawn_blocking`).
    pub fn paste(&self, mime: &str) -> Result<Option<Vec<u8>>> {
        let (host, offer) = {
            let state = self.lock();
            match &state.remote {
                None => {
                    return Ok(state
                        .local
                        .iter()
                        .find(|item| item.mime == mime)
                        .map(|item| item.data.clone()));
                }
                Some(offer) => {
                    if !offer.kinds.iter().any(|kind| kind.mime == mime) {
                        return Ok(None);
                    }
                    let host = state.host.clone().ok_or_else(|| {
                        Error::InvalidState("clipboard backend is not started".into())
                    })?;
                    (host, offer.clone())
                }
            }
        };
        self.lock().fetches += 1;
        host.fetch(&offer.id, mime).map(Some)
    }
}

impl ClipboardBackend for MemoryClipboard {
    fn name(&self) -> &'static str {
        "memory"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        self.lock().host = Some(host);
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        // The local content stays in `local`, ready to be restored.
        self.lock().remote = Some(offer);
        Ok(())
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        let mut state = self.lock();
        if state
            .remote
            .as_ref()
            .is_some_and(|current| current.id == *offer)
        {
            state.remote = None;
        }
        Ok(())
    }

    fn stop(&self) {
        let mut state = self.lock();
        state.remote = None;
        state.host = None;
    }
}
