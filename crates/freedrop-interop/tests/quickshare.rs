//! Two Quick Share adapters over loopback, without mDNS (nothing leaves the
//! machine, no firewall prompt).

#![cfg(feature = "quickshare")]

mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::*;
use freedrop_interop::host::{ChannelHost, HostEvent};
use freedrop_interop::quickshare::{QuickShare, QuickShareConfig};
use freedrop_interop::{
    DeviceKind, ExternalProtocol, ItemKind, ModuleContext, OutgoingItem, PeerAuth, Presence,
    ProtocolId, SendOutcome,
};
use tokio::sync::mpsc;

struct Node {
    module: QuickShare,
    events: mpsc::UnboundedReceiver<HostEvent>,
    downloads: PathBuf,
    dir: tempfile::TempDir,
    /// The local user's "cancel" on incoming transfers.
    cancel: tokio_util::sync::CancellationToken,
}

async fn node(name: &str) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let module = QuickShare::new(
        ModuleContext {
            device_name: name.into(),
            device_kind: DeviceKind::Windows,
            state_dir: dir.path().join("state"),
        },
        QuickShareConfig {
            bind: IpAddr::V4(Ipv4Addr::LOCALHOST),
            port: 0,
            mdns: false,
            offer_timeout: Duration::from_secs(10),
        },
    );
    let (host, events) = ChannelHost::new(&downloads);
    let cancel = host.cancel.clone();
    module.start(Arc::new(host)).await.unwrap();
    module
        .set_presence(Presence::Everyone {
            name: name.into(),
            kind: DeviceKind::Windows,
            until: None,
        })
        .await;
    Node {
        module,
        events,
        downloads,
        dir,
        cancel,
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
    let a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);

    let src = a.dir.path().join("src");
    std::fs::create_dir_all(src.join("pics/sub")).unwrap();
    let big: Vec<u8> = (0..1_000_003u32).map(|i| (i % 253) as u8).collect();
    std::fs::write(src.join("big.bin"), &big).unwrap();
    std::fs::write(src.join("pics/a.jpg"), b"jpg").unwrap();
    std::fs::write(src.join("pics/sub/b.txt"), b"bee").unwrap();
    std::fs::write(src.join("empty"), b"").unwrap();

    let ctl_a = ctl();
    let send = a.module.send(
        &key,
        offer(vec![
            file(&src.join("big.bin")),
            folder(&src.join("pics")),
            file(&src.join("empty")),
        ]),
        ctl_a.clone(),
    );
    let receive = async {
        let mut found = Vec::new();
        let request = answer(&mut b.events, true, &mut found).await;
        (request, found, outcome(&mut b.events).await)
    };
    let (sent, (request, found, received)) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Done);
    assert_eq!(request.protocol, ProtocolId::QuickShare);
    assert_eq!(request.auth, PeerAuth::CompareCode);
    assert!(
        found
            .iter()
            .any(|p| p.key == request.key && p.name == "Alice")
    );
    let mut items: Vec<_> = request
        .items
        .iter()
        .map(|i| (i.name.as_str(), i.kind, i.file_count))
        .collect();
    items.sort_by_key(|i| i.0);
    assert_eq!(
        items,
        [
            ("big.bin", ItemKind::File, 1),
            ("empty", ItemKind::File, 1),
            ("pics", ItemKind::Folder, 2)
        ]
    );
    let code = ctl_a
        .code
        .lock()
        .unwrap()
        .clone()
        .expect("sender shows a code");
    assert_eq!(
        Some(code),
        request.verification_code,
        "both sides show the same code"
    );
    assert!(ctl_a.waited.load(Ordering::Acquire));
    assert_eq!(ctl_a.bytes.load(Ordering::Acquire), big.len() as u64 + 6);

    let received = received.unwrap();
    assert_eq!(received.files.len(), 3, "{received:?}");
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
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn texts_links_and_decline() {
    let a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);

    let send = a.module.send(
        &key,
        offer(vec![
            OutgoingItem::Link("https://example.com/你好".into()),
            OutgoingItem::Text("plain words".into()),
        ]),
        ctl(),
    );
    let receive = async {
        let request = answer(&mut b.events, true, &mut Vec::new()).await;
        (request, outcome(&mut b.events).await)
    };
    let (sent, (request, received)) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Done);
    assert!(request.items.iter().all(|i| i.kind == ItemKind::Text));
    let received = received.unwrap();
    assert_eq!(received.links, ["https://example.com/你好"]);
    assert_eq!(received.texts, ["plain words"]);

    let send = a.module.send(
        &key,
        offer(vec![OutgoingItem::Text("no thanks".into())]),
        ctl(),
    );
    let mut found = Vec::new();
    let receive = answer(&mut b.events, false, &mut found);
    let (sent, _) = tokio::join!(send, receive);
    assert_eq!(sent.unwrap(), SendOutcome::Declined);
    quiet(&mut b.events).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn hidden_devices_take_nothing() {
    let a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);
    b.module.set_presence(Presence::Hidden).await;
    let sent = a
        .module
        .send(&key, offer(vec![OutgoingItem::Text("hi".into())]), ctl())
        .await;
    assert!(sent.is_err(), "{sent:?}");
    quiet(&mut b.events).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancel_removes_partial_files() {
    let a = node("Alice").await;
    let mut b = node("Bob").await;
    let key = connect(&a, &b);
    let src = a.dir.path().join("big.bin");
    std::fs::write(&src, vec![1u8; 32 << 20]).unwrap();
    let ctl_a = ctl();
    let send = a.module.send(&key, offer(vec![file(&src)]), ctl_a.clone());
    let receive = async {
        answer(&mut b.events, true, &mut Vec::new()).await;
        while ctl_a.bytes.load(Ordering::Acquire) == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        b.cancel.cancel();
        outcome(&mut b.events).await
    };
    let (sent, received) = tokio::join!(send, receive);
    assert!(
        matches!(sent, Err(_) | Ok(SendOutcome::Cancelled)),
        "{sent:?}"
    );
    assert!(received.is_err());
    assert_eq!(
        std::fs::read_dir(&b.downloads)
            .map(|d| d.count())
            .unwrap_or(0),
        0
    );
}
