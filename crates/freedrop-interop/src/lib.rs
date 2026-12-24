//! Interoperability with other vendors' sharing protocols.
//!
//! Each protocol is an adapter implementing
//! [`freedrop_core::external::ExternalProtocol`] (`docs/EXTERNAL-PROTOCOLS.md`).
//! The node is the host: it keeps the device list, asks the user, and writes
//! everything received to disk through the [`IncomingSink`] it hands out.
//! Adapters only speak their protocol. They never touch FreeDrop's own
//! identity, trust group or transport: an external device is always a
//! stranger, and what each protocol proves about a peer is reported as it is
//! ([`PeerAuth`]) so the user interface can warn about weak ones.
//!
//! The per-protocol design, security analysis and platform matrix are in
//! `docs/INTEROP.md`. [`host`] has a small stand-alone host (a folder and a
//! channel) for tests and command-line use.

use std::path::PathBuf;

pub use freedrop_core::external::{
    ExternalHost, ExternalIncoming, ExternalPeer, ExternalProtocol, IncomingSink, OutgoingItem,
    OutgoingOffer, PeerAuth, PeerCaps, Presence, ProtocolId, ProtocolState, SendOutcome,
    TransferCtl,
};
pub use freedrop_core::model::{DeviceKind, ItemKind, TransferItem};

pub mod host;
pub mod known;

#[cfg(feature = "localsend")]
pub mod localsend;
#[cfg(feature = "mta")]
pub mod mta;
#[cfg(feature = "quickshare")]
pub mod quickshare;
pub mod switch;
#[cfg(feature = "xiaomi")]
pub mod xiaomi;

/// What every adapter is built with.
#[derive(Clone, Debug)]
pub struct ModuleContext {
    /// Name announced when nothing else is given (the host's presence sets
    /// the name while discoverable).
    pub device_name: String,
    pub device_kind: DeviceKind,
    /// Private state of this adapter (`<data>/interop/<protocol>/`): keys,
    /// identifiers, pinned peers.
    pub state_dir: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("TLS error: {0}")]
    Tls(String),
    #[error("unknown device {0}")]
    UnknownPeer(String),
    #[error("the device cannot be used: {0}")]
    Unsupported(String),
    #[error("declined by the receiver")]
    Declined,
    #[error("the receiver requires a PIN")]
    PinRequired,
    #[error("cancelled")]
    Cancelled,
    #[error("the certificate of {0} does not match the one announced or pinned")]
    FingerprintMismatch(String),
    #[error("unsafe path: {0}")]
    UnsafePath(String),
    #[error("the module is not running")]
    NotRunning,
    #[error("{0}")]
    Core(String),
}

impl From<freedrop_core::Error> for Error {
    fn from(err: freedrop_core::Error) -> Self {
        match err {
            freedrop_core::Error::UnsafePath(p) => Error::UnsafePath(p),
            freedrop_core::Error::Cancelled => Error::Cancelled,
            freedrop_core::Error::Io(e) => Error::Io(e),
            other => Error::Core(other.to_string()),
        }
    }
}

impl From<Error> for freedrop_core::Error {
    fn from(err: Error) -> Self {
        use freedrop_core::Error as E;
        match err {
            Error::Io(e) => E::Io(e),
            Error::Protocol(m) => E::Protocol(m),
            Error::Tls(m) => E::Transport(m),
            Error::UnknownPeer(p) => E::DeviceNotFound(p),
            Error::Unsupported(m) => E::InvalidInput(m),
            Error::Declined => E::Remote {
                code: "declined".into(),
                message: "declined by the receiver".into(),
            },
            Error::PinRequired => E::Remote {
                code: "pin_required".into(),
                message: "the receiver requires a PIN".into(),
            },
            Error::Cancelled => E::Cancelled,
            e @ Error::FingerprintMismatch(_) => E::Crypto(e.to_string()),
            Error::UnsafePath(p) => E::UnsafePath(p),
            Error::NotRunning => E::InvalidState("the module is not running".into()),
            Error::Core(m) => E::Protocol(m),
        }
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What an adapter knows about the local visibility.
#[derive(Clone, Debug)]
pub(crate) struct Visibility {
    /// Strangers may find this device and send to it.
    pub discoverable: bool,
    /// Name to announce.
    pub name: String,
    /// The send sheet is open: browse (and, where browsing needs it, announce).
    pub browsing: bool,
}

impl Visibility {
    pub fn new(ctx: &ModuleContext) -> Self {
        Self {
            discoverable: false,
            name: ctx.device_name.clone(),
            browsing: false,
        }
    }

    pub fn apply(&mut self, presence: &Presence) {
        match presence {
            Presence::Hidden => self.discoverable = false,
            Presence::Everyone { name, .. } => {
                self.discoverable = true;
                if !name.is_empty() {
                    self.name = name.clone();
                }
            }
        }
    }
}

/// Split a sender's relative name (`a/b/c.txt`, either slash) into
/// components for [`IncomingSink::file`], which cleans each of them.
pub(crate) fn components(name: &str) -> Vec<String> {
    name.split(['/', '\\'])
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The offer summary for the prompt: files at the top level stay items of
/// their own, files below a folder are summed into one folder item.
pub(crate) fn summarize<'a>(files: impl IntoIterator<Item = (&'a str, u64)>) -> Vec<TransferItem> {
    let mut items: Vec<TransferItem> = Vec::new();
    for (name, size) in files {
        let parts = components(name);
        match parts.as_slice() {
            [] => {}
            [single] => items.push(TransferItem {
                name: single.clone(),
                size,
                kind: ItemKind::File,
                file_count: 1,
            }),
            [top, ..] => {
                match items
                    .iter_mut()
                    .find(|i| i.kind == ItemKind::Folder && &i.name == top)
                {
                    Some(folder) => {
                        folder.size = folder.size.saturating_add(size);
                        folder.file_count += 1;
                    }
                    None => items.push(TransferItem {
                        name: top.clone(),
                        size,
                        kind: ItemKind::Folder,
                        file_count: 1,
                    }),
                }
            }
        }
    }
    items
}

/// A text item for the prompt.
pub(crate) fn text_item(text: &str) -> TransferItem {
    TransferItem {
        name: text.chars().take(40).collect(),
        size: text.len() as u64,
        kind: ItemKind::Text,
        file_count: 1,
    }
}

/// One file to send, after folders were expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct OutFile {
    /// Relative path as sent, `/`-separated (`folder/sub/file.jpg`).
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

impl OutFile {
    /// The file name without its folders.
    pub fn base_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    /// The folders above the file (`folder/sub`), if any.
    pub fn parent(&self) -> Option<&str> {
        self.name.rsplit_once('/').map(|(p, _)| p)
    }
}

/// What an offer becomes on the wire: files (folders expanded in a stable
/// order) and texts (links are texts to every protocol so far).
pub(crate) fn expand(
    offer: &OutgoingOffer,
    max_files: usize,
) -> Result<(Vec<OutFile>, Vec<String>)> {
    fn walk(path: &std::path::Path, name: &str, out: &mut Vec<OutFile>, max: usize) -> Result<()> {
        let meta = std::fs::metadata(path)?;
        if meta.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<std::io::Result<_>>()?;
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let Some(child) = entry.file_name().to_str().map(str::to_owned) else {
                    continue;
                };
                walk(&entry.path(), &format!("{name}/{child}"), out, max)?;
            }
        } else if meta.is_file() {
            out.push(OutFile {
                name: name.to_owned(),
                path: path.to_path_buf(),
                size: meta.len(),
            });
        }
        if out.len() > max {
            return Err(Error::Protocol("too many files".into()));
        }
        Ok(())
    }
    let mut files = Vec::new();
    let mut texts = Vec::new();
    for item in &offer.items {
        match item {
            OutgoingItem::File { path, name, .. } => {
                let size = std::fs::metadata(path)?.len();
                files.push(OutFile {
                    name: components(name)
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "file".into()),
                    path: path.clone(),
                    size,
                });
            }
            OutgoingItem::Folder { path, name } => {
                let name = components(name)
                    .last()
                    .cloned()
                    .unwrap_or_else(|| "folder".into());
                walk(path, &name, &mut files, max_files)?;
            }
            OutgoingItem::Text(text) | OutgoingItem::Link(text) => texts.push(text.clone()),
        }
    }
    if files.len() > max_files {
        return Err(Error::Protocol("too many files".into()));
    }
    if files.is_empty() && texts.is_empty() {
        return Err(Error::Protocol("nothing to send".into()));
    }
    Ok((files, texts))
}

/// Whether a received text is a web link (shown as a link, never opened
/// automatically: `docs/EXTERNAL-PROTOCOLS.md` section 7).
pub(crate) fn is_web_link(text: &str) -> bool {
    let t = text.trim();
    (t.starts_with("http://") || t.starts_with("https://")) && !t.contains(char::is_whitespace)
}

/// Random bytes from the system generator.
pub(crate) fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("system random number generator");
    b
}

/// Random lowercase hex string of `bytes` bytes.
pub(crate) fn random_hex(bytes: usize) -> String {
    let mut b = vec![0u8; bytes];
    getrandom::fill(&mut b).expect("system random number generator");
    data_encoding::HEXLOWER.encode(&b)
}

/// A MIME type from a file name's extension, for the receiver's icons.
pub(crate) fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("apk") => "application/vnd.android.package-archive",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_groups_folders() {
        let items = summarize([
            ("a.jpg", 3),
            ("pics/b.jpg", 4),
            ("pics/sub/c.jpg", 5),
            ("docs\\d.pdf", 6),
        ]);
        assert_eq!(items.len(), 3);
        assert_eq!(items[0].kind, ItemKind::File);
        assert_eq!(
            (items[1].name.as_str(), items[1].size, items[1].file_count),
            ("pics", 9, 2)
        );
        assert_eq!(items[2].name, "docs");
    }

    #[test]
    fn links_are_recognised() {
        assert!(is_web_link(" https://example.com/x?y=1 "));
        assert!(!is_web_link("see https://example.com"));
        assert!(!is_web_link("javascript:alert(1)"));
    }

    #[test]
    fn offers_expand_folders_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pics");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.jpg"), b"a").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"bb").unwrap();
        let offer = OutgoingOffer {
            items: vec![
                OutgoingItem::Folder {
                    path: root,
                    name: "pics".into(),
                },
                OutgoingItem::Link("https://example.com".into()),
            ],
            thumbnail: None,
        };
        let (files, texts) = expand(&offer, 100).unwrap();
        let names: Vec<_> = files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["pics/a.jpg", "pics/sub/b.txt"]);
        assert_eq!(files[1].parent(), Some("pics/sub"));
        assert_eq!(files[1].base_name(), "b.txt");
        assert_eq!(texts, ["https://example.com"]);
        let empty = OutgoingOffer {
            items: vec![],
            thumbnail: None,
        };
        assert!(expand(&empty, 100).is_err());
    }
}
