//! Two Quick Share modules over loopback (no mDNS).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use freedrop_interop::quickshare::{QuickShare, QuickShareConfig};
use freedrop_interop::{
    Decision, InteropEvent, ModuleContext, Outcome, OutgoingItem, PeerKind, SecurityLevel,
    ShareProtocol,
};
use tokio::sync::mpsc;

struct Node {
    module: QuickShare,
    events: mpsc::Receiver<InteropEvent>,
    downloads: PathBuf,
    dir: tempfile::TempDir,
}

async fn node(name: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let module = QuickShare::new(QuickShareConfig {
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        port: 0,
        mdns: false,
        offer_timeout: Duration::from_secs(5),
    });
    let (tx, events) = mpsc::channel(256);
    module
        .start(
            ModuleContext {
                device_name: name.into(),
                device_kind: PeerKind::Laptop,
                download_dir: downloads.clone(),
                state_dir: dir.path().join("state"),
            },
            tx,
        )
        .await
        .unwrap();
    Node {
        module,
        events,
        downloads,
        dir,
    }
}

#[derive(Default, Debug)]
struct Seen {
    offer: Option<freedrop_interop::IncomingOffer>,
    code: Option<String>,
    progress: bool,
}

async fn finished(node: &mut Node, decision: Decision, seen: &mut Seen) -> Outcome {
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), node.events.recv())
            .await
            .expect("event in time")
            .expect("open");
        match event {
            InteropEvent::Offer { offer, reply, .. } => {
                seen.offer = Some(offer);
                let _ = reply.send(decision);
            }
            InteropEvent::VerificationCode { code, .. } => seen.code = Some(code),
            InteropEvent::Progress { .. } => seen.progress = true,
            InteropEvent::Finished { outcome, .. } => return outcome,
            _ => {}
        }
    }
}

fn connect(a: &Node, b: &Node) -> String {
    let id = b.module.endpoint_id().unwrap();
    let addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), b.module.port().unwrap());
    a.module.add_manual_peer(&id, "B", addr).unwrap();
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_and_folders_with_matching_codes() {
    let mut a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);

    let src = a.dir.path().join("src");
    std::fs::create_dir_all(src.join("pics/sub")).unwrap();
    let big: Vec<u8> = (0..1_000_003u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("pics/a.jpg"), b"jpg").unwrap();
    std::fs::write(src.join("pics/sub/b.txt"), b"bee").unwrap();
    std::fs::write(src.join("empty"), b"").unwrap();

    a.module
        .send(
            &key,
            vec![
                OutgoingItem::Path(src.join("big.bin")),
                OutgoingItem::Path(src.join("pics")),
                OutgoingItem::Path(src.join("empty")),
            ],
        )
        .await
        .unwrap();
    let mut seen_b = Seen::default();
    let outcome = finished(&mut b, Decision::Accept, &mut seen_b).await;
    let offer = seen_b.offer.expect("asked");
    assert_eq!(offer.peer.name, "Alice");
    assert_eq!(offer.peer.security, SecurityLevel::C);
    assert!(offer.first_contact);
    assert_eq!(offer.items.len(), 4);
    assert!(matches!(outcome, Outcome::Done { .. }), "{outcome:?}");
    assert_eq!(std::fs::read(b.downloads.join("big.bin")).unwrap(), big);
    assert_eq!(
        std::fs::read(b.downloads.join("pics/a.jpg")).unwrap(),
        b"jpg"
    );
    assert_eq!(
        std::fs::read(b.downloads.join("pics/sub/b.txt")).unwrap(),
        b"bee"
    );
    assert_eq!(std::fs::read(b.downloads.join("empty")).unwrap(), b"");

    let mut seen_a = Seen::default();
    let sent = finished(&mut a, Decision::Decline, &mut seen_a).await;
    assert_eq!(sent, Outcome::Done { paths: vec![] });
    let code = seen_a.code.expect("sender shows a code");
    assert_eq!(
        Some(code),
        offer.verification_code,
        "both sides show the same code"
    );
    assert!(seen_a.progress);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn text_and_decline() {
    let mut a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);

    a.module
        .send(
            &key,
            vec![OutgoingItem::Text("https://example.com/你好".into())],
        )
        .await
        .unwrap();
    let mut seen = Seen::default();
    let outcome = finished(&mut b, Decision::Accept, &mut seen).await;
    assert_eq!(
        outcome,
        Outcome::Text {
            text: "https://example.com/你好".into()
        }
    );
    let sent = finished(&mut a, Decision::Decline, &mut Seen::default()).await;
    assert_eq!(sent, Outcome::Done { paths: vec![] });

    a.module
        .send(&key, vec![OutgoingItem::Text("no thanks".into())])
        .await
        .unwrap();
    let mut seen = Seen::default();
    let outcome = finished(&mut b, Decision::Decline, &mut seen).await;
    assert_eq!(outcome, Outcome::Declined);
    assert!(
        !seen.offer.unwrap().first_contact,
        "known after the first accept"
    );
    let sent = finished(&mut a, Decision::Decline, &mut Seen::default()).await;
    assert_eq!(sent, Outcome::Declined);
}
