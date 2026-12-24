//! A node hosting the AirDrop adapter, against owly's own sender and
//! receiver on `[::1]`.

use std::net::{Ipv6Addr, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use freedrop_core::external::ProtocolId;
use freedrop_core::{Backends, Event, Node, Profile, ProfileConfig, TransferState, Visibility};
use freedrop_proto_airdrop::{AirDrop, AirDropConfig, Interface};
use owly_airdrop::driver::receiver::{Options, Receiver, ReceiverEvent};
use owly_airdrop::driver::sender::{Payload, Sender};
use owly_airdrop::driver::tls::Identity;
use owly_airdrop::proto::receiver;
use owly_airdrop::proto::sender::{self, Outcome};
use tokio::sync::broadcast;

async fn start(dir: &std::path::Path) -> (Node, AirDrop) {
    let profile = Profile::open(ProfileConfig {
        data_dir: Some(dir.join("data")),
        device_name: Some("Desk".into()),
        download_dir: Some(dir.join("downloads")),
    })
    .unwrap();
    let airdrop = AirDrop::new(AirDropConfig {
        interface: Interface::Fixed {
            addr: Ipv6Addr::LOCALHOST,
            scope_id: 0,
        },
        port: 0,
        mdns: false,
        state_dir: dir.join("airdrop"),
    });
    let node = Node::start(
        profile,
        Backends {
            external: vec![Arc::new(airdrop.clone())],
            ..Backends::default()
        },
    )
    .await
    .unwrap();
    (node, airdrop)
}

async fn until<T>(mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..500 {
        if let Some(value) = check() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

/// Answer every incoming request with `accept`.
fn answer_all(node: &Node, accept: bool) {
    let mut events = node.subscribe();
    let node = node.clone();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::IncomingRequest(request)) => {
                    assert_eq!(request.transfer.protocol, ProtocolId::AirDrop);
                    assert_eq!(request.peer.name, "Anna's iPhone");
                    let _ = node.respond_incoming(request.transfer.id, accept);
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });
}

fn phone() -> Sender {
    let mut config = sender::Config::new("Anna's iPhone", "a1b2c3d4e5f6");
    config.model_name = "iPhone16,1".into();
    Sender::new(config).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receives_files_and_folders_from_an_airdrop_sender() {
    let dir = tempfile::tempdir().unwrap();
    let (node, airdrop) = start(dir.path()).await;
    node.set_visibility(Visibility::Everyone);
    let addr = until(|| airdrop.receiving_addr()).await;
    answer_all(&node, true);

    let outbox = dir.path().join("outbox");
    std::fs::create_dir_all(outbox.join("album").join("day 1")).unwrap();
    std::fs::write(outbox.join("note.txt"), b"hello").unwrap();
    std::fs::write(outbox.join("album").join("day 1").join("a.jpg"), b"jpeg!").unwrap();
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("note.txt"), b"older").unwrap();

    let outcome = phone()
        .send(
            addr,
            &Payload::Files(vec![outbox.join("note.txt"), outbox.join("album")]),
            0,
            None,
        )
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Delivered);

    let transfer = until(|| {
        node.list_transfers()
            .into_iter()
            .find(|t| t.state == TransferState::Done)
    })
    .await;
    assert_eq!(transfer.protocol, ProtocolId::AirDrop);
    assert_eq!(std::fs::read(downloads.join("note.txt")).unwrap(), b"older");
    assert_eq!(
        std::fs::read(downloads.join("note (1).txt")).unwrap(),
        b"hello"
    );
    assert_eq!(
        std::fs::read(downloads.join("album").join("day 1").join("a.jpg")).unwrap(),
        b"jpeg!"
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn declines_and_hides() {
    let dir = tempfile::tempdir().unwrap();
    let (node, airdrop) = start(dir.path()).await;
    node.set_visibility(Visibility::Everyone);
    let addr = until(|| airdrop.receiving_addr()).await;
    answer_all(&node, false);

    let file = dir.path().join("x.bin");
    std::fs::write(&file, b"x").unwrap();
    let outcome = phone()
        .send(addr, &Payload::Files(vec![file.clone()]), 0, None)
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Declined);
    let entries = std::fs::read_dir(dir.path().join("downloads"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(entries, 0);

    // Hidden: nobody listens any more.
    node.set_visibility(Visibility::Mine);
    until(|| airdrop.receiving_addr().is_none().then_some(())).await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(phone().discover(addr).await.is_err());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sends_to_an_airdrop_receiver() {
    let dir = tempfile::tempdir().unwrap();
    let (node, airdrop) = start(dir.path()).await;

    // A Mac, as owly's receiver.
    let inbox = dir.path().join("inbox");
    std::fs::create_dir_all(&inbox).unwrap();
    let mut config = receiver::Config::new("Bob's MacBook");
    config.model_name = "MacBookPro18,3".into();
    let (mac, mut events) = Receiver::bind(
        SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0),
        &Identity::generate().unwrap(),
        Options::new(config, inbox.clone()),
    )
    .await
    .unwrap();
    let mac_addr = mac.local_addr().unwrap();
    tokio::spawn(mac.run());
    let received = tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                ReceiverEvent::Request(request) => request.accept(),
                ReceiverEvent::Received { paths, .. } => return paths,
                ReceiverEvent::Failed { reason, .. } => panic!("failed: {reason}"),
                _ => {}
            }
        }
        panic!("receiver stopped");
    });

    let key = airdrop
        .add_receiver(mac_addr, 0)
        .await
        .unwrap()
        .expect("listed");
    let device = node
        .list_devices()
        .into_iter()
        .find(|d| d.protocol == ProtocolId::AirDrop)
        .expect("the Mac is listed");
    assert_eq!(device.name, "Bob's MacBook");
    assert_eq!(device.kind, freedrop_core::DeviceKind::MacOs);
    assert!(key.starts_with("addr:"));

    let file = dir.path().join("report.pdf");
    std::fs::write(&file, vec![7u8; 100_000]).unwrap();
    let id = node.send_files(device.id, vec![file]).await.unwrap();
    let paths = received.await.unwrap();
    assert_eq!(paths.len(), 1);
    assert_eq!(std::fs::read(&paths[0]).unwrap(), vec![7u8; 100_000]);
    let transfer = until(|| node.get_transfer(&id).filter(|t| t.state.is_final())).await;
    assert_eq!(transfer.state, TransferState::Done);
    assert_eq!(transfer.bytes_done, 100_000);
    node.shutdown().await;
}

/// An owly receiver that accepts everything; returns its address and the
/// paths of whatever it received.
async fn mac(
    name: &str,
    inbox: std::path::PathBuf,
) -> (
    SocketAddrV6,
    tokio::sync::mpsc::UnboundedReceiver<Vec<std::path::PathBuf>>,
) {
    std::fs::create_dir_all(&inbox).unwrap();
    let mut config = receiver::Config::new(name);
    config.model_name = "MacBookPro18,3".into();
    let (mac, mut events) = Receiver::bind(
        SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0),
        &Identity::generate().unwrap(),
        Options::new(config, inbox),
    )
    .await
    .unwrap();
    let addr = mac.local_addr().unwrap();
    tokio::spawn(mac.run());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                ReceiverEvent::Request(request) => request.accept(),
                ReceiverEvent::Received { paths, .. } => {
                    let _ = tx.send(paths);
                }
                _ => {}
            }
        }
    });
    (addr, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_receiver_swapped_after_listing_gets_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (node, airdrop) = start(dir.path()).await;
    let (real, _real_rx) = mac("Bob's MacBook", dir.path().join("real")).await;
    let (impostor, mut impostor_rx) = mac("Bob's MacBook", dir.path().join("impostor")).await;

    // One address in front of both, like a name taken over on the link.
    let target = Arc::new(std::sync::Mutex::new(real));
    let proxy = tokio::net::TcpListener::bind(SocketAddrV6::new(Ipv6Addr::LOCALHOST, 0, 0, 0))
        .await
        .unwrap();
    let std::net::SocketAddr::V6(front) = proxy.local_addr().unwrap() else {
        unreachable!()
    };
    {
        let target = target.clone();
        tokio::spawn(async move {
            loop {
                let (mut inbound, _) = proxy.accept().await.unwrap();
                let to = *target.lock().unwrap();
                tokio::spawn(async move {
                    let mut outbound = tokio::net::TcpStream::connect(to).await.unwrap();
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                });
            }
        });
    }

    airdrop
        .add_receiver(front, 0)
        .await
        .unwrap()
        .expect("listed");
    let device = node
        .list_devices()
        .into_iter()
        .find(|d| d.protocol == ProtocolId::AirDrop)
        .unwrap();
    *target.lock().unwrap() = impostor;

    let file = dir.path().join("secret.txt");
    std::fs::write(&file, b"for Bob only").unwrap();
    let id = node.send_files(device.id, vec![file]).await.unwrap();
    let transfer = until(|| node.get_transfer(&id).filter(|t| t.state.is_final())).await;
    assert_eq!(transfer.state, TransferState::Failed);
    assert!(
        transfer
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("certificate"),
        "{:?}",
        transfer.error
    );
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(impostor_rx.try_recv().is_err());
    node.shutdown().await;
}
