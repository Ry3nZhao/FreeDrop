//! Two LocalSend adapters talking over loopback (no multicast, so nothing
//! leaves the machine and no firewall prompt appears).

mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use common::*;
use freedrop_interop::host::{ChannelHost, HostEvent};
use freedrop_interop::localsend::{LocalSend, LocalSendConfig};
use freedrop_interop::{
    DeviceKind, ExternalProtocol, ItemKind, ModuleContext, OutgoingItem, PeerAuth, Presence,
    ProtocolId, SendOutcome,
};
use tokio::sync::mpsc;

struct Node {
    module: LocalSend,
    events: mpsc::UnboundedReceiver<HostEvent>,
    downloads: PathBuf,
    dir: tempfile::TempDir,
}

fn config(port: u16, freedrop_marker: bool) -> LocalSendConfig {
    LocalSendConfig {
        port,
        bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
        multicast: false,
        freedrop_marker,
        ..Default::default()
    }
}

async fn start(name: &str, config: LocalSendConfig, visible: bool) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let module = LocalSend::new(
        ModuleContext {
            device_name: name.into(),
            device_kind: DeviceKind::Windows,
            state_dir: dir.path().join("state"),
        },
        config,
    );
    let (host, events) = ChannelHost::new(&downloads);
    module.start(Arc::new(host)).await.unwrap();
    if visible {
        module
            .set_presence(Presence::Everyone {
                name: name.into(),
                kind: DeviceKind::Windows,
                until: None,
            })
            .await;
    }
    Node {
        module,
        events,
        downloads,
        dir,
    }
}

/// A node that plays a plain LocalSend device (no FreeDrop marker).
async fn node(name: &str) -> Node {
    start(name, config(0, false), true).await
}

fn addr_of(node: &Node) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), node.module.port().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn files_folders_and_text_go_both_ways() {
    let mut a = node("Alice PC").await;
    let mut b = node("Bob PC").await;

    // A finds B by address (trust on first use of B's certificate).
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    assert_eq!(peer_b.name, "Bob PC");
    assert_eq!(peer_b.protocol, ProtocolId::LocalSend);
    assert_eq!(peer_b.auth, PeerAuth::Pinned);
    assert_eq!(Some(peer_b.key.clone()), b.module.fingerprint());

    let src = a.dir.path().join("src");
    std::fs::create_dir_all(src.join("album/sub")).unwrap();
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("album/one.jpg"), b"jpeg").unwrap();
    std::fs::write(src.join("album/sub/two.txt"), b"two").unwrap();
    std::fs::write(src.join("empty.dat"), b"").unwrap();

    let ctl_a = ctl();
    let send = {
        let offer = offer(vec![
            file(&src.join("big.bin")),
            folder(&src.join("album")),
            file(&src.join("empty.dat")),
        ]);
        let key = peer_b.key.clone();
        let ctl = ctl_a.clone();
        let a_module = &a.module;
        async move { a_module.send(&key, offer, ctl).await }
    };
    let receive = async {
        let mut found = Vec::new();
        let request = answer(&mut b.events, true, &mut found).await;
        (request, found, outcome(&mut b.events).await)
    };
    let (sent, (request, found, received)) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Done);
    assert!(ctl_a.waited.load(std::sync::atomic::Ordering::Acquire));
    assert_eq!(
        ctl_a.bytes.load(std::sync::atomic::Ordering::Acquire),
        big.len() as u64 + 7
    );
    assert_eq!(request.protocol, ProtocolId::LocalSend);
    assert_eq!(
        request.auth,
        PeerAuth::Pinned,
        "FreeDrop presents a client certificate"
    );
    assert!(!request.identity_changed);
    assert!(
        found
            .iter()
            .any(|p| p.key == request.key && p.name == "Alice PC"),
        "the sender is reported before its offer"
    );
    let mut kinds: Vec<_> = request
        .items
        .iter()
        .map(|i| (i.name.as_str(), i.kind, i.file_count))
        .collect();
    kinds.sort_by_key(|k| k.0);
    assert_eq!(
        kinds,
        [
            ("album", ItemKind::Folder, 2),
            ("big.bin", ItemKind::File, 1),
            ("empty.dat", ItemKind::File, 1)
        ]
    );
    let received = received.unwrap();
    assert_eq!(received.files.len(), 3, "{received:?}");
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

    // The other way: B knows A from the register call; a text and a link.
    let key_a = a.module.fingerprint().unwrap();
    for (text, is_link) in [("你好 LocalSend", false), ("https://example.com/x", true)] {
        let send = b
            .module
            .send(&key_a, offer(vec![OutgoingItem::Text(text.into())]), ctl());
        let receive = async {
            let request = answer(&mut a.events, true, &mut Vec::new()).await;
            (request, outcome(&mut a.events).await)
        };
        let (sent, (request, received)) = tokio::join!(send, receive);
        assert_eq!(sent.unwrap(), SendOutcome::Done);
        assert_eq!(request.text_preview.as_deref(), Some(text));
        assert_eq!(request.items[0].kind, ItemKind::Text);
        let received = received.unwrap();
        if is_link {
            assert_eq!(received.links, [text]);
        } else {
            assert_eq!(received.texts, [text]);
        }
    }

    a.module.shutdown().await;
    b.module.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declining_is_reported_to_the_sender() {
    let a = node("A").await;
    let mut b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    let send = a.module.send(
        &peer_b.key,
        offer(vec![OutgoingItem::Text("no".into())]),
        ctl(),
    );
    let mut found = Vec::new();
    let receive = answer(&mut b.events, false, &mut found);
    let (sent, _) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Declined);
    quiet(&mut b.events).await;
    assert_eq!(
        std::fs::read_dir(&b.downloads)
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hidden_devices_refuse_offers() {
    let a = node("A").await;
    let mut b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    b.module.set_presence(Presence::Hidden).await;
    // A hidden device tells nobody about itself.
    let err = a.module.add_by_address(addr_of(&b)).await.unwrap_err();
    assert!(err.to_string().contains("403"), "{err}");
    let sent = a
        .module
        .send(
            &peer_b.key,
            offer(vec![OutgoingItem::Text("hi".into())]),
            ctl(),
        )
        .await;
    assert_eq!(sent.unwrap(), SendOutcome::Declined);
    quiet(&mut b.events).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn freedrop_devices_are_not_listed() {
    let a = node("A").await;
    let b = start("B", config(0, true), true).await;
    let err = a.module.add_by_address(addr_of(&b)).await.unwrap_err();
    assert!(err.to_string().contains("FreeDrop"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cancelled_upload_leaves_nothing() {
    let a = node("A").await;
    let mut b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    let src = a.dir.path().join("big.bin");
    std::fs::write(&src, vec![7u8; 64 << 20]).unwrap();
    let ctl_a = ctl();
    let send = a
        .module
        .send(&peer_b.key, offer(vec![file(&src)]), ctl_a.clone());
    let receive = async {
        answer(&mut b.events, true, &mut Vec::new()).await;
        // Cancel on the sending side once bytes flow.
        while ctl_a.bytes.load(std::sync::atomic::Ordering::Acquire) == 0 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        ctl_a.cancel.cancel();
        outcome(&mut b.events).await
    };
    let (sent, received) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Cancelled);
    assert!(received.is_err(), "the receiver saw a failure");
    assert_eq!(
        std::fs::read_dir(&b.downloads)
            .map(|d| d.count())
            .unwrap_or(0),
        0,
        "the partial file was removed"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_different_certificate_at_the_same_address_is_refused() {
    let a = node("A").await;
    let b = node("B").await;
    let peer_b = a.module.add_by_address(addr_of(&b)).await.unwrap();
    let port = b.module.port().unwrap();
    b.module.shutdown().await;
    drop(b);

    // An impostor takes over B's address with a fresh certificate.
    let impostor = start("B", config(port, false), true).await;
    assert_ne!(impostor.module.fingerprint().unwrap(), peer_b.key);

    let err = a
        .module
        .send(
            &peer_b.key,
            offer(vec![OutgoingItem::Text("secret".into())]),
            ctl(),
        )
        .await
        .unwrap_err();
    assert!(err.to_string().contains("certificate"), "{err}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_peers_and_stopped_modules() {
    let a = node("A").await;
    let text = || offer(vec![OutgoingItem::Text("x".into())]);
    let err = a.module.send("NOPE", text(), ctl()).await.unwrap_err();
    assert!(
        matches!(err, freedrop_core::Error::DeviceNotFound(_)),
        "{err}"
    );
    a.module.shutdown().await;
    let err = a.module.send("NOPE", text(), ctl()).await.unwrap_err();
    assert!(
        matches!(err, freedrop_core::Error::InvalidState(_)),
        "{err}"
    );
}
