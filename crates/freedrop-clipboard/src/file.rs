//! A directory that stands in for the system clipboard.
//!
//! Meant for testing and scripting: it lets one instance use a real system
//! clipboard while another one is driven with plain files.
//!
//! ```text
//! <dir>/copy/text.txt     write/replace to "copy" text (UTF-8)
//! <dir>/copy/image.png    write/replace to "copy" an image
//! <dir>/copy/sensitive    if present, copies are marked private (not synced)
//! <dir>/offer.json        exists while another device's content is offered
//! <dir>/paste             create to "paste": the offered content is fetched
//!                         now and written to <dir>/pasted/
//! <dir>/pasted/text.txt   result of the last paste
//! <dir>/pasted/image.png
//! <dir>/pasted/done       written last, when a paste finished
//! <dir>/log.txt           one line per event with a millisecond timestamp
//! ```
//!
//! Without a remote offer a paste yields the last local copy, like a real
//! clipboard would.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    RemoteOffer, SkipReason,
};
use freedrop_core::{Error, Result, now_unix_ms};

const POLL: Duration = Duration::from_millis(100);
const SOURCES: [(&str, &str); 2] = [("text.txt", MIME_TEXT), ("image.png", MIME_PNG)];

/// Modification stamp of the files in `copy/`.
type Stamp = Vec<(String, Option<(SystemTime, u64)>)>;

#[derive(Default)]
struct State {
    host: Option<Arc<dyn ClipboardHost>>,
    local: Vec<ClipboardItem>,
    remote: Option<RemoteOffer>,
}

/// File based [`ClipboardBackend`].
pub struct FileClipboard {
    dir: PathBuf,
    state: Arc<Mutex<State>>,
    running: Arc<AtomicBool>,
}

impl FileClipboard {
    /// Use `dir` (created if missing) as the clipboard.
    pub fn new(dir: impl Into<PathBuf>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(dir.join("copy"))?;
        fs::create_dir_all(dir.join("pasted"))?;
        let _ = fs::remove_file(dir.join("offer.json"));
        let _ = fs::remove_file(dir.join("paste"));
        Ok(FileClipboard {
            dir,
            state: Arc::default(),
            running: Arc::new(AtomicBool::new(false)),
        })
    }
}

fn log(dir: &Path, line: &str) {
    if let Ok(mut file) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("log.txt"))
    {
        let _ = writeln!(file, "{} {line}", now_unix_ms());
    }
}

fn stamp(dir: &Path) -> Stamp {
    ["text.txt", "image.png", "sensitive"]
        .iter()
        .map(|name| {
            let meta = fs::metadata(dir.join("copy").join(name)).ok();
            (
                name.to_string(),
                meta.and_then(|meta| Some((meta.modified().ok()?, meta.len()))),
            )
        })
        .collect()
}

fn mime_file(mime: &str) -> Option<&'static str> {
    SOURCES
        .iter()
        .find(|(_, known)| *known == mime)
        .map(|(file, _)| *file)
}

/// The user "copied": read `copy/` and tell the host.
fn local_copy(dir: &Path, state: &Mutex<State>) {
    let copy = dir.join("copy");
    let sensitive = copy.join("sensitive").exists();
    let mut items = Vec::new();
    for (file, mime) in SOURCES {
        if let Ok(data) = fs::read(copy.join(file))
            && !data.is_empty()
        {
            items.push(ClipboardItem {
                mime: mime.to_string(),
                data,
            });
        }
    }
    let (host, change) = {
        let mut state = state.lock().unwrap_or_else(|p| p.into_inner());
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
    let _ = fs::remove_file(dir.join("offer.json"));
    log(dir, &format!("local copy: {change:?}"));
    host.local_change(change);
}

/// The user "pasted": write what the clipboard holds to `pasted/`.
fn paste(dir: &Path, state: &Mutex<State>) {
    let pasted = dir.join("pasted");
    for name in ["text.txt", "image.png", "done"] {
        let _ = fs::remove_file(pasted.join(name));
    }
    let (host, remote, local) = {
        let state = state.lock().unwrap_or_else(|p| p.into_inner());
        (
            state.host.clone(),
            state.remote.clone(),
            state.local.clone(),
        )
    };
    let mut summary = Vec::new();
    match (host, remote) {
        (Some(host), Some(offer)) => {
            for kind in &offer.kinds {
                let Some(file) = mime_file(&kind.mime) else {
                    continue;
                };
                log(
                    dir,
                    &format!("paste: fetching {} from {}", kind.mime, offer.from),
                );
                match host.fetch(&offer.id, &kind.mime) {
                    Ok(data) => {
                        log(
                            dir,
                            &format!("paste: fetched {} ({} bytes)", kind.mime, data.len()),
                        );
                        summary.push(format!("remote {} {}", kind.mime, data.len()));
                        let _ = fs::write(pasted.join(file), data);
                    }
                    Err(err) => {
                        log(dir, &format!("paste: fetching {} failed: {err}", kind.mime));
                        summary.push(format!("error {} {err}", kind.mime));
                    }
                }
            }
        }
        _ => {
            for item in &local {
                if let Some(file) = mime_file(&item.mime) {
                    summary.push(format!("local {} {}", item.mime, item.data.len()));
                    let _ = fs::write(pasted.join(file), &item.data);
                }
            }
            log(dir, "paste: local content");
        }
    }
    let _ = fs::write(pasted.join("done"), summary.join("\n"));
}

impl ClipboardBackend for FileClipboard {
    fn name(&self) -> &'static str {
        "file"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        if self.running.swap(true, Ordering::SeqCst) {
            return Err(Error::InvalidState(
                "the file clipboard is already running".into(),
            ));
        }
        self.state.lock().unwrap_or_else(|p| p.into_inner()).host = Some(host);
        let (dir, state, running) = (self.dir.clone(), self.state.clone(), self.running.clone());
        log(&dir, "started");
        // Whatever is in copy/ at start is old news. Taken before the thread
        // runs so that a copy made right after `start` returns is seen.
        let mut handled = stamp(&dir);
        std::thread::Builder::new()
            .name("freedrop-file-clipboard".into())
            .spawn(move || {
                let mut previous = handled.clone();
                while running.load(Ordering::SeqCst) {
                    std::thread::sleep(POLL);
                    let current = stamp(&dir);
                    // Act once the files stopped changing (writers are not atomic).
                    if current != handled && current == previous {
                        handled = current.clone();
                        local_copy(&dir, &state);
                    }
                    previous = current;
                    if dir.join("paste").exists() {
                        let _ = fs::remove_file(dir.join("paste"));
                        paste(&dir, &state);
                    }
                }
            })?;
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        let kinds: Vec<String> = offer
            .kinds
            .iter()
            .map(|kind| format!("{{\"mime\":\"{}\",\"size\":{}}}", kind.mime, kind.size))
            .collect();
        let id: String = offer
            .id
            .0
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let json = format!(
            "{{\"id\":\"{id}\",\"from\":\"{}\",\"kinds\":[{}]}}\n",
            offer.from,
            kinds.join(",")
        );
        log(
            &self.dir,
            &format!("remote offer {:?} from {}", offer.id, offer.from),
        );
        self.state.lock().unwrap_or_else(|p| p.into_inner()).remote = Some(offer);
        fs::write(self.dir.join("offer.json"), json)?;
        Ok(())
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state
            .remote
            .as_ref()
            .is_some_and(|current| current.id == *offer)
        {
            state.remote = None;
            let _ = fs::remove_file(self.dir.join("offer.json"));
            log(&self.dir, &format!("remote offer {offer:?} withdrawn"));
        }
        Ok(())
    }

    fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.host = None;
        state.remote = None;
        let _ = fs::remove_file(self.dir.join("offer.json"));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use freedrop_core::DeviceId;
    use freedrop_core::clipboard::OfferedKind;

    use super::*;

    struct TestHost {
        changes: Mutex<mpsc::Sender<LocalChange>>,
    }

    impl ClipboardHost for TestHost {
        fn local_change(&self, change: LocalChange) {
            let _ = self.changes.lock().unwrap().send(change);
        }
        fn fetch(&self, _offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
            Ok(format!("remote {mime}").into_bytes())
        }
        fn max_bytes(&self) -> u64 {
            1000
        }
    }

    fn wait_for(path: &Path) {
        for _ in 0..100 {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("{} never appeared", path.display());
    }

    #[test]
    fn files_drive_copy_offer_and_paste() {
        let dir = tempfile::tempdir().unwrap();
        let clipboard = FileClipboard::new(dir.path()).unwrap();
        let (tx, rx) = mpsc::channel();
        clipboard
            .start(Arc::new(TestHost {
                changes: Mutex::new(tx),
            }))
            .unwrap();

        // Copy.
        fs::write(dir.path().join("copy/text.txt"), "local text").unwrap();
        let change = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(
            change,
            LocalChange::Content(vec![ClipboardItem::text("local text")])
        );

        // A remote offer shows up without anything being fetched.
        let offer = RemoteOffer {
            id: OfferId([1; 16]),
            from: DeviceId::from_public_key(&[2; 32]),
            kinds: vec![OfferedKind {
                mime: MIME_TEXT.into(),
                size: 10,
            }],
        };
        clipboard.offer(offer.clone()).unwrap();
        assert!(dir.path().join("offer.json").exists());
        assert!(!dir.path().join("pasted/text.txt").exists());
        assert!(rx.try_recv().is_err(), "an offer is not a local copy");

        // Paste fetches.
        fs::write(dir.path().join("paste"), "").unwrap();
        wait_for(&dir.path().join("pasted/done"));
        assert_eq!(
            fs::read_to_string(dir.path().join("pasted/text.txt")).unwrap(),
            format!("remote {MIME_TEXT}")
        );

        // After the offer is withdrawn the local content is back.
        clipboard.withdraw(&offer.id).unwrap();
        assert!(!dir.path().join("offer.json").exists());
        fs::remove_file(dir.path().join("pasted/done")).unwrap();
        fs::write(dir.path().join("paste"), "").unwrap();
        wait_for(&dir.path().join("pasted/done"));
        assert_eq!(
            fs::read_to_string(dir.path().join("pasted/text.txt")).unwrap(),
            "local text"
        );

        // Private and oversized copies are reported as skipped.
        fs::write(dir.path().join("copy/sensitive"), "").unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            LocalChange::Skipped(SkipReason::Sensitive)
        );
        fs::remove_file(dir.path().join("copy/sensitive")).unwrap();
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            LocalChange::Content(_)
        ));
        fs::write(dir.path().join("copy/text.txt"), "x".repeat(2000)).unwrap();
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(5)).unwrap(),
            LocalChange::Skipped(SkipReason::TooLarge)
        );
        clipboard.stop();
    }
}
