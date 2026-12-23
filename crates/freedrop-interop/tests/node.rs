//! The adapters inside a real node (the host of `freedrop-core`), talking
//! over loopback to a stand-alone adapter of the same protocol.

#![cfg(all(feature = "localsend", feature = "quickshare"))]

mod common;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use common::*;
use freedrop_core::external::external_device_id;
use freedrop_core::{
    Backends, Direction, Event, IncomingRequest, Node, Profile, ProfileConfig, TransferState,
    Visibility,
};
use freedrop_interop::host::{ChannelHost, HostEvent};
use freedrop_interop::localsend::{LocalSend, LocalSendConfig};
use freedrop_interop::quickshare::{QuickShare, QuickShareConfig};
use freedrop_interop::{
    DeviceKind, ExternalProtocol, ModuleContext, PeerAuth, Presence, ProtocolId, SendOutcome,
};
use tokio::sync::{broadcast, mpsc};

const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);

fn ctx(dir: &std::path::Path, name: &str) -> ModuleContext {
    ModuleContext {
        device_name: name.into(),
        device_kind: DeviceKind::Windows,
        state_dir: dir.to_path_buf(),
    }
}

fn localsend_config() -> LocalSendConfig {
    LocalSendConfig {
        port: 0,
        bind: LOOPBACK,
        multicast: false,
        freedrop_marker: false,
        ..Default::default()
    }
}

fn quickshare_config() -> QuickShareConfig {
    QuickShareConfig {
        bind: LOOPBACK,
        port: 0,
        mdns: false,
        offer_timeout: Duration::from_secs(10),
    }
}

struct Desk {
    node: Node,
    localsend: Arc<LocalSend>,
    quickshare: Arc<QuickShare>,
    dir: tempfile::TempDir,
}

/// A node with both adapters, visible to everyone.
async fn desk() -> Desk {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::open(ProfileConfig {
        data_dir: Some(dir.path().join("data")),
        device_name: Some("Desk".into()),
        download_dir: Some(dir.path().join("downloads")),
    })
    .unwrap();
    let localsend = Arc::new(LocalSend::new(
        ctx(&dir.path().join("ls"), "Desk"),
        localsend_config(),
    ));
    let quickshare = Arc::new(QuickShare::new(
        ctx(&dir.path().join("qs"), "Desk"),
        quickshare_config(),
    ));
    let node = Node::start(
        profile,
        Backends {
            external: vec![localsend.clone(), quickshare.clone()],
            ..Backends::default()
        },
    )
    .await
    .unwrap();
    node.set_visibility(Visibility::Everyone);
    Desk {
        node,
        localsend,
        quickshare,
        dir,
    }
}

/// A stand-alone adapter with its own folder host.
struct Phone<P> {
    adapter: P,
    events: mpsc::UnboundedReceiver<HostEvent>,
    downloads: std::path::PathBuf,
    dir: tempfile::TempDir,
}

async fn phone<P: ExternalProtocol>(make: impl FnOnce(ModuleContext) -> P) -> Phone<P> {
    let dir = tempfile::tempdir().unwrap();
    let downloads = dir.path().join("downloads");
    let adapter = make(ctx(&dir.path().join("state"), "Phone"));
    let (host, events) = ChannelHost::new(&downloads);
    adapter.start(Arc::new(host)).await.unwrap();
    adapter
        .set_presence(Presence::Everyone {
            name: "Phone".into(),
            kind: DeviceKind::Android,
            until: None,
        })
        .await;
    Phone {
        adapter,
        events,
        downloads,
        dir,
    }
}

/// Accept the node's next incoming request.
fn accept_next(node: &Node) -> tokio::task::JoinHandle<IncomingRequest> {
    let mut events = node.subscribe();
    let node = node.clone();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::IncomingRequest(request)) => {
                    node.respond_incoming(request.transfer.id, true).unwrap();
                    return request;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("node stopped"),
            }
        }
    })
}

async fn finished(node: &Node, id: &freedrop_core::TransferId) -> freedrop_core::Transfer {
    for _ in 0..1000 {
        if let Some(t) = node.get_transfer(id)
            && matches!(
                t.state,
                TransferState::Done
                    | TransferState::Failed
                    | TransferState::Declined
                    | TransferState::Cancelled
            )
        {
            return t;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("transfer did not end");
}

fn sources(dir: &std::path::Path) -> std::path::PathBuf {
    let src = dir.join("src");
    std::fs::create_dir_all(src.join("album/sub")).unwrap();
    std::fs::write(src.join("note.txt"), b"hello desk").unwrap();
    std::fs::write(src.join("album/a.jpg"), vec![9u8; 200_000]).unwrap();
    std::fs::write(src.join("album/sub/b.txt"), b"bee").unwrap();
    src
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn localsend_into_the_node_and_back() {
    let desk = desk().await;
    let phone = phone(|ctx| LocalSend::new(ctx, localsend_config())).await;
    let desk_addr = SocketAddr::new(LOOPBACK, desk.localsend.port().unwrap());
    let desk_peer = phone.adapter.add_by_address(desk_addr).await.unwrap();

    // Phone -> desk: the node asks, writes and records.
    let src = sources(phone.dir.path());
    let asked = accept_next(&desk.node);
    let sent = phone
        .adapter
        .send(
            &desk_peer.key,
            offer(vec![
                file(&src.join("note.txt")),
                folder(&src.join("album")),
            ]),
            ctl(),
        )
        .await
        .unwrap();
    assert_eq!(sent, SendOutcome::Done);
    let request = asked.await.unwrap();
    assert_eq!(request.peer.protocol, ProtocolId::LocalSend);
    assert_eq!(request.peer.auth, Some(PeerAuth::Pinned));
    assert_eq!(request.transfer.direction, Direction::Receive);
    let transfer = finished(&desk.node, &request.transfer.id).await;
    assert_eq!(transfer.state, TransferState::Done, "{transfer:?}");
    let downloads = desk.dir.path().join("downloads");
    assert_eq!(
        std::fs::read(downloads.join("note.txt")).unwrap(),
        b"hello desk"
    );
    assert_eq!(
        std::fs::read(downloads.join("album/sub/b.txt")).unwrap(),
        b"bee"
    );
    assert_eq!(
        std::fs::metadata(downloads.join("album/a.jpg"))
            .unwrap()
            .len(),
        200_000
    );

    // Desk -> phone, through the node's own send path.
    let phone_addr = SocketAddr::new(LOOPBACK, phone.adapter.port().unwrap());
    let phone_peer = desk.localsend.add_by_address(phone_addr).await.unwrap();
    let id = external_device_id(ProtocolId::LocalSend, &phone_peer.key);
    let mut phone = phone;
    let transfer_id = desk
        .node
        .send_files(id, vec![src.join("note.txt")])
        .await
        .unwrap();
    let request = answer(&mut phone.events, true, &mut Vec::new()).await;
    assert_eq!(request.auth, PeerAuth::Pinned);
    outcome(&mut phone.events).await.unwrap();
    let transfer = finished(&desk.node, &transfer_id).await;
    assert_eq!(transfer.state, TransferState::Done, "{transfer:?}");
    assert_eq!(
        std::fs::read(phone.downloads.join("note.txt")).unwrap(),
        b"hello desk"
    );
    desk.node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn quickshare_into_the_node_with_the_code() {
    let desk = desk().await;
    let phone = phone(|ctx| QuickShare::new(ctx, quickshare_config())).await;
    let desk_id = desk.quickshare.endpoint_id().unwrap();
    let desk_addr = SocketAddr::new(LOOPBACK, desk.quickshare.port().unwrap());
    phone
        .adapter
        .add_manual_peer(&desk_id, "Desk", desk_addr)
        .unwrap();

    let src = sources(phone.dir.path());
    let asked = accept_next(&desk.node);
    let ctl_phone = ctl();
    let sent = phone
        .adapter
        .send(
            &desk_id,
            offer(vec![folder(&src.join("album"))]),
            ctl_phone.clone(),
        )
        .await
        .unwrap();
    assert_eq!(sent, SendOutcome::Done);
    let request = asked.await.unwrap();
    assert_eq!(request.peer.protocol, ProtocolId::QuickShare);
    assert_eq!(request.peer.auth, Some(PeerAuth::CompareCode));
    assert_eq!(
        request.verification_code,
        ctl_phone.code.lock().unwrap().clone(),
        "the prompt shows the code the phone shows"
    );
    let transfer = finished(&desk.node, &request.transfer.id).await;
    assert_eq!(transfer.state, TransferState::Done, "{transfer:?}");
    let downloads = desk.dir.path().join("downloads");
    assert_eq!(
        std::fs::read(downloads.join("album/sub/b.txt")).unwrap(),
        b"bee"
    );
    desk.node.shutdown().await;
}
