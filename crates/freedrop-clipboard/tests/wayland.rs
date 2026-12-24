#![cfg(all(unix, not(any(target_os = "android", target_vendor = "apple"))))]

//! Tests of the Wayland data-control clipboard backend.
//!
//! Two kinds of compositor are involved:
//!
//! * the **system compositor** (whatever `WAYLAND_DISPLAY` points to) is only
//!   asked what it supports; if it has no data-control protocol (WSLg, GNOME)
//!   the backend has to say so clearly;
//! * a small **in-process compositor** (see [`compositor`]) that implements
//!   `wl_seat` and either data-control protocol over a real Unix socket. It
//!   also plays the other applications: the tests make it "copy" and "paste".
//!   This is what exercises the backend's protocol handling, including the
//!   file descriptor passing, without needing wlroots, KWin & co.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use freedrop_clipboard::wayland::MIME_OWN_SOURCE;
use freedrop_clipboard::{SetupError, WaylandClipboard};
use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    OfferedKind, RemoteOffer, SkipReason,
};
use freedrop_core::{DeviceId, Error, Result};

use compositor::{Config, Mock, Proto, Serve};

const HINT: &str = "x-kde-passwordManagerHint";
const TEXT_TARGETS: [&str; 5] = [
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "TEXT",
];
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nnot really an image";

// ------------------------------------------------------------------ host

struct TestHost {
    changes: Mutex<mpsc::Sender<LocalChange>>,
    /// Every `fetch` call, in order.
    fetched: Mutex<Vec<(OfferId, String)>>,
    /// What the "other device" has; a missing type makes the fetch fail.
    remote: Mutex<HashMap<String, Vec<u8>>>,
    fetch_delay: Mutex<Duration>,
    max_bytes: u64,
}

impl TestHost {
    fn fetched(&self) -> Vec<(OfferId, String)> {
        self.fetched.lock().unwrap().clone()
    }
}

impl ClipboardHost for TestHost {
    fn local_change(&self, change: LocalChange) {
        let _ = self.changes.lock().unwrap().send(change);
    }

    fn fetch(&self, offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
        self.fetched
            .lock()
            .unwrap()
            .push((*offer, mime.to_string()));
        let delay = *self.fetch_delay.lock().unwrap();
        thread::sleep(delay);
        self.remote
            .lock()
            .unwrap()
            .get(mime)
            .cloned()
            .ok_or(Error::Offline)
    }

    fn max_bytes(&self) -> u64 {
        self.max_bytes
    }
}

fn new_host() -> (Arc<TestHost>, mpsc::Receiver<LocalChange>) {
    let (tx, rx) = mpsc::channel();
    let remote = HashMap::from([
        (MIME_TEXT.to_string(), b"text from afar".to_vec()),
        (MIME_PNG.to_string(), PNG.to_vec()),
    ]);
    let host = TestHost {
        changes: Mutex::new(tx),
        fetched: Mutex::default(),
        remote: Mutex::new(remote),
        fetch_delay: Mutex::new(Duration::ZERO),
        max_bytes: 1000,
    };
    (Arc::new(host), rx)
}

fn remote_offer(id: u8, mimes: &[&str]) -> RemoteOffer {
    RemoteOffer {
        id: OfferId([id; 16]),
        from: DeviceId::from_public_key(&[9; 32]),
        kinds: mimes
            .iter()
            .map(|mime| OfferedKind {
                mime: mime.to_string(),
                size: 10,
            })
            .collect(),
    }
}

// --------------------------------------------------------------- fixture

/// An in-process compositor with a started backend connected to it.
struct Fixture {
    // Declared first: the backend disconnects before the compositor goes.
    clipboard: WaylandClipboard,
    mock: Mock,
    host: Arc<TestHost>,
    changes: mpsc::Receiver<LocalChange>,
}

impl Fixture {
    fn start(proto: Proto) -> Self {
        Self::start_on(Mock::start(Config::only(proto)))
    }

    fn start_on(mock: Mock) -> Self {
        let clipboard =
            WaylandClipboard::with_socket(mock.socket()).expect("the mock compositor is supported");
        let (host, changes) = new_host();
        clipboard.start(host.clone()).expect("start");
        Fixture {
            clipboard,
            mock,
            host,
            changes,
        }
    }

    fn next_change(&self) -> LocalChange {
        self.changes
            .recv_timeout(Duration::from_secs(15))
            .expect("a local change should have been reported")
    }

    /// Nothing is reported for a while.
    fn assert_no_change(&self) {
        thread::sleep(Duration::from_millis(200));
        if let Ok(change) = self.changes.try_recv() {
            panic!("unexpected local change: {change:?}");
        }
    }

    /// Nothing was reported so far: the next report is a copy made now.
    fn assert_nothing_pending(&self) {
        self.mock.copy_text("sentinel");
        assert_eq!(
            self.next_change(),
            LocalChange::Content(vec![ClipboardItem::text("sentinel")])
        );
    }

    /// The selection as other applications see it, once it is one of ours.
    fn wait_for_own_selection(&self, expected_content_types: &[&str]) {
        let mut expected: Vec<String> = expected_content_types
            .iter()
            .map(|mime| mime.to_string())
            .collect();
        expected.push(MIME_OWN_SOURCE.to_string());
        self.mock.wait_for(
            "the backend's source to become the selection",
            move |mimes, by_client| by_client && mimes == Some(expected.as_slice()),
        );
    }
}

fn each_protocol(test: impl Fn(Proto)) {
    for proto in [Proto::Ext, Proto::Wlr] {
        println!("--- {proto:?}");
        test(proto);
    }
}

fn text_content(text: &str) -> LocalChange {
    LocalChange::Content(vec![ClipboardItem::text(text)])
}

// ------------------------------------------------------ system compositor

mod system {
    use wayland_client::globals::{Global, GlobalListContents, registry_queue_init};
    use wayland_client::protocol::wl_registry::{self, WlRegistry};
    use wayland_client::{Connection, Dispatch, QueueHandle};

    struct Probe;

    impl Dispatch<WlRegistry, GlobalListContents> for Probe {
        fn event(
            _: &mut Self,
            _: &WlRegistry,
            _: wl_registry::Event,
            _: &GlobalListContents,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
        }
    }

    /// The globals of the compositor from the environment, if there is one.
    pub fn globals() -> Option<Vec<Global>> {
        let conn = Connection::connect_to_env().ok()?;
        let (globals, _queue) = registry_queue_init::<Probe>(&conn).ok()?;
        let mut list = globals.contents().clone_list();
        list.sort_by_key(|global| global.name);
        Some(list)
    }
}

#[test]
fn system_compositor_is_judged_correctly() {
    let Some(globals) = system::globals() else {
        println!("no Wayland compositor is reachable (WAYLAND_DISPLAY); skipping");
        return;
    };
    println!("globals of the system compositor:");
    for global in &globals {
        println!("  {} v{}", global.interface, global.version);
    }
    let has = |interface: &str| globals.iter().any(|global| global.interface == interface);
    let data_control = has("ext_data_control_manager_v1") || has("zwlr_data_control_manager_v1");
    println!("data-control available: {data_control}");

    match WaylandClipboard::new() {
        Ok(clipboard) => {
            assert!(
                data_control && has("wl_seat"),
                "the backend accepted a compositor it cannot use"
            );
            assert_eq!(clipboard.name(), "wayland");
            // Deliberately nothing more: these tests do not touch the
            // clipboard of a real session.
        }
        Err(SetupError::Unsupported(reason)) => {
            println!("WaylandClipboard::new(): unsupported: {reason}");
            assert!(
                !(data_control && has("wl_seat")),
                "a usable compositor was rejected: {reason}"
            );
            if !data_control {
                assert!(reason.contains("ext-data-control-v1"), "{reason}");
                assert!(reason.contains("wlr-data-control-unstable-v1"), "{reason}");
                assert!(reason.contains("GNOME"), "{reason}");
            }
        }
        Err(other) => panic!("unexpected error: {other}"),
    }
}

// ----------------------------------------------------------- setup errors

#[test]
fn compositor_without_data_control_is_unsupported() {
    let mock = Mock::start(Config {
        protocols: vec![],
        seat: true,
    });
    let Err(err) = WaylandClipboard::with_socket(mock.socket()) else {
        panic!("a compositor without data-control was accepted");
    };
    let SetupError::Unsupported(reason) = &err else {
        panic!("expected Unsupported, got {err:?}");
    };
    assert!(reason.contains("ext-data-control-v1"), "{reason}");
    assert!(reason.contains("wlr-data-control-unstable-v1"), "{reason}");
    assert!(
        err.to_string()
            .starts_with("clipboard sharing is not supported here")
    );
}

#[test]
fn compositor_without_seat_is_unsupported() {
    let mock = Mock::start(Config {
        protocols: vec![Proto::Ext],
        seat: false,
    });
    match WaylandClipboard::with_socket(mock.socket()) {
        Err(SetupError::Unsupported(reason)) => assert!(reason.contains("seat"), "{reason}"),
        Err(other) => panic!("expected Unsupported, got {other:?}"),
        Ok(_) => panic!("a compositor without a seat was accepted"),
    }
}

#[test]
fn missing_compositor_is_unsupported() {
    let dir = tempfile::tempdir().unwrap();
    match WaylandClipboard::with_socket(dir.path().join("wayland-nowhere")) {
        Err(SetupError::Unsupported(reason)) => {
            assert!(reason.contains("wayland-nowhere"), "{reason}")
        }
        Err(other) => panic!("expected Unsupported, got {other:?}"),
        Ok(_) => panic!("connected to nothing"),
    }
}

#[test]
fn ext_data_control_is_preferred() {
    let fixture = Fixture::start_on(Mock::start(Config {
        protocols: vec![Proto::Wlr, Proto::Ext],
        seat: true,
    }));
    assert_eq!(fixture.mock.bound_managers(), [Proto::Ext]);
    fixture.mock.copy_text("works");
    assert_eq!(fixture.next_change(), text_content("works"));
}

// ------------------------------------------------------------ local copies

#[test]
fn copies_by_other_applications_are_reported() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        // An empty clipboard at start is not news.
        fixture.assert_no_change();

        fixture.mock.copy(vec![
            ("text/html", Serve::bytes(b"<b>hello</b>")),
            ("text/plain", Serve::bytes(b"hello (plain)")),
            (
                "text/plain;charset=utf-8",
                Serve::bytes("hello wörld".as_bytes()),
            ),
        ]);
        assert_eq!(fixture.next_change(), text_content("hello wörld"));
        assert_eq!(fixture.mock.take_received(), ["text/plain;charset=utf-8"]);

        fixture.mock.copy(vec![
            ("STRING", Serve::bytes(b"string")),
            ("text/plain", Serve::bytes(b"plain")),
            ("UTF8_STRING", Serve::bytes(b"utf8")),
        ]);
        assert_eq!(fixture.next_change(), text_content("utf8"));

        fixture.mock.copy(vec![
            ("image/png", Serve::bytes(PNG)),
            ("image/bmp", Serve::bytes(b"BM")),
            ("text/plain", Serve::bytes(b"caption")),
        ]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Content(vec![
                ClipboardItem::text("caption"),
                ClipboardItem::png(PNG.to_vec())
            ])
        );
        assert_eq!(
            fixture.mock.take_received(),
            ["UTF8_STRING", "text/plain", "image/png"]
        );

        fixture
            .mock
            .copy(vec![("text/html", Serve::bytes(b"<i>only html</i>"))]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::Unsupported)
        );
        assert!(fixture.mock.take_received().is_empty());

        // The host allows 1000 bytes.
        fixture
            .mock
            .copy(vec![("text/plain", Serve::Bytes(vec![b'x'; 1000]))]);
        assert!(matches!(fixture.next_change(), LocalChange::Content(_)));
        fixture
            .mock
            .copy(vec![("text/plain", Serve::Bytes(vec![b'x'; 1001]))]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::TooLarge)
        );
        fixture.mock.copy(vec![
            ("text/plain", Serve::Bytes(vec![b'x'; 600])),
            ("image/png", Serve::Bytes(vec![1; 401])),
        ]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::TooLarge)
        );
        // A megabyte from a source that does not stop by itself.
        fixture
            .mock
            .copy(vec![("text/plain", Serve::Bytes(vec![b'x'; 1 << 20]))]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::TooLarge)
        );

        fixture.mock.clear();
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::Empty)
        );
        fixture.assert_nothing_pending();
    });
}

#[test]
fn secret_copies_are_skipped_unread() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        fixture.mock.copy(vec![
            ("text/plain;charset=utf-8", Serve::bytes(b"hunter2")),
            ("text/plain", Serve::bytes(b"hunter2")),
            (HINT, Serve::bytes(b"secret")),
        ]);
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::Sensitive)
        );
        // Only the hint was read, never the password.
        assert_eq!(fixture.mock.take_received(), [HINT]);

        // The secret is not put back after an offer either.
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture
            .mock
            .wait_for("the selection to be cleared", |mimes, _| mimes.is_none());
        assert!(fixture.mock.take_received().is_empty());

        // A hint with another value is no reason to skip.
        fixture.mock.copy(vec![
            ("text/plain", Serve::bytes(b"not a password")),
            (HINT, Serve::bytes(b"public")),
        ]);
        assert_eq!(fixture.next_change(), text_content("not a password"));
        assert_eq!(fixture.mock.take_received(), [HINT, "text/plain"]);
    });
}

#[test]
fn content_present_at_start_is_remembered_but_not_reported() {
    each_protocol(|proto| {
        let mock = Mock::start(Config::only(proto));
        mock.copy_text("copied before FreeDrop started");
        let fixture = Fixture::start_on(mock);
        fixture.assert_no_change();
        // It was read, though, so that it can be restored.
        assert_eq!(fixture.mock.take_received(), ["text/plain;charset=utf-8"]);

        let offer = remote_offer(1, &[MIME_PNG]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&["image/png"]);
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        assert_eq!(
            fixture.mock.paste("UTF8_STRING").unwrap(),
            b"copied before FreeDrop started"
        );
        assert!(fixture.host.fetched().is_empty());
        fixture.assert_nothing_pending();
    });
}

// ------------------------------------------------------------------ offers

#[test]
fn offers_are_served_lazily_and_withdrawn() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        fixture.mock.copy(vec![
            ("text/plain;charset=utf-8", Serve::bytes(b"local text")),
            ("image/png", Serve::bytes(b"local image")),
        ]);
        assert!(matches!(fixture.next_change(), LocalChange::Content(items) if items.len() == 2));

        // An offer changes what can be pasted without fetching anything
        // and without being mistaken for a local copy.
        let offer = remote_offer(1, &[MIME_TEXT, MIME_PNG, "application/x-unknown"]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        let mut both: Vec<&str> = TEXT_TARGETS.to_vec();
        both.push("image/png");
        fixture.wait_for_own_selection(&both);
        fixture.assert_no_change();
        assert!(fixture.host.fetched().is_empty(), "offering must not fetch");

        // Pasting fetches - once per type, whatever target is asked for.
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"text from afar");
        assert_eq!(fixture.host.fetched(), [(offer.id, MIME_TEXT.to_string())]);
        for target in TEXT_TARGETS {
            assert_eq!(
                fixture.mock.paste(target).unwrap(),
                b"text from afar",
                "{target}"
            );
        }
        assert_eq!(fixture.host.fetched().len(), 1);
        assert_eq!(fixture.mock.paste("image/png").unwrap(), PNG);
        assert_eq!(fixture.mock.paste("image/png").unwrap(), PNG);
        assert_eq!(
            fixture.host.fetched(),
            [
                (offer.id, MIME_TEXT.to_string()),
                (offer.id, MIME_PNG.to_string())
            ]
        );
        // The marker type carries no data.
        assert_eq!(fixture.mock.paste(MIME_OWN_SOURCE).unwrap(), b"");

        // Withdrawing some other offer changes nothing.
        fixture.clipboard.withdraw(&OfferId([0xee; 16])).unwrap();
        fixture.assert_no_change();
        fixture.wait_for_own_selection(&both);
        assert_eq!(fixture.mock.selections_set(), 1);

        // Withdrawing this one puts the local content back, served from
        // memory.
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture
            .mock
            .wait_until("the second selection", |c| c.selections_set == 2);
        fixture.wait_for_own_selection(&both);
        assert_eq!(
            fixture.mock.paste("text/plain;charset=utf-8").unwrap(),
            b"local text"
        );
        assert_eq!(fixture.mock.paste("STRING").unwrap(), b"local text");
        assert_eq!(fixture.mock.paste("image/png").unwrap(), b"local image");
        assert_eq!(
            fixture.host.fetched().len(),
            2,
            "restored content must not fetch"
        );
        fixture.assert_no_change();

        // The offer is gone; withdrawing it again does nothing.
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture.assert_no_change();
        assert_eq!(fixture.mock.selections_set(), 2);

        // A second offer after a restore, withdrawn again: still the same
        // local content.
        let second = remote_offer(2, &[MIME_TEXT]);
        fixture.clipboard.offer(second.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        fixture.clipboard.withdraw(&second.id).unwrap();
        fixture.wait_for_own_selection(&both);
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"local text");

        // All of this without a single report to the host.
        fixture.assert_nothing_pending();

        // Nothing usable in an offer is an error, and changes nothing.
        let useless = remote_offer(3, &["text/html"]);
        assert!(matches!(
            fixture.clipboard.offer(useless),
            Err(Error::InvalidInput(_))
        ));
    });
}

#[test]
fn withdrawing_without_local_content_clears_the_clipboard() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture
            .mock
            .wait_for("the selection to be cleared", |mimes, _| mimes.is_none());
        // Our own clearing is not a local change ...
        fixture.assert_no_change();
        // ... but somebody else's still is, afterwards.
        fixture.mock.copy_text("fresh");
        assert_eq!(fixture.next_change(), text_content("fresh"));
        fixture.mock.clear();
        assert_eq!(
            fixture.next_change(),
            LocalChange::Skipped(SkipReason::Empty)
        );
    });
}

#[test]
fn a_local_copy_ends_an_offer() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);

        // The user copies something else: that is a genuine local copy.
        fixture.mock.copy_text("mine");
        assert_eq!(fixture.next_change(), text_content("mine"));

        // The late withdrawal must leave it alone.
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture.assert_no_change();
        fixture
            .mock
            .wait_for("the user's copy to stay", |mimes, by_client| {
                !by_client && mimes == Some(&["text/plain;charset=utf-8".to_string()][..])
            });
        assert_eq!(fixture.mock.selections_set(), 1);
        assert!(fixture.host.fetched().is_empty());
    });
}

#[test]
fn failed_fetches_give_an_empty_paste() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        fixture.host.remote.lock().unwrap().clear();
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"");
        // A failure is not cached: the next paste tries again.
        fixture
            .host
            .remote
            .lock()
            .unwrap()
            .insert(MIME_TEXT.to_string(), b"now it works".to_vec());
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"now it works");
        assert_eq!(fixture.host.fetched().len(), 2);
    });
}

// ------------------------------------------------------------- robustness

#[test]
fn slow_fetches_do_not_stall_the_backend() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        *fixture.host.fetch_delay.lock().unwrap() = Duration::from_millis(1500);
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);

        // Two applications paste at once; the other device takes its time.
        let pending = [
            fixture.mock.begin_paste("text/plain"),
            fixture.mock.begin_paste("UTF8_STRING"),
        ];
        let started = Instant::now();
        while fixture.host.fetched().is_empty() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "the paste never led to a fetch"
            );
            thread::sleep(Duration::from_millis(5));
        }

        // Meanwhile the backend keeps working: commands ...
        let started = Instant::now();
        let second = remote_offer(2, &[MIME_PNG]);
        fixture.clipboard.offer(second.clone()).unwrap();
        fixture.wait_for_own_selection(&["image/png"]);
        // ... and events.
        fixture.mock.copy_text("typed while waiting");
        assert_eq!(fixture.next_change(), text_content("typed while waiting"));
        assert!(
            started.elapsed() < Duration::from_millis(1000),
            "the backend was blocked by a fetch ({:?})",
            started.elapsed()
        );

        // The pastes still complete, with one fetch between them.
        for paste in pending {
            assert_eq!(paste.unwrap().finish(), b"text from afar");
        }
        assert_eq!(fixture.host.fetched(), [(offer.id, MIME_TEXT.to_string())]);
    });
}

#[test]
fn a_stuck_source_does_not_stall_the_backend() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        // An application that announces text and never delivers it.
        fixture.mock.copy(vec![("text/plain", Serve::Stuck)]);
        fixture
            .mock
            .wait_until("the backend to ask for the text", |c| {
                !c.received.is_empty()
            });

        let started = Instant::now();
        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"text from afar");
        fixture.mock.copy_text("next copy");
        assert_eq!(fixture.next_change(), text_content("next copy"));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "the backend waited for the stuck source ({:?})",
            started.elapsed()
        );
        fixture.assert_no_change();
    });
}

#[test]
fn a_stuck_source_is_given_up_on() {
    let fixture = Fixture::start(Proto::Ext);
    let started = Instant::now();
    fixture.mock.copy(vec![
        ("text/plain", Serve::Stuck),
        ("image/png", Serve::bytes(b"the image arrives")),
    ]);
    // The text times out (5 s), the image is still delivered.
    assert_eq!(
        fixture.next_change(),
        LocalChange::Content(vec![ClipboardItem::png(b"the image arrives".to_vec())])
    );
    let elapsed = started.elapsed();
    assert!(
        elapsed > Duration::from_secs(4) && elapsed < Duration::from_secs(10),
        "{elapsed:?}"
    );

    // Nothing readable at all is reported as unusable, not left hanging.
    fixture.mock.copy(vec![("text/plain", Serve::Stuck)]);
    assert_eq!(
        fixture.next_change(),
        LocalChange::Skipped(SkipReason::Unsupported)
    );
}

// --------------------------------------------------------------- lifecycle

#[test]
fn stop_releases_the_clipboard_and_start_works_again() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        assert_eq!(fixture.clipboard.name(), "wayland");
        let (host, _changes) = new_host();
        assert!(matches!(
            fixture.clipboard.start(host),
            Err(Error::InvalidState(_))
        ));

        let offer = remote_offer(1, &[MIME_TEXT]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);

        let started = Instant::now();
        fixture.clipboard.stop();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop took {:?}",
            started.elapsed()
        );
        // Our source is gone, and so is everything else we created.
        fixture
            .mock
            .wait_for("the selection to be released", |mimes, _| mimes.is_none());
        fixture
            .mock
            .wait_until("the objects to be destroyed", |c| c.live_objects() == 0);
        fixture.assert_no_change();
        assert!(matches!(
            fixture.clipboard.offer(offer.clone()),
            Err(Error::InvalidState(_))
        ));
        assert!(matches!(
            fixture.clipboard.withdraw(&offer.id),
            Err(Error::InvalidState(_))
        ));
        fixture.clipboard.stop();

        // Copies made while stopped are not reported later ...
        fixture.mock.copy_text("while stopped");
        let (host, changes) = new_host();
        fixture.clipboard.start(host.clone()).unwrap();
        thread::sleep(Duration::from_millis(200));
        assert!(changes.try_recv().is_err());
        assert!(fixture.changes.try_recv().is_err());
        // ... and the restarted backend works like a new one.
        fixture.mock.copy_text("after restart");
        assert_eq!(
            changes.recv_timeout(Duration::from_secs(15)).unwrap(),
            text_content("after restart")
        );
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        assert_eq!(fixture.mock.paste("TEXT").unwrap(), b"text from afar");
        assert_eq!(host.fetched().len(), 1);
    });
}

#[test]
fn dropping_the_backend_stops_it() {
    let mock = Mock::start(Config::only(Proto::Ext));
    {
        let clipboard = WaylandClipboard::with_socket(mock.socket()).unwrap();
        let (host, _changes) = new_host();
        clipboard.start(host).unwrap();
        clipboard.offer(remote_offer(1, &[MIME_TEXT])).unwrap();
        mock.wait_for("the offer", |mimes, by_client| by_client && mimes.is_some());
    }
    mock.wait_for("the selection to be released", |mimes, _| mimes.is_none());
    mock.wait_until("the client to disconnect", |c| c.live_objects() == 0);
}

#[test]
fn a_vanishing_compositor_is_survived() {
    let fixture = Fixture::start(Proto::Ext);
    fixture.mock.copy_text("still there");
    assert_eq!(fixture.next_change(), text_content("still there"));
    fixture.mock.shut_down();
    // The backend notices, reports errors instead of hanging, and stops.
    let started = Instant::now();
    loop {
        match fixture.clipboard.offer(remote_offer(1, &[MIME_TEXT])) {
            Err(_) => break,
            Ok(()) => {
                assert!(
                    started.elapsed() < Duration::from_secs(5),
                    "offers still succeed"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
    fixture.clipboard.stop();
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn the_primary_selection_is_left_alone() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        fixture.mock.copy_text("clipboard");
        assert_eq!(fixture.next_change(), text_content("clipboard"));
        assert_eq!(fixture.mock.take_received(), ["text/plain;charset=utf-8"]);
        // Offers are destroyed once they have been read ...
        fixture
            .mock
            .wait_until("the selection's offer to be destroyed", |c| {
                c.live_offers() == 0
            });

        // ... and those of the primary selection without being read.
        fixture
            .mock
            .select_primary(&["text/plain;charset=utf-8", "UTF8_STRING"]);
        fixture
            .mock
            .wait_until("the primary selection's offer to be destroyed", |c| {
                c.primary_offers == 1 && c.live_offers() == 0
            });
        fixture.assert_no_change();
        assert!(fixture.mock.take_received().is_empty());

        // The clipboard itself is untouched by all that.
        let offer = remote_offer(1, &[MIME_PNG]);
        fixture.clipboard.offer(offer.clone()).unwrap();
        fixture.wait_for_own_selection(&["image/png"]);
        fixture.clipboard.withdraw(&offer.id).unwrap();
        fixture.wait_for_own_selection(&TEXT_TARGETS);
        assert_eq!(fixture.mock.paste("text/plain").unwrap(), b"clipboard");
        fixture.assert_nothing_pending();
    });
}

#[test]
fn a_removed_seat_turns_into_errors() {
    each_protocol(|proto| {
        let fixture = Fixture::start(proto);
        fixture.mock.finish_devices();
        let started = Instant::now();
        loop {
            match fixture.clipboard.offer(remote_offer(1, &[MIME_TEXT])) {
                Err(Error::InvalidState(_)) => break,
                Err(other) => panic!("unexpected error: {other}"),
                // The `finished` event may not have arrived yet.
                Ok(()) => {
                    assert!(
                        started.elapsed() < Duration::from_secs(5),
                        "offers still succeed"
                    );
                    thread::sleep(Duration::from_millis(20));
                }
            }
        }
        fixture.clipboard.stop();
        fixture
            .mock
            .wait_until("the objects to be destroyed", |c| c.live_objects() == 0);
    });
}

// ------------------------------------------------------- mock compositor

/// A minimal Wayland compositor: `wl_seat` plus `ext-data-control-v1` and/or
/// `wlr-data-control-unstable-v1` (the two have identical requests and
/// events, so one implementation serves both), written against
/// `wayland-backend`'s server side. Selections made through the test API
/// stand for copies in other applications.
mod compositor {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::io::{PipeReader, Read, Write};
    use std::os::fd::{AsRawFd, OwnedFd, RawFd};
    use std::os::unix::net::UnixListener;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, mpsc};
    use std::thread;
    use std::time::{Duration, Instant};

    use wayland_backend::protocol::{Argument, Interface, Message};
    use wayland_backend::server::{
        Backend, ClientId, GlobalHandler, GlobalId, Handle, ObjectData, ObjectId,
    };
    use wayland_client::Proxy;
    use wayland_client::protocol::wl_seat::WlSeat;
    use wayland_protocols::ext::data_control::v1::client as ext;
    use wayland_protocols_wlr::data_control::v1::client as wlr;

    const WAIT: Duration = Duration::from_secs(15);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Proto {
        Ext,
        Wlr,
    }

    struct Interfaces {
        manager: &'static Interface,
        offer: &'static Interface,
        version: u32,
    }

    impl Proto {
        fn interfaces(self) -> Interfaces {
            match self {
                Proto::Ext => Interfaces {
                    manager: ext::ext_data_control_manager_v1::ExtDataControlManagerV1::interface(),
                    offer: ext::ext_data_control_offer_v1::ExtDataControlOfferV1::interface(),
                    version: 1,
                },
                Proto::Wlr => Interfaces {
                    manager: wlr::zwlr_data_control_manager_v1::ZwlrDataControlManagerV1::interface(
                    ),
                    offer: wlr::zwlr_data_control_offer_v1::ZwlrDataControlOfferV1::interface(),
                    version: 2,
                },
            }
        }
    }

    // Opcodes, the same in both protocols.
    const MANAGER_CREATE_DATA_SOURCE: u16 = 0;
    const MANAGER_GET_DATA_DEVICE: u16 = 1;
    const DEVICE_SET_SELECTION: u16 = 0;
    const DEVICE_EVT_DATA_OFFER: u16 = 0;
    const DEVICE_EVT_SELECTION: u16 = 1;
    const DEVICE_EVT_FINISHED: u16 = 2;
    const DEVICE_EVT_PRIMARY_SELECTION: u16 = 3;
    const SOURCE_OFFER: u16 = 0;
    const SOURCE_EVT_SEND: u16 = 0;
    const SOURCE_EVT_CANCELLED: u16 = 1;
    const OFFER_RECEIVE: u16 = 0;
    const OFFER_EVT_OFFER: u16 = 0;

    /// Serial of offers for the primary selection, which nobody should read.
    const PRIMARY: u64 = u64::MAX;

    /// How a simulated application answers a request for one of its types.
    #[derive(Clone)]
    pub enum Serve {
        Bytes(Vec<u8>),
        /// Keeps the pipe open and never writes.
        Stuck,
    }

    impl Serve {
        pub fn bytes(data: &[u8]) -> Self {
            Serve::Bytes(data.to_vec())
        }
    }

    enum Selection {
        None,
        /// A data source of a connected client (the backend under test).
        Client(ObjectId),
        /// A copy made by a simulated application.
        Simulated(Vec<(String, Serve)>),
    }

    pub struct Compositor {
        devices: Vec<(ObjectId, Proto)>,
        /// Live data sources and the types they offer.
        sources: HashMap<ObjectId, Vec<String>>,
        live_offers: usize,
        selection: Selection,
        /// Identifies the current selection; offers of older ones are dead.
        serial: u64,
        /// Types requested from simulated applications, in order.
        pub received: Vec<String>,
        /// `set_selection` requests made by clients.
        pub selections_set: u32,
        /// Offers sent for the primary selection.
        pub primary_offers: u32,
        bound_managers: Vec<Proto>,
        stuck: Vec<OwnedFd>,
        /// Our copies of descriptors that were sent to a client.
        sent: Vec<OwnedFd>,
        quit: bool,
    }

    fn text(value: &str) -> Argument<ObjectId, RawFd> {
        Argument::Str(Some(Box::new(CString::new(value).unwrap())))
    }

    fn send(
        handle: &Handle,
        sender: &ObjectId,
        opcode: u16,
        args: impl IntoIterator<Item = Argument<ObjectId, RawFd>>,
    ) {
        // Fails if the object died in the meantime, which is fine.
        let _ = handle.send_event(Message {
            sender_id: sender.clone(),
            opcode,
            args: args.into_iter().collect(),
        });
    }

    impl Compositor {
        /// Client objects that should not outlive a stopped backend.
        pub fn live_objects(&self) -> usize {
            self.devices.len() + self.sources.len() + self.live_offers
        }

        pub fn live_offers(&self) -> usize {
            self.live_offers
        }

        fn mimes(&self) -> Option<Vec<String>> {
            match &self.selection {
                Selection::None => None,
                Selection::Client(source) => {
                    Some(self.sources.get(source).cloned().unwrap_or_default())
                }
                Selection::Simulated(items) => {
                    Some(items.iter().map(|(mime, _)| mime.clone()).collect())
                }
            }
        }

        fn set_selection(&mut self, handle: &Handle, selection: Selection) {
            if let Selection::Client(previous) = &self.selection {
                send(handle, previous, SOURCE_EVT_CANCELLED, []);
            }
            self.selection = selection;
            self.serial += 1;
            for (device, proto) in self.devices.clone() {
                self.announce(handle, &device, proto);
            }
        }

        /// Tell one data device what the selection is.
        fn announce(&mut self, handle: &Handle, device: &ObjectId, proto: Proto) {
            let offer = match self.mimes() {
                Some(mimes) => self.introduce_offer(handle, device, proto, self.serial, &mimes),
                None => Some(ObjectId::null()),
            };
            if let Some(offer) = offer {
                send(
                    handle,
                    device,
                    DEVICE_EVT_SELECTION,
                    [Argument::Object(offer)],
                );
            }
        }

        /// A simulated application selects text: every data device gets an
        /// offer for the primary selection.
        fn announce_primary(&mut self, handle: &Handle, mimes: &[String]) {
            for (device, proto) in self.devices.clone() {
                if let Some(offer) = self.introduce_offer(handle, &device, proto, PRIMARY, mimes) {
                    send(
                        handle,
                        &device,
                        DEVICE_EVT_PRIMARY_SELECTION,
                        [Argument::Object(offer)],
                    );
                    self.primary_offers += 1;
                }
            }
        }

        /// The `data_offer` event and the offer's types.
        fn introduce_offer(
            &mut self,
            handle: &Handle,
            device: &ObjectId,
            proto: Proto,
            serial: u64,
            mimes: &[String],
        ) -> Option<ObjectId> {
            let client = handle.get_client(device.clone()).ok()?;
            let interfaces = proto.interfaces();
            let data = Arc::new(Object::Offer { serial });
            let offer = handle
                .create_object::<Compositor>(client, interfaces.offer, interfaces.version, data)
                .ok()?;
            self.live_offers += 1;
            send(
                handle,
                device,
                DEVICE_EVT_DATA_OFFER,
                [Argument::NewId(offer.clone())],
            );
            for mime in mimes {
                send(handle, &offer, OFFER_EVT_OFFER, [text(mime)]);
            }
            Some(offer)
        }

        /// A client asks the selection for one type.
        fn receive(&mut self, handle: &Handle, serial: u64, mime: String, fd: OwnedFd) {
            if serial == PRIMARY {
                self.received.push(format!("primary selection: {mime}"));
                return;
            }
            if serial != self.serial {
                return;
            }
            match &self.selection {
                Selection::None => {}
                Selection::Client(source) => {
                    send(
                        handle,
                        source,
                        SOURCE_EVT_SEND,
                        [text(&mime), Argument::Fd(fd.as_raw_fd())],
                    );
                    self.sent.push(fd);
                }
                Selection::Simulated(items) => {
                    let serve = items
                        .iter()
                        .find(|(known, _)| *known == mime)
                        .map(|(_, serve)| serve.clone());
                    self.received.push(mime);
                    match serve {
                        Some(Serve::Bytes(data)) => {
                            thread::spawn(move || {
                                // The reader may stop early (size limit).
                                let _ = std::fs::File::from(fd).write_all(&data);
                            });
                        }
                        Some(Serve::Stuck) => self.stuck.push(fd),
                        None => {}
                    }
                }
            }
        }
    }

    /// Server side of every object the mock implements.
    enum Object {
        Seat,
        Manager(Proto),
        Device,
        Source,
        Offer { serial: u64 },
    }

    impl ObjectData<Compositor> for Object {
        fn request(
            self: Arc<Self>,
            handle: &Handle,
            state: &mut Compositor,
            _client: ClientId,
            msg: Message<ObjectId, OwnedFd>,
        ) -> Option<Arc<dyn ObjectData<Compositor>>> {
            let opcode = msg.opcode;
            let mut args = msg.args.into_iter();
            match (&*self, opcode) {
                (Object::Manager(_), MANAGER_CREATE_DATA_SOURCE) => {
                    let Some(Argument::NewId(source)) = args.next() else {
                        panic!("bad create_data_source")
                    };
                    state.sources.insert(source, Vec::new());
                    Some(Arc::new(Object::Source))
                }
                (Object::Manager(proto), MANAGER_GET_DATA_DEVICE) => {
                    let Some(Argument::NewId(device)) = args.next() else {
                        panic!("bad get_data_device")
                    };
                    state.devices.push((device.clone(), *proto));
                    // "The first selection event is sent upon binding."
                    state.announce(handle, &device, *proto);
                    Some(Arc::new(Object::Device))
                }
                (Object::Device, DEVICE_SET_SELECTION) => {
                    let Some(Argument::Object(source)) = args.next() else {
                        panic!("bad set_selection")
                    };
                    state.selections_set += 1;
                    let selection = if source.is_null() {
                        Selection::None
                    } else {
                        Selection::Client(source)
                    };
                    state.set_selection(handle, selection);
                    None
                }
                (Object::Source, SOURCE_OFFER) => {
                    let Some(Argument::Str(Some(mime))) = args.next() else {
                        panic!("bad offer")
                    };
                    if let Some(mimes) = state.sources.get_mut(&msg.sender_id) {
                        mimes.push(mime.to_string_lossy().into_owned());
                    }
                    None
                }
                (Object::Offer { serial }, OFFER_RECEIVE) => {
                    let Some(Argument::Str(Some(mime))) = args.next() else {
                        panic!("bad receive")
                    };
                    let Some(Argument::Fd(fd)) = args.next() else {
                        panic!("receive without fd")
                    };
                    state.receive(handle, *serial, mime.to_string_lossy().into_owned(), fd);
                    None
                }
                // Destructors (handled in `destroyed`), the primary
                // selection and the seat's requests.
                _ => None,
            }
        }

        fn destroyed(
            self: Arc<Self>,
            handle: &Handle,
            state: &mut Compositor,
            _client: ClientId,
            id: ObjectId,
        ) {
            match &*self {
                Object::Device => state.devices.retain(|(device, _)| *device != id),
                Object::Source => {
                    state.sources.remove(&id);
                    if matches!(&state.selection, Selection::Client(source) if *source == id) {
                        state.set_selection(handle, Selection::None);
                    }
                }
                Object::Offer { .. } => state.live_offers -= 1,
                Object::Seat | Object::Manager(_) => {}
            }
        }
    }

    enum Global {
        Seat,
        Manager(Proto),
    }

    impl GlobalHandler<Compositor> for Global {
        fn bind(
            self: Arc<Self>,
            _handle: &Handle,
            state: &mut Compositor,
            _client: ClientId,
            _global: GlobalId,
            _object: ObjectId,
        ) -> Arc<dyn ObjectData<Compositor>> {
            match &*self {
                Global::Seat => Arc::new(Object::Seat),
                Global::Manager(proto) => {
                    state.bound_managers.push(*proto);
                    Arc::new(Object::Manager(*proto))
                }
            }
        }
    }

    type Control = Box<dyn FnOnce(&mut Compositor, &Handle) + Send>;

    /// What the mock compositor advertises.
    pub struct Config {
        pub protocols: Vec<Proto>,
        pub seat: bool,
    }

    impl Config {
        pub fn only(proto: Proto) -> Self {
            Config {
                protocols: vec![proto],
                seat: true,
            }
        }
    }

    fn run(listener: UnixListener, config: Config, control: mpsc::Receiver<Control>) {
        let mut backend = Backend::<Compositor>::new().expect("server backend");
        let mut handle = backend.handle();
        if config.seat {
            handle.create_global::<Compositor>(WlSeat::interface(), 1, Arc::new(Global::Seat));
        }
        for proto in config.protocols {
            let interfaces = proto.interfaces();
            handle.create_global::<Compositor>(
                interfaces.manager,
                interfaces.version,
                Arc::new(Global::Manager(proto)),
            );
        }
        listener.set_nonblocking(true).unwrap();
        let mut state = Compositor {
            devices: Vec::new(),
            sources: HashMap::new(),
            live_offers: 0,
            selection: Selection::None,
            serial: 0,
            received: Vec::new(),
            selections_set: 0,
            primary_offers: 0,
            bound_managers: Vec::new(),
            stuck: Vec::new(),
            sent: Vec::new(),
            quit: false,
        };
        loop {
            if let Ok((stream, _)) = listener.accept() {
                handle
                    .insert_client(stream, Arc::new(()))
                    .expect("new client");
            }
            loop {
                match control.try_recv() {
                    Ok(action) => action(&mut state, &handle),
                    Err(mpsc::TryRecvError::Empty) => break,
                    // The test is over; dropping the backend disconnects
                    // every client.
                    Err(mpsc::TryRecvError::Disconnected) => return,
                }
            }
            if state.quit {
                return;
            }
            let _ = backend.dispatch_all_clients(&mut state);
            let _ = backend.flush(None);
            // Flushed descriptors were duplicated into the socket.
            state.sent.clear();
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// A paste that was requested from the backend's source.
    pub struct Paste(mpsc::Receiver<Vec<u8>>);

    impl Paste {
        fn new(mut reader: PipeReader) -> Self {
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let mut data = Vec::new();
                let _ = reader.read_to_end(&mut data);
                let _ = tx.send(data);
            });
            Paste(rx)
        }

        /// Everything the source wrote until it closed the pipe.
        pub fn finish(self) -> Vec<u8> {
            self.0
                .recv_timeout(WAIT)
                .expect("the paste was never answered")
        }
    }

    /// Handle to a compositor running on its own thread.
    pub struct Mock {
        socket: PathBuf,
        control: Option<mpsc::Sender<Control>>,
        thread: Option<thread::JoinHandle<()>>,
        _dir: tempfile::TempDir,
    }

    impl Mock {
        pub fn start(config: Config) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let socket = dir.path().join("wayland-test");
            let listener = UnixListener::bind(&socket).unwrap();
            let (control, actions) = mpsc::channel();
            let thread = thread::Builder::new()
                .name("mock-compositor".into())
                .spawn(move || run(listener, config, actions))
                .unwrap();
            Mock {
                socket,
                control: Some(control),
                thread: Some(thread),
                _dir: dir,
            }
        }

        pub fn socket(&self) -> &Path {
            &self.socket
        }

        /// Stop the compositor, disconnecting its clients.
        pub fn shut_down(&self) {
            self.with(|state, _| state.quit = true);
            let started = Instant::now();
            while !self.thread.as_ref().unwrap().is_finished() {
                assert!(started.elapsed() < WAIT);
                thread::sleep(Duration::from_millis(5));
            }
        }

        /// Run `action` on the compositor thread.
        fn with<R: Send + 'static>(
            &self,
            action: impl FnOnce(&mut Compositor, &Handle) -> R + Send + 'static,
        ) -> R {
            let (tx, rx) = mpsc::channel();
            self.control
                .as_ref()
                .unwrap()
                .send(Box::new(move |state, handle| {
                    let _ = tx.send(action(state, handle));
                }))
                .expect("the compositor is gone");
            rx.recv_timeout(WAIT)
                .expect("the compositor does not answer")
        }

        /// Wait for the compositor's state to satisfy `condition`.
        pub fn wait_until(
            &self,
            what: &str,
            condition: impl Fn(&Compositor) -> bool + Send + Sync + 'static,
        ) {
            let condition = Arc::new(condition);
            let started = Instant::now();
            loop {
                let check = condition.clone();
                if self.with(move |state, _| check(state)) {
                    return;
                }
                assert!(started.elapsed() < WAIT, "timed out waiting for {what}");
                thread::sleep(Duration::from_millis(2));
            }
        }

        /// Wait for the selection to satisfy `condition(types, set by a
        /// client)`; `types` is `None` while there is no selection.
        pub fn wait_for(
            &self,
            what: &str,
            condition: impl Fn(Option<&[String]>, bool) -> bool + Send + Sync + 'static,
        ) {
            self.wait_until(what, move |state| {
                let by_client = matches!(state.selection, Selection::Client(_));
                condition(state.mimes().as_deref(), by_client)
            });
        }

        /// A simulated application copies something.
        pub fn copy(&self, items: Vec<(&str, Serve)>) {
            let items: Vec<(String, Serve)> = items
                .into_iter()
                .map(|(mime, serve)| (mime.to_string(), serve))
                .collect();
            self.with(move |state, handle| {
                state.set_selection(handle, Selection::Simulated(items))
            });
        }

        pub fn copy_text(&self, text: &str) {
            self.copy(vec![(
                "text/plain;charset=utf-8",
                Serve::bytes(text.as_bytes()),
            )]);
        }

        /// A simulated application clears the clipboard.
        pub fn clear(&self) {
            self.with(|state, handle| state.set_selection(handle, Selection::None));
        }

        /// A simulated application selects text with the mouse.
        pub fn select_primary(&self, mimes: &[&str]) {
            let mimes: Vec<String> = mimes.iter().map(|mime| mime.to_string()).collect();
            self.with(move |state, handle| state.announce_primary(handle, &mimes));
        }

        /// The seat goes away: every data device is declared finished.
        pub fn finish_devices(&self) {
            self.with(|state, handle| {
                for (device, _) in &state.devices {
                    send(handle, device, DEVICE_EVT_FINISHED, []);
                }
            });
        }

        /// The types requested from simulated applications since last asked.
        pub fn take_received(&self) -> Vec<String> {
            self.with(|state, _| std::mem::take(&mut state.received))
        }

        pub fn selections_set(&self) -> u32 {
            self.with(|state, _| state.selections_set)
        }

        pub fn bound_managers(&self) -> Vec<Proto> {
            self.with(|state, _| state.bound_managers.clone())
        }

        /// A simulated application starts pasting `mime` from the client
        /// source that is the selection. `None` if there is no such source
        /// or it does not offer the type.
        pub fn begin_paste(&self, mime: &str) -> Option<Paste> {
            let mime = mime.to_string();
            let reader = self.with(move |state, handle| {
                let Selection::Client(source) = &state.selection else {
                    return None;
                };
                if !state.sources.get(source)?.contains(&mime) {
                    return None;
                }
                let (reader, writer) = std::io::pipe().unwrap();
                send(
                    handle,
                    source,
                    SOURCE_EVT_SEND,
                    [text(&mime), Argument::Fd(writer.as_raw_fd())],
                );
                state.sent.push(writer.into());
                Some(reader)
            })?;
            Some(Paste::new(reader))
        }

        /// Paste and wait for the data.
        pub fn paste(&self, mime: &str) -> Option<Vec<u8>> {
            Some(self.begin_paste(mime)?.finish())
        }
    }

    impl Drop for Mock {
        fn drop(&mut self) {
            drop(self.control.take());
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }
}
