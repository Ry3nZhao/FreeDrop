//! Live test: a node on the **real Windows clipboard** shares it with a
//! paired node that uses an in-memory clipboard, over real QUIC on loopback.
//!
//! Overwrites the user's clipboard, so it only runs on request:
//! `cargo test -p freedrop-clipboard --test windows_sync -- --ignored --nocapture`
#![cfg(windows)]

use std::io::Cursor;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use freedrop_clipboard::WindowsClipboard;
use freedrop_clipboard::windows::testing;
use freedrop_core::clipboard::{ClipboardItem, MIME_PNG, MIME_TEXT, MemoryClipboard};
use freedrop_core::memory::MemoryHub;
use freedrop_core::{Backends, ClipboardConfig, Node, Profile, ProfileConfig, Trust};
use freedrop_net::QuicTransport;
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(15);

async fn start(hub: &MemoryHub, name: &str) -> (Node, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::open(ProfileConfig {
        data_dir: Some(dir.path().join("data")),
        device_name: Some(name.to_string()),
        download_dir: Some(dir.path().join("downloads")),
    })
    .unwrap();
    let transport = QuicTransport::bind(
        profile.identity(),
        SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0),
    )
    .unwrap();
    let node = Node::start(
        profile,
        Backends {
            discoveries: vec![Arc::new(hub.discovery())],
            transports: vec![transport],
            introducers: Vec::new(),
            links: Vec::new(),
            external: Vec::new(),
        },
    )
    .await
    .unwrap();
    (node, dir)
}

/// Poll until `check` holds.
async fn until(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !check() {
        assert!(Instant::now() < deadline, "timed out waiting for: {what}");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn blocking<T: Send + 'static>(action: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(action).await.unwrap()
}

fn png(seed: u32) -> Vec<u8> {
    let picture = image::RgbaImage::from_fn(120, 80, |x, y| {
        image::Rgba([
            (x * 2 + seed) as u8,
            (y * 3) as u8,
            (x + y + seed) as u8,
            255,
        ])
    });
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(picture)
        .write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn pixels(png: &[u8]) -> (u32, u32, Vec<u8>) {
    let decoded = image::load_from_memory(png).unwrap().to_rgba8();
    (decoded.width(), decoded.height(), decoded.into_raw())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "uses and overwrites the real system clipboard"]
async fn real_windows_clipboard_syncs_with_a_paired_device() {
    let began = Instant::now();
    let stamp = move |what: &str| eprintln!("[{:>7.3} s] {what}", began.elapsed().as_secs_f64());
    let previous = testing::paste_text();

    let hub = MemoryHub::new();
    let (windows, _windows_dir) = start(&hub, "Windows PC").await;
    let (other, _other_dir) = start(&hub, "Other device").await;
    let code = windows.pairing_start().unwrap();
    other.pairing_join(&code).await.unwrap();
    until("the devices to see each other as mine", || {
        windows
            .list_devices()
            .iter()
            .any(|d| d.online && d.trust == Trust::Mine)
            && other
                .list_devices()
                .iter()
                .any(|d| d.online && d.trust == Trust::Mine)
    })
    .await;

    // The user's own clipboard content on the Windows side, copied before
    // sharing starts so that it is purely local.
    assert!(testing::copy_text(
        "freedrop sync test: windows local text",
        false
    ));
    windows
        .clipboard_start(Arc::new(WindowsClipboard::new().unwrap()))
        .unwrap();
    let other_clip = MemoryClipboard::new();
    other.clipboard_start(Arc::new(other_clip.clone())).unwrap();
    assert_eq!(
        windows.clipboard_status().backend.as_deref(),
        Some("windows")
    );
    stamp("both nodes share their clipboards");

    // ---- other device -> Windows: text and image, fetched only on paste
    let remote_png = png(1);
    other_clip.copy(vec![
        ClipboardItem::text("from the other device: héllo ✓\nsecond line"),
        ClipboardItem::png(remote_png.clone()),
    ]);
    stamp("other device copied text + image");
    // The local content had no image, so an image on offer means the remote
    // content has been placed on the Windows clipboard.
    until("the offer to reach the Windows clipboard", || {
        testing::offers() == (true, true)
    })
    .await;
    stamp("Windows clipboard shows the remote content as promised formats");
    tokio::time::sleep(Duration::from_millis(2000)).await;
    if windows.clipboard_status().last_sync_at.is_some() {
        // A program that mirrors the clipboard (WSLg's msrdc.exe does) read
        // the text as soon as it was offered. Not the backend's doing.
        let readers = testing::requesters();
        assert!(
            !readers.is_empty() && readers.iter().all(|name| name != "an unknown program"),
            "content was fetched before any paste, by {readers:?}"
        );
        stamp(&format!(
            "note: {readers:?} read the offered content right away"
        ));
    } else {
        assert_eq!(other.clipboard_status().last_sync_at, None);
        stamp("2 s later: nothing has been transferred yet");
    }

    let pasted = blocking(testing::paste_text).await;
    stamp("an application pasted text on Windows");
    assert_eq!(
        pasted.as_deref(),
        Some("from the other device: héllo ✓\nsecond line")
    );
    assert!(windows.clipboard_status().last_sync_at.is_some());
    assert!(other.clipboard_status().last_sync_at.is_some());
    let pasted_png = blocking(testing::paste_png).await;
    stamp("an application pasted the image on Windows (PNG format)");
    assert_eq!(pasted_png.as_deref(), Some(remote_png.as_slice()));
    let pasted_bitmap = blocking(testing::paste_dib_as_png)
        .await
        .expect("bitmap paste");
    assert_eq!(pixels(&pasted_bitmap), pixels(&remote_png));
    stamp("the same image pasted as a classic bitmap matches pixel for pixel");
    eprintln!(
        "            pastes were served to: {:?}",
        testing::requesters()
    );

    // ---- Windows -> other device: text
    assert!(testing::copy_text(
        "from windows: grüße ✓\r\nzweite zeile",
        false
    ));
    stamp("an application copied text on Windows");
    until("the other device to be offered the text", || {
        other_clip
            .remote_offer()
            .is_some_and(|offer| offer.kinds.len() == 1 && offer.kinds[0].mime == MIME_TEXT)
    })
    .await;
    stamp("other device was notified");
    assert_eq!(other_clip.fetch_count(), 0);
    let clip = other_clip.clone();
    let text = blocking(move || clip.paste(MIME_TEXT))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        String::from_utf8(text).unwrap(),
        "from windows: grüße ✓\nzweite zeile"
    );
    stamp("other device pasted the text");

    // ---- Windows -> other device: image copied as a plain bitmap
    let local_png = png(77);
    assert!(testing::copy_png_as_dib(&local_png));
    stamp("an application copied an image on Windows");
    until("the other device to be offered the image", || {
        other_clip
            .remote_offer()
            .is_some_and(|offer| offer.kinds.iter().any(|kind| kind.mime == MIME_PNG))
    })
    .await;
    let clip = other_clip.clone();
    let image = blocking(move || clip.paste(MIME_PNG))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pixels(&image), pixels(&local_png));
    stamp("other device pasted the image, pixels match");

    // ---- expiry: the Windows clipboard gets its own content back
    other
        .set_clipboard_config(ClipboardConfig {
            ttl_secs: 3,
            ..ClipboardConfig::default()
        })
        .unwrap();
    other_clip.copy(vec![ClipboardItem::text("short lived")]);
    until("the short lived offer to reach Windows", || {
        testing::offers() == (true, false)
    })
    .await;
    stamp("a text offer with a 3 s lifetime replaced the local image on Windows");
    until("the offer to expire", || testing::offers() == (false, true)).await;
    stamp("offer expired: the local image is back on the Windows clipboard");
    let restored = blocking(testing::paste_dib_as_png)
        .await
        .expect("restored bitmap");
    assert_eq!(pixels(&restored), pixels(&local_png));

    // ---- private content never leaves, and takes back what was offered
    other
        .set_clipboard_config(ClipboardConfig::default())
        .unwrap();
    assert!(testing::copy_text("not secret", false));
    until("the other device to be offered again", || {
        other_clip
            .remote_offer()
            .is_some_and(|offer| offer.kinds.iter().all(|kind| kind.mime == MIME_TEXT))
    })
    .await;
    assert!(testing::copy_text("freedrop sync test: hunter2", true));
    until("the offer to be withdrawn", || {
        other_clip.remote_offer().is_none()
    })
    .await;
    stamp("a private copy on Windows withdrew the previous offer and was not announced");

    windows.clipboard_stop();
    other.clipboard_stop();
    windows.shutdown().await;
    other.shutdown().await;
    if let Some(text) = previous {
        testing::copy_text(&text, false);
    }
}
