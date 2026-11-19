//! Windows backend against the real system clipboard.
//!
//! These tests overwrite whatever the user has copied, so they only run on
//! request: `cargo test -p freedrop-clipboard --test windows -- --ignored`.
#![cfg(windows)]

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use freedrop_clipboard::WindowsClipboard;
use freedrop_clipboard::windows::testing;
use freedrop_core::clipboard::{
    ClipboardBackend, ClipboardHost, ClipboardItem, LocalChange, MIME_PNG, MIME_TEXT, OfferId,
    OfferedKind, RemoteOffer, SkipReason,
};
use freedrop_core::{DeviceId, Result};

struct Host {
    changes: Mutex<Vec<LocalChange>>,
    fetches: AtomicUsize,
    remote: HashMap<&'static str, Vec<u8>>,
}

impl ClipboardHost for Host {
    fn local_change(&self, change: LocalChange) {
        self.changes.lock().unwrap().push(change);
    }

    fn fetch(&self, _offer: &OfferId, mime: &str) -> Result<Vec<u8>> {
        self.fetches.fetch_add(1, Ordering::SeqCst);
        // Pretend the other device needs a moment.
        std::thread::sleep(Duration::from_millis(150));
        self.remote
            .get(mime)
            .cloned()
            .ok_or_else(|| freedrop_core::Error::InvalidState("not offered".into()))
    }

    fn max_bytes(&self) -> u64 {
        8 * 1024 * 1024
    }
}

impl Host {
    fn fetches(&self) -> usize {
        self.fetches.load(Ordering::SeqCst)
    }

    fn take_changes(&self) -> Vec<LocalChange> {
        std::mem::take(&mut self.changes.lock().unwrap())
    }

    fn next_change(&self) -> LocalChange {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(change) = self.changes.lock().unwrap().pop() {
                return change;
            }
            assert!(
                Instant::now() < deadline,
                "no clipboard change was reported"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

fn sample_png() -> Vec<u8> {
    let picture = image::RgbaImage::from_fn(64, 48, |x, y| {
        image::Rgba([(x * 4) as u8, (y * 5) as u8, ((x + y) * 2) as u8, 255])
    });
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(picture)
        .write_to(&mut Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    png
}

fn pixels(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoded = image::load_from_memory(png).unwrap().to_rgba8();
    (decoded.width(), decoded.height(), decoded.into_raw())
}

#[test]
#[ignore = "uses and overwrites the real system clipboard"]
fn delayed_rendering_against_the_real_clipboard() {
    let previous = testing::paste_text();
    let png = sample_png();
    let host = Arc::new(Host {
        changes: Mutex::new(Vec::new()),
        fetches: AtomicUsize::new(0),
        remote: HashMap::from([
            (MIME_TEXT, "remote text\nsecond line ✓".as_bytes().to_vec()),
            (MIME_PNG, png.clone()),
        ]),
    });
    let backend = WindowsClipboard::new().unwrap();
    backend.start(host.clone()).unwrap();
    assert!(
        backend.start(host.clone()).is_err(),
        "starting twice must fail"
    );

    // 1. Another application copies text: reported once, in canonical form.
    assert!(testing::copy_text("freedrop test: local\nline two", false));
    assert_eq!(
        host.next_change(),
        LocalChange::Content(vec![ClipboardItem::text("freedrop test: local\nline two")])
    );

    // 2. A remote offer is on the clipboard, but nothing was fetched and
    //    nothing was reported as a local copy.
    let offer = RemoteOffer {
        id: OfferId([7; 16]),
        from: DeviceId::from_public_key(&[1; 32]),
        kinds: vec![
            OfferedKind {
                mime: MIME_TEXT.into(),
                size: 26,
            },
            OfferedKind {
                mime: MIME_PNG.into(),
                size: png.len() as u64,
            },
        ],
    };
    backend.offer(offer.clone()).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(testing::offers(), (true, true));
    // Some systems run a program that mirrors the clipboard and reads text
    // as soon as it appears (WSLg's msrdc.exe does). That is outside the
    // backend's control; tell it apart from a fetch nobody asked for.
    let eager = host.fetches() > 0;
    if eager {
        let readers = testing::requesters();
        assert!(
            !readers.is_empty() && readers.iter().all(|name| name != "an unknown program"),
            "content was fetched before anything was pasted, by {readers:?}"
        );
        eprintln!(
            "note: {readers:?} read the offered content right away; strict laziness checks are skipped"
        );
    }
    assert_eq!(
        host.take_changes(),
        vec![],
        "the offer was reported as a local copy"
    );

    // 3. Pasting text fetches exactly once, at paste time.
    let started = Instant::now();
    assert_eq!(
        testing::paste_text().as_deref(),
        Some("remote text\nsecond line ✓")
    );
    assert!(
        eager || started.elapsed() >= Duration::from_millis(150),
        "the paste did not wait for the fetch"
    );
    assert_eq!(host.fetches(), 1);
    assert_eq!(
        testing::paste_text().as_deref(),
        Some("remote text\nsecond line ✓")
    );
    assert_eq!(host.fetches(), 1, "a second paste must not fetch again");

    // 4. Pasting the image, as PNG and as a classic bitmap.
    assert_eq!(testing::paste_png().as_deref(), Some(png.as_slice()));
    assert_eq!(host.fetches(), 2);
    let bitmap = testing::paste_dib_as_png().expect("bitmap paste");
    assert_eq!(pixels(&bitmap), pixels(&png));
    assert_eq!(host.fetches(), 2);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        host.take_changes(),
        vec![],
        "rendering was reported as a local copy"
    );

    // 5. Withdrawing brings the user's own content back, silently.
    backend.withdraw(&offer.id).unwrap();
    assert_eq!(
        testing::paste_text().as_deref(),
        Some("freedrop test: local\nline two")
    );
    assert_eq!(testing::offers(), (true, false));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        host.take_changes(),
        vec![],
        "the restore was reported as a local copy"
    );
    assert_eq!(host.fetches(), 2);

    // 6. Content marked private by its application is not read.
    assert!(testing::copy_text("freedrop test: secret", true));
    assert_eq!(
        host.next_change(),
        LocalChange::Skipped(SkipReason::Sensitive)
    );

    // 7. An image copied as a plain bitmap arrives as PNG.
    assert!(testing::copy_png_as_dib(&png));
    match host.next_change() {
        LocalChange::Content(items) => {
            let image = items
                .iter()
                .find(|item| item.mime == MIME_PNG)
                .expect("image item");
            assert_eq!(pixels(&image.data), pixels(&png));
        }
        other => panic!("unexpected change {other:?}"),
    }

    // 8. A local copy while an offer is shown replaces the offer for good.
    backend.offer(offer.clone()).unwrap();
    assert!(testing::copy_text("freedrop test: newer local copy", false));
    assert_eq!(
        host.next_change(),
        LocalChange::Content(vec![ClipboardItem::text("freedrop test: newer local copy")])
    );
    backend.withdraw(&offer.id).unwrap();
    assert_eq!(
        testing::paste_text().as_deref(),
        Some("freedrop test: newer local copy")
    );

    // 9. Stopping while an offer is shown leaves the user's content behind.
    backend.offer(offer).unwrap();
    backend.stop();
    assert_eq!(
        testing::paste_text().as_deref(),
        Some("freedrop test: newer local copy")
    );
    assert_eq!(host.fetches(), 2);

    // Be polite: put back what the user had (text only).
    if let Some(text) = previous {
        testing::copy_text(&text, false);
    }
}
