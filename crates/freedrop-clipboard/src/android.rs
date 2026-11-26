//! Android clipboard backend.
//!
//! Android differs from the desktop systems in two ways that shape this
//! backend:
//!
//! * There is no "promise" for text: whatever is on the clipboard must be
//!   there in full. So when another device announces text, it is fetched
//!   right away and written normally. Images can stay lazy, because a clip
//!   may hold a `content://` URI whose bytes are produced by the app's content
//!   provider when (and only when) another app opens it.
//! * Reading the clipboard is restricted to the focused app and the input
//!   method. The app shell decides *when* it is able to read (app in front, a
//!   "sync clipboard" action, or a privileged Shizuku helper) and reports
//!   what it read through [`AndroidClipboard::local_copy`].
//!
//! This module only contains the logic and is free of JNI, so it compiles
//! (and is tested) on every platform. The Android app implements
//! [`AndroidPort`] on top of `ClipboardManager`.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    RemoteOffer, SkipReason,
};
use freedrop_core::{Error, Result};

/// The same content reported again within this time is one copy, not two
/// (the shell may see a copy through more than one channel).
const DUPLICATE_WINDOW: Duration = Duration::from_secs(2);

/// What the Android side must be able to do with the system clipboard.
///
/// Every clip written through this trait must be recognisable by the shell as
/// FreeDrop's own, so that it never comes back through
/// [`AndroidClipboard::local_copy`].
pub trait AndroidPort: Send + Sync + 'static {
    /// Replace the clipboard with `text`.
    fn set_text(&self, text: &str) -> std::result::Result<(), String>;

    /// Replace the clipboard with a content URI standing for the image of
    /// the offer `token`. When an app opens that URI the provider calls
    /// [`AndroidClipboard::read_image`] with the same token.
    fn set_image(&self, token: &str) -> std::result::Result<(), String>;

    /// The offer is over. If the clipboard can be inspected and still holds
    /// what `set_text` / `set_image` placed, clear it; otherwise leave it.
    fn clear_own(&self);
}

/// Something the user copied on this device, as read by the shell.
#[derive(Clone, Default)]
pub struct LocalCopy {
    pub text: Option<String>,
    pub png: Option<Vec<u8>>,
    /// The clip carries `ClipDescription.EXTRA_IS_SENSITIVE`.
    pub sensitive: bool,
}

#[derive(Default)]
struct State {
    host: Option<Arc<dyn ClipboardHost>>,
    /// The remote offer currently represented on the clipboard.
    offer: Option<RemoteOffer>,
    last_copy: Option<(u64, Instant)>,
}

/// [`ClipboardBackend`] for Android; see the module documentation.
pub struct AndroidClipboard {
    port: Arc<dyn AndroidPort>,
    state: Arc<Mutex<State>>,
}

/// Text form of an offer ID, used in content URIs.
pub fn offer_token(id: &OfferId) -> String {
    id.0.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn fingerprint(copy: &LocalCopy) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    copy.text.hash(&mut hasher);
    copy.png.hash(&mut hasher);
    copy.sensitive.hash(&mut hasher);
    hasher.finish()
}

impl AndroidClipboard {
    pub fn new(port: Arc<dyn AndroidPort>) -> Self {
        AndroidClipboard {
            port,
            state: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The user copied something on this device. Must not be called for
    /// clips FreeDrop wrote itself, and not from a thread of the async
    /// runtime.
    pub fn local_copy(&self, copy: LocalCopy) {
        let host = {
            let mut state = self.lock();
            let Some(host) = state.host.clone() else {
                return;
            };
            let print = fingerprint(&copy);
            let now = Instant::now();
            if state.last_copy.is_some_and(|(last, at)| {
                last == print && now.duration_since(at) < DUPLICATE_WINDOW
            }) {
                return;
            }
            state.last_copy = Some((print, now));
            // Whatever we offered is no longer what the clipboard holds.
            state.offer = None;
            host
        };
        let change = if copy.sensitive {
            LocalChange::Skipped(SkipReason::Sensitive)
        } else {
            let mut items = Vec::new();
            if let Some(text) = copy.text.filter(|text| !text.is_empty()) {
                items.push(ClipboardItem::text(&text.replace("\r\n", "\n")));
            }
            if let Some(png) = copy.png.filter(|png| !png.is_empty()) {
                items.push(ClipboardItem::png(png));
            }
            let total: u64 = items.iter().map(|item| item.data.len() as u64).sum();
            if items.is_empty() {
                LocalChange::Skipped(SkipReason::Empty)
            } else if total > host.max_bytes() {
                LocalChange::Skipped(SkipReason::TooLarge)
            } else {
                LocalChange::Content(items)
            }
        };
        host.local_change(change);
    }

    /// Bytes of the image behind `token`, fetched from the offering device.
    /// Blocks; called by the content provider when an app pastes.
    pub fn read_image(&self, token: &str) -> Result<Vec<u8>> {
        let (host, id) = {
            let state = self.lock();
            let offer = state
                .offer
                .as_ref()
                .filter(|offer| offer_token(&offer.id) == token)
                .filter(|offer| offer.kinds.iter().any(|kind| kind.mime == MIME_PNG))
                .ok_or_else(|| Error::InvalidState("this clipboard image has expired".into()))?;
            let host = state
                .host
                .clone()
                .ok_or_else(|| Error::InvalidState("clipboard backend is not started".into()))?;
            (host, offer.id)
        };
        host.fetch(&id, MIME_PNG)
    }
}

impl ClipboardBackend for AndroidClipboard {
    fn name(&self) -> &'static str {
        "android"
    }

    fn start(&self, host: Arc<dyn ClipboardHost>) -> Result<()> {
        self.lock().host = Some(host);
        Ok(())
    }

    fn offer(&self, offer: RemoteOffer) -> Result<()> {
        let has = |mime: &str| offer.kinds.iter().any(|kind| kind.mime == mime);
        let (has_text, has_image) = (has(MIME_TEXT), has(MIME_PNG));
        if !has_text && !has_image {
            return Err(Error::InvalidInput(
                "nothing in this offer can be pasted".into(),
            ));
        }
        let id = offer.id;
        let host = {
            let mut state = self.lock();
            let host = state
                .host
                .clone()
                .ok_or_else(|| Error::InvalidState("clipboard backend is not started".into()))?;
            state.offer = Some(offer);
            host
        };
        if has_text {
            // No promises for text on Android: get it now. Off the caller's
            // thread, because the fetch blocks on the network.
            let port = self.port.clone();
            let state = self.state.clone();
            std::thread::Builder::new()
                .name("freedrop-clip-fetch".into())
                .spawn(move || {
                    let Ok(data) = host.fetch(&id, MIME_TEXT) else {
                        return;
                    };
                    let current = state
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .offer
                        .as_ref()
                        .is_some_and(|offer| offer.id == id);
                    if !current {
                        return;
                    }
                    let text = String::from_utf8_lossy(&data);
                    if let Err(err) = port.set_text(&text) {
                        tracing::warn!("cannot write the clipboard: {err}");
                    }
                })
                .map_err(|e| Error::InvalidState(format!("cannot start the fetch thread: {e}")))?;
            Ok(())
        } else {
            self.port
                .set_image(&offer_token(&id))
                .map_err(|e| Error::InvalidState(format!("cannot write the clipboard: {e}")))
        }
    }

    fn withdraw(&self, offer: &OfferId) -> Result<()> {
        let ours = {
            let mut state = self.lock();
            let ours = state
                .offer
                .as_ref()
                .is_some_and(|current| current.id == *offer);
            if ours {
                state.offer = None;
            }
            ours
        };
        if ours {
            self.port.clear_own();
        }
        Ok(())
    }

    fn stop(&self) {
        let had_offer = {
            let mut state = self.lock();
            state.host = None;
            state.offer.take().is_some()
        };
        if had_offer {
            self.port.clear_own();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use freedrop_core::DeviceId;
    use freedrop_core::clipboard::OfferedKind;

    use super::*;

    #[derive(Debug, PartialEq)]
    enum PortCall {
        Text(String),
        Image(String),
        Clear,
    }

    struct FakePort(Mutex<mpsc::Sender<PortCall>>);

    impl AndroidPort for FakePort {
        fn set_text(&self, text: &str) -> std::result::Result<(), String> {
            let _ = self.0.lock().unwrap().send(PortCall::Text(text.into()));
            Ok(())
        }
        fn set_image(&self, token: &str) -> std::result::Result<(), String> {
            let _ = self.0.lock().unwrap().send(PortCall::Image(token.into()));
            Ok(())
        }
        fn clear_own(&self) {
            let _ = self.0.lock().unwrap().send(PortCall::Clear);
        }
    }

    #[derive(Default)]
    struct FakeHost {
        changes: Mutex<Vec<LocalChange>>,
        fetches: Mutex<Vec<String>>,
    }

    impl ClipboardHost for FakeHost {
        fn local_change(&self, change: LocalChange) {
            self.changes.lock().unwrap().push(change);
        }
        fn fetch(&self, _offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
            self.fetches.lock().unwrap().push(mime.to_string());
            Ok(if mime == MIME_TEXT {
                b"hello".to_vec()
            } else {
                vec![1, 2, 3]
            })
        }
        fn max_bytes(&self) -> u64 {
            16
        }
    }

    fn setup() -> (AndroidClipboard, Arc<FakeHost>, mpsc::Receiver<PortCall>) {
        let (tx, rx) = mpsc::channel();
        let clipboard = AndroidClipboard::new(Arc::new(FakePort(Mutex::new(tx))));
        let host = Arc::new(FakeHost::default());
        clipboard.start(host.clone()).unwrap();
        (clipboard, host, rx)
    }

    fn offer(id: u8, mimes: &[&str]) -> RemoteOffer {
        RemoteOffer {
            id: OfferId([id; 16]),
            from: DeviceId::from_public_key(&[9; 32]),
            kinds: mimes
                .iter()
                .map(|mime| OfferedKind {
                    mime: mime.to_string(),
                    size: 5,
                })
                .collect(),
        }
    }

    fn next(rx: &mpsc::Receiver<PortCall>) -> PortCall {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("the port was not called")
    }

    #[test]
    fn text_is_fetched_immediately() {
        let (clipboard, host, rx) = setup();
        clipboard.offer(offer(1, &[MIME_TEXT])).unwrap();
        assert_eq!(next(&rx), PortCall::Text("hello".into()));
        assert_eq!(*host.fetches.lock().unwrap(), [MIME_TEXT]);
    }

    #[test]
    fn images_stay_lazy_until_read() {
        let (clipboard, host, rx) = setup();
        clipboard.offer(offer(2, &[MIME_PNG])).unwrap();
        let token = offer_token(&OfferId([2; 16]));
        assert_eq!(next(&rx), PortCall::Image(token.clone()));
        assert!(host.fetches.lock().unwrap().is_empty());
        assert_eq!(clipboard.read_image(&token).unwrap(), [1, 2, 3]);
        assert!(clipboard.read_image("00").is_err());
    }

    #[test]
    fn withdraw_clears_and_expires_the_image() {
        let (clipboard, _host, rx) = setup();
        clipboard.offer(offer(3, &[MIME_PNG])).unwrap();
        let token = offer_token(&OfferId([3; 16]));
        let _ = next(&rx);
        // Another offer's withdrawal does not touch ours.
        clipboard.withdraw(&OfferId([4; 16])).unwrap();
        assert!(clipboard.read_image(&token).is_ok());
        clipboard.withdraw(&OfferId([3; 16])).unwrap();
        assert_eq!(next(&rx), PortCall::Clear);
        assert!(clipboard.read_image(&token).is_err());
    }

    #[test]
    fn local_copies_are_classified() {
        let (clipboard, host, _rx) = setup();
        clipboard.local_copy(LocalCopy {
            text: Some("a\r\nb".into()),
            ..LocalCopy::default()
        });
        clipboard.local_copy(LocalCopy {
            text: Some("secret".into()),
            sensitive: true,
            ..LocalCopy::default()
        });
        clipboard.local_copy(LocalCopy::default());
        clipboard.local_copy(LocalCopy {
            png: Some(vec![0; 32]),
            ..LocalCopy::default()
        });
        assert_eq!(
            *host.changes.lock().unwrap(),
            [
                LocalChange::Content(vec![ClipboardItem::text("a\nb")]),
                LocalChange::Skipped(SkipReason::Sensitive),
                LocalChange::Skipped(SkipReason::Empty),
                LocalChange::Skipped(SkipReason::TooLarge),
            ]
        );
    }

    #[test]
    fn the_same_copy_reported_twice_counts_once() {
        let (clipboard, host, _rx) = setup();
        let copy = LocalCopy {
            text: Some("x".into()),
            ..LocalCopy::default()
        };
        clipboard.local_copy(copy.clone());
        clipboard.local_copy(copy);
        assert_eq!(host.changes.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_local_copy_ends_the_remote_offer() {
        let (clipboard, _host, rx) = setup();
        clipboard.offer(offer(5, &[MIME_PNG])).unwrap();
        let _ = next(&rx);
        clipboard.local_copy(LocalCopy {
            text: Some("mine".into()),
            ..LocalCopy::default()
        });
        assert!(
            clipboard
                .read_image(&offer_token(&OfferId([5; 16])))
                .is_err()
        );
        // Nothing of ours is left to clear.
        clipboard.withdraw(&OfferId([5; 16])).unwrap();
        assert!(rx.try_recv().is_err());
    }
}
