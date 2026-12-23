//! A small stand-alone host for tests and command-line use.
//!
//! The real host is `freedrop_core::Node` (`docs/EXTERNAL-PROTOCOLS.md`
//! section 4.3). [`ChannelHost`] reports everything as [`HostEvent`]s on a
//! channel and writes accepted transfers into one folder with a
//! [`FolderSink`]; [`SimpleCtl`] records what a sender reports.
//!
//! Every name is hostile input: it is cleaned with the core's rules
//! (`freedrop_core::sanitize`), top-level names never overwrite anything in
//! the folder, and nothing can escape it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use freedrop_core::sanitize::{PathMapper, Slot, reserve_unique, safe_join};
use tokio::io::AsyncWrite;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    ExternalHost, ExternalIncoming, ExternalPeer, IncomingSink, ProtocolId, ProtocolState,
    TransferCtl,
};

/// Places the files of one incoming transfer below a folder.
pub struct Placer {
    root: PathBuf,
    /// Top-level folder name as sent -> (reserved folder, mapper inside it).
    folders: HashMap<String, (PathBuf, PathMapper)>,
}

impl Placer {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            folders: HashMap::new(),
        }
    }

    /// Reserve a path for a file at `components` (as sent). The file is
    /// created empty; parent folders are created.
    pub fn place(&mut self, components: &[String]) -> crate::Result<PathBuf> {
        match components {
            [] => Err(crate::Error::UnsafePath("empty file name".into())),
            [single] => {
                std::fs::create_dir_all(&self.root)?;
                Ok(reserve_unique(&self.root, single, Slot::File)?)
            }
            [top, rest @ ..] => {
                if !self.folders.contains_key(top) {
                    std::fs::create_dir_all(&self.root)?;
                    let dir = reserve_unique(&self.root, top, Slot::Dir)?;
                    self.folders.insert(top.clone(), (dir, PathMapper::new()));
                }
                let (dir, mapper) = self.folders.get_mut(top).expect("inserted above");
                let relative = mapper.map_file(rest)?;
                let path = safe_join(dir, &relative)?;
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&path)?;
                Ok(path)
            }
        }
    }

    /// The top-level folders created so far.
    pub fn folders(&self) -> Vec<PathBuf> {
        self.folders.values().map(|(dir, _)| dir.clone()).collect()
    }
}

/// What a finished incoming transfer left.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Received {
    pub files: Vec<PathBuf>,
    pub texts: Vec<String>,
    pub links: Vec<String>,
}

/// Everything [`ChannelHost`] reports.
#[derive(Debug)]
pub enum HostEvent {
    PeerFound(ExternalPeer),
    PeerLost {
        protocol: ProtocolId,
        key: String,
    },
    State {
        protocol: ProtocolId,
        state: ProtocolState,
    },
    /// Answer `true` to accept; dropping `reply` declines.
    Incoming {
        request: ExternalIncoming,
        reply: oneshot::Sender<bool>,
    },
    Received(Received),
    Failed {
        reason: String,
    },
}

/// A host that writes into one folder and reports on a channel.
pub struct ChannelHost {
    folder: PathBuf,
    events: mpsc::UnboundedSender<HostEvent>,
    /// Cancels every sink handed out (the local user's "cancel").
    pub cancel: CancellationToken,
}

impl ChannelHost {
    pub fn new(folder: &Path) -> (Self, mpsc::UnboundedReceiver<HostEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (
            Self {
                folder: folder.to_path_buf(),
                events: tx,
                cancel: CancellationToken::new(),
            },
            rx,
        )
    }
}

#[async_trait]
impl ExternalHost for ChannelHost {
    fn peer_found(&self, peer: ExternalPeer) {
        let _ = self.events.send(HostEvent::PeerFound(peer));
    }

    fn peer_lost(&self, protocol: ProtocolId, key: &str) {
        let _ = self.events.send(HostEvent::PeerLost {
            protocol,
            key: key.to_owned(),
        });
    }

    fn state(&self, protocol: ProtocolId, state: ProtocolState) {
        let _ = self.events.send(HostEvent::State { protocol, state });
    }

    async fn incoming(&self, request: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
        let (tx, rx) = oneshot::channel();
        self.events
            .send(HostEvent::Incoming { request, reply: tx })
            .ok()?;
        if !rx.await.unwrap_or(false) {
            return None;
        }
        Some(Box::new(FolderSink {
            placer: Placer::new(&self.folder),
            created: Vec::new(),
            top_files: Vec::new(),
            received: Received::default(),
            events: self.events.clone(),
            cancel: self.cancel.child_token(),
        }))
    }
}

/// Writes one transfer into a folder. Partial files are removed on failure.
pub struct FolderSink {
    placer: Placer,
    created: Vec<PathBuf>,
    top_files: Vec<PathBuf>,
    received: Received,
    events: mpsc::UnboundedSender<HostEvent>,
    cancel: CancellationToken,
}

#[async_trait]
impl IncomingSink for FolderSink {
    async fn file(
        &mut self,
        path: &[String],
        _size: Option<u64>,
    ) -> freedrop_core::Result<Box<dyn AsyncWrite + Send + Unpin>> {
        let target = self.placer.place(path)?;
        self.created.push(target.clone());
        if path.len() == 1 {
            self.top_files.push(target.clone());
        }
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&target)
            .await?;
        Ok(Box::new(file))
    }

    async fn text(&mut self, text: String) -> freedrop_core::Result<()> {
        self.received.texts.push(text);
        Ok(())
    }

    async fn link(&mut self, url: String) -> freedrop_core::Result<()> {
        self.received.links.push(url);
        Ok(())
    }

    async fn finish(mut self: Box<Self>) -> freedrop_core::Result<()> {
        let mut files = std::mem::take(&mut self.top_files);
        files.extend(self.placer.folders());
        self.received.files = files;
        let _ = self
            .events
            .send(HostEvent::Received(std::mem::take(&mut self.received)));
        Ok(())
    }

    async fn fail(self: Box<Self>, reason: &str) {
        for path in &self.created {
            let _ = tokio::fs::remove_file(path).await;
        }
        for dir in self.placer.folders() {
            let _ = tokio::fs::remove_dir_all(dir).await;
        }
        let _ = self.events.send(HostEvent::Failed {
            reason: reason.to_owned(),
        });
    }

    fn cancelled(&self) -> CancellationToken {
        self.cancel.clone()
    }
}

/// Records what a sender reports.
#[derive(Default)]
pub struct SimpleCtl {
    pub cancel: CancellationToken,
    pub bytes: AtomicU64,
    pub code: Mutex<Option<String>>,
    pub waited: std::sync::atomic::AtomicBool,
}

impl TransferCtl for SimpleCtl {
    fn waiting(&self) {
        self.waited.store(true, Ordering::Release);
    }

    fn progress(&self, bytes_done: u64) {
        self.bytes.store(bytes_done, Ordering::Release);
    }

    fn cancelled(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn verification_code(&self, code: &str) {
        *self.code.lock().unwrap() = Some(code.to_owned());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parts(name: &str) -> Vec<String> {
        crate::components(name)
    }

    #[test]
    fn names_are_cleaned_and_never_escape() {
        let dir = tempfile::tempdir().unwrap();
        let mut placer = Placer::new(dir.path());
        let a = placer.place(&parts("a.txt")).unwrap();
        let b = placer.place(&parts("a.txt")).unwrap();
        assert_ne!(a, b);
        assert!(placer.place(&parts("../x")).is_err());
        let c = placer.place(&parts("folder/sub/c.txt")).unwrap();
        assert!(c.starts_with(dir.path().join("folder")));
        let d = placer.place(&parts("folder/sub/c.txt")).unwrap();
        assert_ne!(c, d);
        assert!(placer.place(&parts("folder/../../evil")).is_err());
        let e = placer.place(&parts("C:\\Windows\\x.dll")).unwrap();
        assert!(e.starts_with(dir.path()));
        assert_eq!(placer.folders().len(), 2);
    }
}
