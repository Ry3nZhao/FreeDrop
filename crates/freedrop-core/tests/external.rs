//! The node's host side of external protocols, driven by a fake adapter.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_core::external::{
    ExternalHost, ExternalIncoming, ExternalPeer, ExternalProtocol, OutgoingItem, OutgoingOffer,
    PeerAuth, PeerCaps, Presence, ProtocolId, ProtocolState, SendOutcome, TransferCtl,
    external_device_id,
};
use freedrop_core::{
    Backends, DeviceKind, Direction, Event, ItemKind, Node, Profile, ProfileConfig, Result,
    TransferItem, TransferState, Visibility,
};
use tokio::io::AsyncWriteExt;
use tokio::sync::broadcast;

#[derive(Default)]
struct Fake {
    host: Mutex<Option<Arc<dyn ExternalHost>>>,
    presence: Mutex<Vec<Presence>>,
    sent: Mutex<Vec<(String, OutgoingOffer)>>,
}

impl Fake {
    fn host(&self) -> Arc<dyn ExternalHost> {
        self.host.lock().unwrap().clone().expect("started")
    }
}

#[async_trait]
impl ExternalProtocol for Fake {
    fn id(&self) -> ProtocolId {
        ProtocolId::AirDrop
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()> {
        host.state(ProtocolId::AirDrop, ProtocolState::Ready);
        *self.host.lock().unwrap() = Some(host);
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        self.presence.lock().unwrap().push(presence);
    }

    async fn set_browsing(&self, _on: bool) {}

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> Result<SendOutcome> {
        ctl.verification_code("4821");
        ctl.waiting();
        ctl.progress(3);
        self.sent.lock().unwrap().push((peer.to_string(), offer));
        Ok(SendOutcome::Done)
    }

    async fn shutdown(&self) {}
}

fn iphone(key: &str) -> ExternalPeer {
    ExternalPeer {
        protocol: ProtocolId::AirDrop,
        key: key.into(),
        name: "Anna's iPhone".into(),
        kind: DeviceKind::Ios,
        model: Some("iPhone16,1".into()),
        caps: PeerCaps::ALL,
        auth: PeerAuth::None,
    }
}

fn offer(key: &str, items: Vec<TransferItem>) -> ExternalIncoming {
    ExternalIncoming {
        protocol: ProtocolId::AirDrop,
        key: key.into(),
        items,
        text_preview: None,
        thumbnail: None,
        auth: PeerAuth::None,
        verification_code: None,
        identity_changed: true,
    }
}

fn file_item(name: &str, size: u64) -> TransferItem {
    TransferItem {
        name: name.into(),
        size,
        kind: ItemKind::File,
        file_count: 1,
    }
}

async fn start() -> (Node, Arc<Fake>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let profile = Profile::open(ProfileConfig {
        data_dir: Some(dir.path().join("data")),
        device_name: Some("Desk".into()),
        download_dir: Some(dir.path().join("downloads")),
    })
    .unwrap();
    let fake = Arc::new(Fake::default());
    let node = Node::start(
        profile,
        Backends {
            external: vec![fake.clone()],
            ..Backends::default()
        },
    )
    .await
    .unwrap();
    (node, fake, dir)
}

async fn until(mut check: impl FnMut() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("condition not reached");
}

/// Accept (or decline) the next incoming request; returns its event.
fn answer_next(
    node: &Node,
    accept: bool,
) -> tokio::task::JoinHandle<freedrop_core::IncomingRequest> {
    let mut events = node.subscribe();
    let node = node.clone();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(Event::IncomingRequest(request)) => {
                    node.respond_incoming(request.transfer.id, accept).unwrap();
                    return request;
                }
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => panic!("node stopped"),
            }
        }
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_are_listed_and_presence_follows_visibility() {
    let (node, fake, _dir) = start().await;
    assert_eq!(node.protocol_statuses()[0].state, ProtocolState::Ready);

    fake.host().peer_found(iphone("k1"));
    let devices = node.list_devices();
    let phone = devices
        .iter()
        .find(|d| d.protocol == ProtocolId::AirDrop)
        .expect("listed");
    assert_eq!(phone.id, external_device_id(ProtocolId::AirDrop, "k1"));
    assert!(phone.online);

    fake.host().peer_lost(ProtocolId::AirDrop, "k1");
    assert!(
        !node
            .list_devices()
            .iter()
            .any(|d| d.online && d.id == phone.id)
    );

    node.set_visibility(Visibility::Everyone);
    until(|| {
        matches!(
            fake.presence.lock().unwrap().last(),
            Some(Presence::Everyone { name, .. }) if name == "Desk"
        )
    })
    .await;
    node.set_visibility(Visibility::Mine);
    until(|| fake.presence.lock().unwrap().last() == Some(&Presence::Hidden)).await;
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sending_goes_through_the_adapter() {
    let (node, fake, dir) = start().await;
    fake.host().peer_found(iphone("k1"));
    let device = external_device_id(ProtocolId::AirDrop, "k1");

    let file = dir.path().join("note.txt");
    std::fs::write(&file, b"abc").unwrap();
    let id = node.send_files(device, vec![file.clone()]).await.unwrap();
    until(|| node.get_transfer(&id).unwrap().state == TransferState::Done).await;
    let transfer = node.get_transfer(&id).unwrap();
    assert_eq!(transfer.protocol, ProtocolId::AirDrop);
    assert_eq!(transfer.verification_code.as_deref(), Some("4821"));
    assert_eq!(transfer.bytes_done, 3);

    let link = node
        .send_text(device, "https://example.com/x".into())
        .await
        .unwrap();
    until(|| node.get_transfer(&link).unwrap().state == TransferState::Done).await;

    let sent = fake.sent.lock().unwrap().clone();
    assert_eq!(sent[0].0, "k1");
    assert!(
        matches!(&sent[0].1.items[..], [OutgoingItem::File { path, size: 3, .. }] if *path == file)
    );
    assert_eq!(
        sent[1].1.items,
        [OutgoingItem::Link("https://example.com/x".into())]
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn incoming_needs_everyone_and_writes_safely() {
    let (node, fake, dir) = start().await;
    let host = fake.host();
    host.peer_found(iphone("k1"));

    // Not visible to everyone: refused without asking.
    node.set_visibility(Visibility::Mine);
    assert!(
        host.incoming(offer("k1", vec![file_item("a.txt", 2)]))
            .await
            .is_none()
    );

    node.set_visibility(Visibility::Everyone);
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("a.txt"), b"old").unwrap();

    let asked = answer_next(&node, true);
    let mut sink = host
        .incoming(offer(
            "k1",
            vec![file_item("a.txt", 2), file_item("pics", 3)],
        ))
        .await
        .expect("accepted");
    let request = asked.await.unwrap();
    assert!(request.identity_changed);
    assert_eq!(request.peer.auth, Some(PeerAuth::None));
    assert_eq!(request.transfer.direction, Direction::Receive);

    let mut w = sink.file(&["a.txt".into()], Some(2)).await.unwrap();
    w.write_all(b"hi").await.unwrap();
    w.shutdown().await.unwrap();
    drop(w);
    let mut w = sink
        .file(&["pics".into(), "..".into(), "b.jpg".into()], Some(3))
        .await;
    // ".." is not a name; the sink refuses it rather than leave the folder.
    assert!(w.is_err());
    w = sink.file(&["pics".into(), "b.jpg".into()], Some(3)).await;
    let mut w = w.unwrap();
    w.write_all(b"jpg").await.unwrap();
    w.shutdown().await.unwrap();
    drop(w);
    sink.finish().await.unwrap();

    // The existing file is untouched; the new one got a number.
    assert_eq!(std::fs::read(downloads.join("a.txt")).unwrap(), b"old");
    assert_eq!(std::fs::read(downloads.join("a (1).txt")).unwrap(), b"hi");
    assert_eq!(
        std::fs::read(downloads.join("pics").join("b.jpg")).unwrap(),
        b"jpg"
    );
    let transfer = node.get_transfer(&request.transfer.id).unwrap();
    assert_eq!(transfer.state, TransferState::Done);
    assert_eq!(transfer.saved_paths.len(), 2);
    let leftovers: Vec<_> = walk(&downloads)
        .into_iter()
        .filter(|p| p.to_string_lossy().ends_with("part"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn oversized_or_failed_transfers_leave_nothing() {
    let (node, fake, dir) = start().await;
    let host = fake.host();
    host.peer_found(iphone("k1"));
    node.set_visibility(Visibility::Everyone);

    let asked = answer_next(&node, true);
    let mut sink = host
        .incoming(offer("k1", vec![file_item("big.bin", 4)]))
        .await
        .expect("accepted");
    let request = asked.await.unwrap();
    let mut w = sink.file(&["big.bin".into()], Some(4)).await.unwrap();
    assert!(w.write_all(b"more than four").await.is_err());
    drop(w);
    sink.fail("the sender sent too much").await;

    let transfer = node.get_transfer(&request.transfer.id).unwrap();
    assert_eq!(transfer.state, TransferState::Failed);
    let downloads = dir.path().join("downloads");
    assert!(walk(&downloads).is_empty(), "{:?}", walk(&downloads));
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn declined_and_unknown_senders_get_nothing() {
    let (node, fake, _dir) = start().await;
    let host = fake.host();
    host.peer_found(iphone("k1"));
    node.set_visibility(Visibility::Everyone);

    // Never reported with peer_found.
    assert!(
        host.incoming(offer("ghost", vec![file_item("a", 1)]))
            .await
            .is_none()
    );

    let asked = answer_next(&node, false);
    assert!(
        host.incoming(offer("k1", vec![file_item("a", 1)]))
            .await
            .is_none()
    );
    let request = asked.await.unwrap();
    assert_eq!(
        node.get_transfer(&request.transfer.id).unwrap().state,
        TransferState::Declined
    );
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_waiting_offer_per_peer() {
    let (node, fake, _dir) = start().await;
    let host = fake.host();
    host.peer_found(iphone("k1"));
    node.set_visibility(Visibility::Everyone);

    let mut events = node.subscribe();
    let first = {
        let host = host.clone();
        tokio::spawn(async move {
            host.incoming(offer("k1", vec![file_item("a", 1)]))
                .await
                .is_some()
        })
    };
    let waiting = loop {
        if let Ok(Event::IncomingRequest(request)) = events.recv().await {
            break request.transfer.id;
        }
    };
    // A second offer while the first waits is refused at once.
    assert!(
        host.incoming(offer("k1", vec![file_item("b", 1)]))
            .await
            .is_none()
    );
    node.respond_incoming(waiting, false).unwrap();
    assert!(!first.await.unwrap());
    node.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_withdrawn_offer_is_cancelled() {
    let (node, fake, _dir) = start().await;
    let host = fake.host();
    host.peer_found(iphone("k1"));
    node.set_visibility(Visibility::Everyone);

    let mut events = node.subscribe();
    let pending = {
        let host = host.clone();
        tokio::spawn(async move {
            host.incoming(offer("k1", vec![file_item("a", 1)])).await;
        })
    };
    let id = loop {
        if let Ok(Event::IncomingRequest(request)) = events.recv().await {
            break request.transfer.id;
        }
    };
    // The sender went away: the adapter drops the request.
    pending.abort();
    until(|| node.get_transfer(&id).unwrap().state == TransferState::Cancelled).await;
    // And the peer may ask again.
    let asked = answer_next(&node, false);
    assert!(
        host.incoming(offer("k1", vec![file_item("b", 1)]))
            .await
            .is_none()
    );
    asked.await.unwrap();
    node.shutdown().await;
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(walk(&path));
        }
        out.push(path);
    }
    out
}
