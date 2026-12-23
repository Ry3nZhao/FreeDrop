//! Two LocalSend modules talking over loopback (no multicast, so nothing
//! leaves the machine and no firewall prompt appears).

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use freedrop_interop::localsend::{LocalSend, LocalSendConfig};
use freedrop_interop::{
    Decision, Error, ExternalTransferId, InteropEvent, ModuleContext, Outcome, OutgoingItem,
    PeerKind, SecurityLevel, ShareProtocol,
};
use tokio::sync::mpsc;

struct Node {
    module: LocalSend,
    events: mpsc::Receiver<InteropEvent>,
    downloads: PathBuf,
    _dir: tempfile::TempDir,
}

async fn node(name: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let module = LocalSend::new(LocalSendConfig {
        port: 0,
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        multicast: false,
        offer_timeout: Duration::from_secs(5),
        ..Default::default()
    });
    let (tx, events) = mpsc::channel(256);
    module
        .start(
            ModuleContext {
                device_name: name.into(),
                device_kind: PeerKind::Desktop,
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
        _dir: dir,
    }
}

fn addr_of(node: &Node) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node.module.port().unwrap())
}

/// Next event that is not a progress or discovery event, answering offers
/// with `decision`. Returns the offer (if any) seen on the way.
async fn finished(
    node: &mut Node,
    decision: Decision,
) -> (
    ExternalTransferId,
    Outcome,
    Option<freedrop_interop::IncomingOffer>,
) {
    let mut offer_seen = None;
    loop {
        let event = tokio::time::timeout(Duration::from_secs(20), node.events.recv())
            .await
            .expect("event in time")
            .expect("channel open");
        match event {
            InteropEvent::Offer { offer, reply, .. } => {
                offer_seen = Some(offer);
                let _ = reply.send(decision);
            }
            InteropEvent::Finished { transfer, outcome } => return (transfer, outcome, offer_seen),
            _ => {}
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_folders_and_text_go_both_ways() {
    let mut a = node("Alice PC").await;
    let mut b = node("Bob PC").await;

    // A finds B by address (trust on first use of B's certificate).
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    assert_eq!(peer_b.name, "Bob PC");
    assert_eq!(peer_b.security, SecurityLevel::B);
    assert!(peer_b.freedrop_marker, "FreeDrop marks itself");
    assert_eq!(Some(peer_b.key.clone()), b.module.fingerprint());

    // B learnt about A from the register call.
    let src = a._dir.path().join("src");
    std::fs::create_dir_all(src.join("album/sub")).unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("album/one.jpg"), b"jpeg").unwrap();
    std::fs::write(src.join("album/sub/two.txt"), b"two").unwrap();
    std::fs::write(src.join("empty.dat"), b"").unwrap();

    a.module
        .send(
            &peer_b.key,
            vec![
                OutgoingItem::Path(src.join("big.bin")),
                OutgoingItem::Path(src.join("album")),
                OutgoingItem::Path(src.join("empty.dat")),
            ],
        )
        .await
        .unwrap();
    let (_, outcome, offer) = finished(&mut b, Decision::Accept).await;
    let offer = offer.expect("B was asked");
    assert!(offer.first_contact);
    assert_eq!(offer.peer.name, "Alice PC");
    assert_eq!(
        offer.peer.security,
        SecurityLevel::B,
        "FreeDrop presents a client certificate"
    );
    assert_eq!(offer.items.len(), 4);
    let Outcome::Done { mut paths } = outcome else {
        panic!("unexpected {outcome:?}")
    };
    paths.sort();
    assert_eq!(std::fs::read(b.downloads.join("big.bin")).unwrap(), big);
    assert_eq!(
        std::fs::read(b.downloads.join("album/one.jpg")).unwrap(),
        b"jpeg"
    );
    assert_eq!(
        std::fs::read(b.downloads.join("album/sub/two.txt")).unwrap(),
        b"two"
    );
    assert_eq!(std::fs::read(b.downloads.join("empty.dat")).unwrap(), b"");
    assert_eq!(paths.len(), 3, "{paths:?}");
    let (_, sent, _) = finished(&mut a, Decision::Decline).await;
    assert_eq!(sent, Outcome::Done { paths: vec![] });

    // The other way: B knows A from the register call; send a text.
    let key_a = a.module.fingerprint().unwrap();
    b.module
        .send(&key_a, vec![OutgoingItem::Text("你好 LocalSend".into())])
        .await
        .unwrap();
    let (_, outcome, offer) = finished(&mut a, Decision::Accept).await;
    assert_eq!(offer.unwrap().text.as_deref(), Some("你好 LocalSend"));
    assert_eq!(
        outcome,
        Outcome::Text {
            text: "你好 LocalSend".into()
        }
    );
    let (_, sent, _) = finished(&mut b, Decision::Decline).await;
    assert_eq!(sent, Outcome::Done { paths: vec![] });

    // Second transfer from A: B knows A now.
    a.module
        .send(
            &peer_b.key,
            vec![OutgoingItem::Path(src.join("album/one.jpg"))],
        )
        .await
        .unwrap();
    let (_, outcome, offer) = finished(&mut b, Decision::Accept).await;
    assert!(!offer.unwrap().first_contact);
    assert!(matches!(outcome, Outcome::Done { .. }));
    assert_eq!(std::fs::read(b.downloads.join("one.jpg")).unwrap(), b"jpeg");
    let _ = finished(&mut a, Decision::Decline).await;

    a.module.stop().await;
    b.module.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declining_is_reported_to_the_sender() {
    let mut a = node("A").await;
    let mut b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    a.module
        .send(&peer_b.key, vec![OutgoingItem::Text("no".into())])
        .await
        .unwrap();
    let (_, outcome, _) = finished(&mut b, Decision::Decline).await;
    assert_eq!(outcome, Outcome::Declined);
    let (_, sent, _) = finished(&mut a, Decision::Decline).await;
    assert_eq!(sent, Outcome::Declined);
    assert!(
        std::fs::read_dir(&b.downloads)
            .map(|d| d.count())
            .unwrap_or(0)
            == 0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_different_certificate_at_the_same_address_is_refused() {
    let mut a = node("A").await;
    let b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    let port = b.module.port().unwrap();
    b.module.stop().await;
    drop(b);

    // An impostor takes over B's address with a fresh certificate.
    let dir = tempfile::tempdir().unwrap();
    let impostor = LocalSend::new(LocalSendConfig {
        port,
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        multicast: false,
        ..Default::default()
    });
    let (tx, _rx) = mpsc::channel(16);
    impostor
        .start(
            ModuleContext {
                device_name: "B".into(),
                device_kind: PeerKind::Desktop,
                download_dir: dir.path().join("d"),
                state_dir: dir.path().join("s"),
            },
            tx,
        )
        .await
        .unwrap();
    assert_ne!(impostor.fingerprint().unwrap(), peer_b.key);

    a.module
        .send(&peer_b.key, vec![OutgoingItem::Text("secret".into())])
        .await
        .unwrap();
    let (_, outcome, offer) = finished(&mut a, Decision::Decline).await;
    assert!(offer.is_none());
    let Outcome::Failed { reason } = outcome else {
        panic!("expected a failure, got {outcome:?}")
    };
    assert!(reason.contains("certificate"), "{reason}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_peers_and_stopped_modules() {
    let a = node("A").await;
    let err = a
        .module
        .send("NOPE", vec![OutgoingItem::Text("x".into())])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::UnknownPeer(_)));
    a.module.stop().await;
    let err = a
        .module
        .send("NOPE", vec![OutgoingItem::Text("x".into())])
        .await
        .unwrap_err();
    assert!(matches!(err, Error::NotRunning));
}
