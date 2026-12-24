//! End-to-end tests: real nodes talking QUIC over loopback, with the
//! in-process discovery hub standing in for mDNS.

use std::fs;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use freedrop_core::memory::MemoryHub;
use freedrop_core::{
    Backends, Device, DeviceId, Direction, Error, Event, ItemKind, Node, PairingState, Profile,
    ProfileConfig, SendFile, Transfer, TransferId, TransferState, Trust, Visibility,
};
use freedrop_net::QuicTransport;
use tempfile::TempDir;
use tokio::sync::broadcast;

const WAIT: Duration = Duration::from_secs(20);

struct Peer {
    node: Node,
    events: broadcast::Receiver<Event>,
    dir: TempDir,
    /// Where the node's QUIC transport listens.
    addr: SocketAddr,
}

impl Peer {
    async fn start(hub: &MemoryHub, name: &str) -> Peer {
        let dir = tempfile::tempdir().unwrap();
        Self::start_in(hub, name, dir).await
    }

    async fn start_in(hub: &MemoryHub, name: &str, dir: TempDir) -> Peer {
        Self::start_with(hub, name, dir, Ipv4Addr::LOCALHOST.into(), Vec::new()).await
    }

    /// A peer whose QUIC transport listens on `ip`.
    async fn start_at(hub: &MemoryHub, name: &str, dir: TempDir, ip: IpAddr) -> Peer {
        Self::start_with(hub, name, dir, ip, Vec::new()).await
    }

    async fn start_with(
        hub: &MemoryHub,
        name: &str,
        dir: TempDir,
        ip: IpAddr,
        links: Vec<Arc<dyn freedrop_core::backend::Link>>,
    ) -> Peer {
        let profile = Profile::open(ProfileConfig {
            data_dir: Some(dir.path().join("data")),
            device_name: Some(name.to_string()),
            download_dir: Some(dir.path().join("downloads")),
        })
        .unwrap();
        let transport = QuicTransport::bind(profile.identity(), SocketAddr::new(ip, 0)).unwrap();
        let addr = transport.local_addr();
        let discovery = hub.discovery();
        let introducer = discovery.introducer();
        let node = Node::start(
            profile,
            Backends {
                discoveries: vec![Arc::new(discovery)],
                transports: vec![transport],
                introducers: vec![Arc::new(introducer)],
                links,
                external: Vec::new(),
            },
        )
        .await
        .unwrap();
        let events = node.subscribe();
        Peer {
            node,
            events,
            dir,
            addr,
        }
    }

    fn id(&self) -> DeviceId {
        self.node.get_self().id
    }

    fn downloads(&self) -> PathBuf {
        self.dir.path().join("downloads")
    }

    fn scratch(&self, name: &str) -> PathBuf {
        let path = self.dir.path().join("outbox").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        path
    }

    /// Wait for an event for which `pick` returns something.
    async fn event<T>(&mut self, pick: impl FnMut(&Event) -> Option<T>) -> T {
        self.event_within(WAIT, pick).await
    }

    async fn event_within<T>(
        &mut self,
        wait: Duration,
        mut pick: impl FnMut(&Event) -> Option<T>,
    ) -> T {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let event = tokio::time::timeout_at(deadline, self.events.recv())
                .await
                .expect("timed out waiting for an event")
                .expect("event channel closed");
            if let Some(value) = pick(&event) {
                return value;
            }
        }
    }

    /// Wait until the transfer reaches a final state.
    async fn finished(&mut self, id: TransferId) -> Transfer {
        self.finished_within(id, WAIT).await
    }

    async fn finished_within(&mut self, id: TransferId, wait: Duration) -> Transfer {
        if let Some(transfer) = self.node.get_transfer(&id).filter(|t| t.state.is_final()) {
            return transfer;
        }
        self.event_within(wait, |event| match event {
            Event::TransferUpdated(transfer) if transfer.id == id && transfer.state.is_final() => {
                Some(transfer.clone())
            }
            _ => None,
        })
        .await
    }

    /// Wait until `check` holds for the device list.
    async fn devices(&self, check: impl Fn(&[Device]) -> bool) -> Vec<Device> {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let devices = self.node.list_devices();
            if check(&devices) {
                return devices;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "device list never matched: {devices:?}"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn sees(&self, other: &Peer, trust: Trust) {
        let id = other.id();
        self.devices(|devices| {
            devices
                .iter()
                .any(|d| d.id == id && d.online && d.trust == trust)
        })
        .await;
    }
}

fn has(devices: &[Device], id: DeviceId) -> bool {
    devices
        .iter()
        .any(|device| device.id == id && device.online)
}

/// Pair `joiner` with `host` using the regular code flow.
async fn pair(host: &mut Peer, joiner: &mut Peer) {
    let code = host.node.pairing_start().unwrap();
    let device = joiner.node.pairing_join(&code).await.unwrap();
    assert_eq!(device.id, host.id());
    assert_eq!(device.trust, Trust::Mine);
    host.sees(joiner, Trust::Mine).await;
    joiner.sees(host, Trust::Mine).await;
}

fn pseudo_random(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state as u8
        })
        .collect()
}

/// Relative path -> content of every file below `root`, plus empty dirs.
fn snapshot(root: &Path) -> Vec<(String, Option<Vec<u8>>)> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Option<Vec<u8>>)>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            if path.is_dir() {
                out.push((relative, None));
                walk(root, &path, out);
            } else {
                out.push((relative, Some(fs::read(&path).unwrap())));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn stranger_must_be_confirmed_then_file_arrives_intact() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    alice.node.set_visibility(Visibility::Everyone);
    bob.node.set_visibility(Visibility::Everyone);
    alice.sees(&bob, Trust::Stranger).await;

    let content = pseudo_random(3 * 1024 * 1024 + 123, 7);
    let source = alice.scratch("report.bin");
    fs::write(&source, &content).unwrap();

    let id = alice.node.send_files(bob.id(), vec![source]).await.unwrap();
    let request = bob
        .event(|event| match event {
            Event::IncomingRequest(request) => Some(request.clone()),
            _ => None,
        })
        .await;
    assert_eq!(request.transfer.id, id);
    assert_eq!(request.transfer.direction, Direction::Receive);
    assert_eq!(request.transfer.state, TransferState::Waiting);
    assert_eq!(request.peer.id, alice.id());
    assert_eq!(request.peer.name, "Alice");
    assert_eq!(request.peer.trust, Trust::Stranger);
    assert_eq!(request.transfer.items[0].name, "report.bin");
    assert_eq!(request.transfer.items[0].kind, ItemKind::File);
    assert_eq!(request.transfer.bytes_total, content.len() as u64);

    // Nothing is written before the user agrees.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!bob.downloads().join("report.bin").exists());
    assert_eq!(
        alice.node.get_transfer(&id).unwrap().state,
        TransferState::Waiting
    );

    bob.node.respond_incoming(id, true).unwrap();
    let received = bob.finished(id).await;
    assert_eq!(received.state, TransferState::Done, "{:?}", received.error);
    assert_eq!(
        received.saved_paths,
        vec![bob.downloads().join("report.bin")]
    );
    assert_eq!(fs::read(&received.saved_paths[0]).unwrap(), content);
    let sent = alice.finished(id).await;
    assert_eq!(sent.state, TransferState::Done, "{:?}", sent.error);
    assert_eq!(sent.bytes_done, content.len() as u64);

    // No staging leftovers, and both sides now know each other.
    let leftovers: Vec<_> = fs::read_dir(bob.downloads()).unwrap().collect();
    assert_eq!(leftovers.len(), 1);
    bob.sees(&alice, Trust::Known).await;
    alice.sees(&bob, Trust::Known).await;

    // Sending the same file again must not overwrite the first copy.
    let again = alice
        .node
        .send_files(bob.id(), vec![alice.scratch("report.bin")])
        .await
        .unwrap();
    bob.event(|event| {
        matches!(event, Event::IncomingRequest(r) if r.transfer.id == again).then_some(())
    })
    .await;
    bob.node.respond_incoming(again, true).unwrap();
    let second = bob.finished(again).await;
    assert_eq!(
        second.saved_paths,
        vec![bob.downloads().join("report (1).bin")]
    );
    assert_eq!(
        fs::read(bob.downloads().join("report.bin")).unwrap(),
        content
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn declining_and_cancelling() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    alice.node.set_visibility(Visibility::Everyone);
    bob.node.set_visibility(Visibility::Everyone);
    alice.sees(&bob, Trust::Stranger).await;
    let source = alice.scratch("a.txt");
    fs::write(&source, b"hello").unwrap();

    // Declined by the receiver.
    let id = alice
        .node
        .send_files(bob.id(), vec![source.clone()])
        .await
        .unwrap();
    bob.event(|event| matches!(event, Event::IncomingRequest(_)).then_some(()))
        .await;
    bob.node.respond_incoming(id, false).unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Declined);
    assert_eq!(bob.finished(id).await.state, TransferState::Declined);
    assert!(bob.node.respond_incoming(id, true).is_err());

    // Cancelled by the sender while the receiver is still deciding.
    let id = alice.node.send_files(bob.id(), vec![source]).await.unwrap();
    bob.event(|event| matches!(event, Event::IncomingRequest(_)).then_some(()))
        .await;
    alice.node.cancel_transfer(id).unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Cancelled);
    assert_eq!(bob.finished(id).await.state, TransferState::Cancelled);
    assert!(!bob.downloads().join("a.txt").exists());
    assert!(alice.node.cancel_transfer(id).is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn receiver_can_cancel_mid_transfer() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    alice.node.set_visibility(Visibility::Everyone);
    bob.node.set_visibility(Visibility::Everyone);
    alice.sees(&bob, Trust::Stranger).await;

    let source = alice.scratch("big.bin");
    fs::write(&source, pseudo_random(96 * 1024 * 1024, 3)).unwrap();
    let id = alice.node.send_files(bob.id(), vec![source]).await.unwrap();
    bob.event(|event| matches!(event, Event::IncomingRequest(_)).then_some(()))
        .await;
    bob.node.respond_incoming(id, true).unwrap();
    bob.event(|event| match event {
        Event::TransferUpdated(t)
            if t.id == id && t.state == TransferState::Transferring && t.bytes_done > 0 =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    bob.node.cancel_transfer(id).unwrap();
    assert_eq!(bob.finished(id).await.state, TransferState::Cancelled);
    assert_eq!(alice.finished(id).await.state, TransferState::Cancelled);
    // Partial data is cleaned up.
    let leftovers: Vec<_> = fs::read_dir(bob.downloads())
        .map(|dir| dir.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_with_wrong_and_right_code() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;

    // Both start in `mine` visibility with no group: invisible to each other.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(alice.node.list_devices().is_empty());
    assert!(bob.node.list_devices().is_empty());

    let code = alice.node.pairing_start().unwrap();
    assert_eq!(code.len(), 6);
    assert!(matches!(
        alice.node.pairing_state(),
        PairingState::Hosting { .. }
    ));

    let wrong = if code == "000000" {
        "000001".to_string()
    } else {
        "000000".to_string()
    };
    let err = bob.node.pairing_join(&wrong).await.unwrap_err();
    assert!(
        matches!(err, Error::Pairing(ref reason) if reason.contains("does not match")),
        "{err}"
    );
    assert!(bob.node.list_my_devices().is_empty());
    assert!(alice.node.list_my_devices().is_empty());
    let failed = bob
        .event(|event| match event {
            Event::PairingState(PairingState::Failed { reason }) => Some(reason.clone()),
            _ => None,
        })
        .await;
    assert!(failed.contains("does not match"));

    // The code survives one wrong guess.
    let device = bob.node.pairing_join(&code).await.unwrap();
    assert_eq!(device.id, alice.id());
    assert_eq!(device.name, "Alice");
    assert_eq!(device.trust, Trust::Mine);
    let completed = alice
        .event(|event| match event {
            Event::PairingState(PairingState::Completed { device }) => Some(device.clone()),
            _ => None,
        })
        .await;
    assert_eq!(completed.id, bob.id());
    assert_eq!(completed.name, "Bob");
    assert!(matches!(alice.node.pairing_state(), PairingState::Idle));

    // Still in `mine` visibility, yet they now find each other.
    alice.sees(&bob, Trust::Mine).await;
    bob.sees(&alice, Trust::Mine).await;
    assert_eq!(alice.node.list_my_devices().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn code_is_burned_after_three_wrong_attempts() {
    let hub = MemoryHub::new();
    let alice = Peer::start(&hub, "Alice").await;
    let bob = Peer::start(&hub, "Bob").await;
    let code = alice.node.pairing_start().unwrap();
    let wrong = if code == "111111" { "222222" } else { "111111" };
    for _ in 0..3 {
        assert!(bob.node.pairing_join(wrong).await.is_err());
    }
    assert!(matches!(alice.node.pairing_state(), PairingState::Idle));
    // Even the right code no longer works.
    assert!(bob.node.pairing_join(&code).await.is_err());
    assert!(alice.node.list_my_devices().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn paired_devices_auto_accept_folders_and_text() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;

    let folder = alice.scratch("Trip");
    fs::create_dir_all(folder.join("day 1/raw")).unwrap();
    fs::create_dir_all(folder.join("empty")).unwrap();
    fs::write(folder.join("notes.txt"), "über 東京").unwrap();
    fs::write(folder.join("day 1/a.jpg"), pseudo_random(700_000, 1)).unwrap();
    fs::write(folder.join("day 1/raw/b.raw"), pseudo_random(1_500_000, 2)).unwrap();
    fs::write(folder.join("day 1/raw/zero"), b"").unwrap();
    let single = alice.scratch("single.txt");
    fs::write(&single, b"one more").unwrap();

    // A name clash in the download folder must be resolved, not overwritten.
    fs::create_dir_all(bob.downloads().join("Trip")).unwrap();
    fs::write(bob.downloads().join("Trip/keep.me"), b"precious").unwrap();

    let id = alice
        .node
        .send_files(bob.id(), vec![folder.clone(), single])
        .await
        .unwrap();
    let received = bob.finished(id).await;
    assert_eq!(received.state, TransferState::Done, "{:?}", received.error);
    assert_eq!(alice.finished(id).await.state, TransferState::Done);
    // A network both devices share is not a direct link.
    assert!(!received.direct);
    assert_eq!(received.items[0].kind, ItemKind::Folder);
    assert_eq!(received.items[0].file_count, 4);
    assert_eq!(
        received.saved_paths,
        vec![
            bob.downloads().join("Trip (1)"),
            bob.downloads().join("single.txt")
        ]
    );
    assert_eq!(
        snapshot(&bob.downloads().join("Trip (1)")),
        snapshot(&folder)
    );
    assert_eq!(
        fs::read(bob.downloads().join("Trip/keep.me")).unwrap(),
        b"precious"
    );
    assert_eq!(
        fs::read(bob.downloads().join("single.txt")).unwrap(),
        b"one more"
    );

    // Text, in the other direction.
    let text = "clipboard-ish text ✓\nsecond line".to_string();
    let id = bob.node.send_text(alice.id(), text.clone()).await.unwrap();
    let received = alice.finished(id).await;
    assert_eq!(received.state, TransferState::Done);
    assert_eq!(received.text.as_deref(), Some(text.as_str()));
    assert_eq!(received.items[0].kind, ItemKind::Text);
    assert!(received.saved_paths.is_empty());
    assert_eq!(bob.finished(id).await.state, TransferState::Done);
}

/// Files without a path (Android content URIs) are sent from open handles
/// under the name the caller gives them.
#[tokio::test(flavor = "multi_thread")]
async fn open_handles_are_sent_under_the_given_names() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;

    let big = pseudo_random(2 * 1024 * 1024 + 17, 11);
    let first = alice.scratch("1234");
    let second = alice.scratch("5678");
    fs::write(&first, &big).unwrap();
    fs::write(&second, b"").unwrap();
    let files = vec![
        SendFile {
            name: "holiday photo.jpg".into(),
            file: fs::File::open(&first).unwrap(),
            mtime: Some(1_700_000_000),
        },
        SendFile {
            name: "empty.txt".into(),
            file: fs::File::open(&second).unwrap(),
            mtime: None,
        },
    ];
    // The handles are all the sender needs; the paths may disappear.
    #[cfg(unix)]
    {
        fs::remove_file(&first).unwrap();
        fs::remove_file(&second).unwrap();
    }

    let id = alice.node.send_open_files(bob.id(), files).await.unwrap();
    let sent = alice.node.get_transfer(&id).unwrap();
    assert_eq!(sent.items[0].name, "holiday photo.jpg");
    assert_eq!(sent.bytes_total, big.len() as u64);
    let received = bob.finished(id).await;
    assert_eq!(received.state, TransferState::Done, "{:?}", received.error);
    assert_eq!(alice.finished(id).await.state, TransferState::Done);
    assert_eq!(
        received.saved_paths,
        vec![
            bob.downloads().join("holiday photo.jpg"),
            bob.downloads().join("empty.txt")
        ]
    );
    assert_eq!(fs::read(&received.saved_paths[0]).unwrap(), big);
    assert_eq!(fs::read(&received.saved_paths[1]).unwrap(), b"");

    // Nothing to send, or a file without a name, is refused up front.
    assert!(matches!(
        alice.node.send_open_files(bob.id(), Vec::new()).await,
        Err(Error::InvalidInput(_))
    ));
    let third = alice.scratch("third");
    fs::write(&third, b"x").unwrap();
    let unnamed = SendFile {
        name: String::new(),
        file: fs::File::open(&third).unwrap(),
        mtime: None,
    };
    assert!(matches!(
        alice.node.send_open_files(bob.id(), vec![unnamed]).await,
        Err(Error::InvalidInput(_))
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn mine_visibility_hides_from_and_refuses_strangers() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    let mut carol = Peer::start(&hub, "Carol").await;
    pair(&mut alice, &mut bob).await;

    // Carol is visible to everyone; Alice and Bob stay in `mine`.
    carol.node.set_visibility(Visibility::Everyone);
    alice.sees(&carol, Trust::Stranger).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let seen_by_carol = carol.node.list_devices();
    assert!(!has(&seen_by_carol, alice.id()), "{seen_by_carol:?}");
    assert!(!has(&seen_by_carol, bob.id()), "{seen_by_carol:?}");
    let file = carol.scratch("x.txt");
    fs::write(&file, b"x").unwrap();
    assert!(matches!(
        carol.node.send_files(alice.id(), vec![file.clone()]).await,
        Err(Error::Offline)
    ));

    // Alice can still send to Carol, who has to confirm.
    let mine = alice.scratch("y.txt");
    fs::write(&mine, b"y").unwrap();
    let id = alice.node.send_files(carol.id(), vec![mine]).await.unwrap();
    carol
        .event(|event| matches!(event, Event::IncomingRequest(_)).then_some(()))
        .await;
    carol.node.respond_incoming(id, true).unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Done);

    // Once Alice opens up, Carol sees her, but still as a stranger who must
    // be confirmed.
    alice.node.set_visibility(Visibility::Everyone);
    carol.sees(&alice, Trust::Known).await;
    let id = carol
        .node
        .send_files(alice.id(), vec![file.clone()])
        .await
        .unwrap();
    let request = alice
        .event(|event| match event {
            Event::IncomingRequest(request) => Some(request.clone()),
            _ => None,
        })
        .await;
    assert_ne!(request.peer.trust, Trust::Mine);
    alice.node.respond_incoming(id, false).unwrap();
    assert_eq!(carol.finished(id).await.state, TransferState::Declined);

    // `off`: Alice disappears and refuses everything.
    alice.node.set_visibility(Visibility::Off);
    carol.devices(|devices| !has(devices, alice.id())).await;
    bob.devices(|devices| !has(devices, alice.id())).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn third_device_joins_and_is_removed() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    let mut carol = Peer::start(&hub, "Carol").await;
    pair(&mut alice, &mut bob).await;
    // Carol pairs with Bob; Alice learns about her through group sync.
    pair(&mut bob, &mut carol).await;
    alice.sees(&carol, Trust::Mine).await;
    carol.sees(&alice, Trust::Mine).await;
    let names: Vec<String> = alice
        .node
        .list_my_devices()
        .into_iter()
        .map(|d| d.name)
        .collect();
    assert_eq!(names, ["Bob", "Carol"]);

    // Transfers between the two that never paired directly are auto-accepted.
    let file = carol.scratch("hi.txt");
    fs::write(&file, b"hi").unwrap();
    let id = carol.node.send_files(alice.id(), vec![file]).await.unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Done);

    // Alice removes Bob: everyone converges, Bob ends up unpaired.
    alice.node.remove_device(bob.id()).await.unwrap();
    alice
        .devices(|devices| {
            !devices
                .iter()
                .any(|d| d.id == bob.id() && d.trust == Trust::Mine)
        })
        .await;
    carol
        .devices(|devices| {
            !devices
                .iter()
                .any(|d| d.id == bob.id() && d.trust == Trust::Mine)
        })
        .await;
    let deadline = tokio::time::Instant::now() + WAIT;
    while !bob.node.list_my_devices().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "bob never learned of his removal"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // Alice and Carol still recognise each other (new group secret) while
    // Bob no longer sees them in `mine` mode.
    alice.sees(&carol, Trust::Mine).await;
    carol.sees(&alice, Trust::Mine).await;
    bob.devices(|devices| !has(devices, alice.id()) && !has(devices, carol.id()))
        .await;
    assert!(alice.node.remove_device(bob.id()).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn state_survives_a_restart() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;
    let bob_id = bob.id();

    bob.node.shutdown().await;
    let Peer {
        node, events, dir, ..
    } = bob;
    drop((node, events));
    alice
        .devices(|devices| devices.iter().any(|d| d.id == bob_id && !d.online))
        .await;

    // The profile lock is released by the old node's background tasks.
    let mut restarted = None;
    for _ in 0..100 {
        match Profile::open(ProfileConfig {
            data_dir: Some(dir.path().join("data")),
            ..ProfileConfig::default()
        }) {
            Ok(profile) => {
                drop(profile);
                restarted = Some(());
                break;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    restarted.expect("profile stayed locked");
    let bob = Peer::start_in(&hub, "Bob", dir).await;
    assert_eq!(bob.id(), bob_id);
    alice.sees(&bob, Trust::Mine).await;
    bob.sees(&alice, Trust::Mine).await;
}

/// Size of the files the resume tests interrupt. Each test stops a peer once
/// a few MiB have arrived; the rest must not make it across before the stop
/// lands, which on a fast machine takes more than a few dozen MiB.
const INTERRUPTED_LEN: usize = 256 * 1024 * 1024;
/// Moving that much takes a while on a slow machine (debug build, CI disks).
const INTERRUPTED_WAIT: Duration = Duration::from_secs(180);

/// Stop a peer and wait until its profile lock is free again.
async fn stop(peer: Peer) -> TempDir {
    peer.node.shutdown().await;
    let Peer {
        node, events, dir, ..
    } = peer;
    drop((node, events));
    for _ in 0..100 {
        match Profile::open(ProfileConfig {
            data_dir: Some(dir.path().join("data")),
            ..ProfileConfig::default()
        }) {
            Ok(profile) => {
                drop(profile);
                return dir;
            }
            Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
        }
    }
    panic!("profile stayed locked");
}

#[tokio::test(flavor = "multi_thread")]
async fn interrupted_transfer_continues_after_the_receiver_restarts() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    alice.node.set_visibility(Visibility::Everyone);
    bob.node.set_visibility(Visibility::Everyone);
    alice.sees(&bob, Trust::Stranger).await;
    let bob_id = bob.id();

    let content = pseudo_random(INTERRUPTED_LEN, 11);
    let source = alice.scratch("movie.bin");
    fs::write(&source, &content).unwrap();

    // Bob accepts, then quits the app part way through.
    let first = alice
        .node
        .send_files(bob_id, vec![source.clone()])
        .await
        .unwrap();
    bob.event(|event| matches!(event, Event::IncomingRequest(_)).then_some(()))
        .await;
    bob.node.respond_incoming(first, true).unwrap();
    bob.event(|event| match event {
        Event::TransferUpdated(t) if t.id == first && t.bytes_done >= 4 * 1024 * 1024 => Some(()),
        _ => None,
    })
    .await;
    let dir = stop(bob).await;
    let sent = alice.finished_within(first, INTERRUPTED_WAIT).await;
    assert_eq!(sent.state, TransferState::Failed);
    assert!(sent.resumable);

    // Nothing is visible, but what arrived is kept aside.
    let downloads = dir.path().join("downloads");
    let names: Vec<String> = fs::read_dir(&downloads)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with(".freedrop-r"), "{names:?}");

    // Bob is back. Sending again still needs his consent, then only the
    // rest travels.
    let mut bob = Peer::start_in(&hub, "Bob", dir).await;
    bob.node.set_visibility(Visibility::Everyone);
    alice.devices(|devices| has(devices, bob_id)).await;
    let second = alice.node.resend_transfer(first).await.unwrap();
    bob.event(|event| {
        matches!(event, Event::IncomingRequest(r) if r.transfer.id == second).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        alice.node.get_transfer(&second).unwrap().state,
        TransferState::Waiting
    );
    bob.node.respond_incoming(second, true).unwrap();

    let received = bob.finished_within(second, INTERRUPTED_WAIT).await;
    assert_eq!(received.state, TransferState::Done, "{:?}", received.error);
    assert!(received.resumed_bytes >= 1024 * 1024, "{received:?}");
    assert_eq!(
        received.saved_paths,
        vec![bob.downloads().join("movie.bin")]
    );
    assert_eq!(fs::read(&received.saved_paths[0]).unwrap(), content);
    let sent = alice.finished_within(second, INTERRUPTED_WAIT).await;
    assert_eq!(sent.state, TransferState::Done, "{:?}", sent.error);
    assert_eq!(sent.resumed_bytes, received.resumed_bytes);
    assert_eq!(sent.bytes_done, content.len() as u64);

    // The kept part is gone once the file is complete.
    let names: Vec<_> = fs::read_dir(bob.downloads()).unwrap().collect();
    assert_eq!(names.len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn sending_again_after_the_sender_restarts_continues_too() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;
    let alice_id = alice.id();

    let content = pseudo_random(INTERRUPTED_LEN, 12);
    let source = alice.scratch("backup.bin");
    fs::write(&source, &content).unwrap();
    let first = alice
        .node
        .send_files(bob.id(), vec![source.clone()])
        .await
        .unwrap();
    bob.event(|event| match event {
        Event::TransferUpdated(t) if t.id == first && t.bytes_done >= 4 * 1024 * 1024 => Some(()),
        _ => None,
    })
    .await;
    // Quitting is not cancelling: Bob keeps what arrived.
    let dir = stop(alice).await;
    let received = bob.finished_within(first, INTERRUPTED_WAIT).await;
    assert_eq!(received.state, TransferState::Failed, "{received:?}");
    assert!(received.resumable);

    let mut alice = Peer::start_in(&hub, "Alice", dir).await;
    bob.devices(|devices| has(devices, alice_id)).await;
    let second = alice.node.send_files(bob.id(), vec![source]).await.unwrap();
    let sent = alice.finished_within(second, INTERRUPTED_WAIT).await;
    assert_eq!(sent.state, TransferState::Done, "{:?}", sent.error);
    assert!(sent.resumed_bytes >= 1024 * 1024, "{sent:?}");
    let received = bob.finished_within(second, INTERRUPTED_WAIT).await;
    assert_eq!(fs::read(&received.saved_paths[0]).unwrap(), content);
}

#[tokio::test(flavor = "multi_thread")]
async fn device_removed_while_offline_learns_it_on_return() {
    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;
    let bob_id = bob.id();

    let dir = stop(bob).await;
    alice
        .devices(|devices| devices.iter().any(|d| d.id == bob_id && !d.online))
        .await;
    alice.node.remove_device(bob_id).await.unwrap();
    assert!(alice.node.list_my_devices().is_empty());

    // Bob comes back in `mine` mode, still announcing with the old secret.
    // Alice recognises the stale beacon and tells him.
    let bob = Peer::start_in(&hub, "Bob", dir).await;
    assert_eq!(bob.node.list_my_devices().len(), 1, "bob does not know yet");
    let deadline = tokio::time::Instant::now() + WAIT;
    while !bob.node.list_my_devices().is_empty() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "bob never learned of his removal"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // He is not shown to Alice as a nearby device.
    assert!(!has(&alice.node.list_devices(), bob_id));
}

// ------------------------------------------------------------ hostile sender

mod hostile {
    use freedrop_core::backend::{BiStream, ConnectOptions, Connection, PeerAddr, Transport};
    use freedrop_core::proto::{
        self, EntryKind, Frame, Hello, OfferItem, TransferAnswer, TransferEnd, TransferEntry,
        TransferOffer, TransferResult,
    };
    use freedrop_core::{DeviceKind, Identity};
    use tokio::io::AsyncWriteExt;

    use super::*;

    /// A peer that speaks the protocol by hand, so it can break the rules.
    pub struct Mallory {
        pub conn: Arc<dyn Connection>,
        pub control: BiStream,
        _transport: Arc<QuicTransport>,
    }

    pub async fn connect(victim: &Peer) -> Mallory {
        let identity = Identity::generate();
        let transport =
            QuicTransport::bind(&identity, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)).unwrap();
        let conn = transport
            .connect(
                &[PeerAddr::Quic(victim.addr)],
                ConnectOptions {
                    expected_peer: Some(victim.id()),
                    knock: None,
                },
            )
            .await
            .unwrap();
        let mut control = conn.open_stream().await.unwrap();
        let hello = Hello {
            v_min: 1,
            v_max: 1,
            name: "Mallory".into(),
            kind: DeviceKind::Linux,
            caps: vec![],
        };
        proto::send(&mut control.send, &hello).await.unwrap();
        let _: Hello = proto::recv(&mut control.recv).await.unwrap();
        Mallory {
            conn,
            control,
            _transport: transport,
        }
    }

    /// Offer one folder and have the victim accept it.
    pub async fn offer_folder(
        mallory: &Mallory,
        victim: &mut Peer,
        name: &str,
        total: u64,
    ) -> (BiStream, TransferId) {
        let mut stream = mallory.conn.open_stream().await.unwrap();
        let raw_id: [u8; 16] = rand_id();
        let offer = TransferOffer {
            id: raw_id,
            items: vec![OfferItem {
                name: name.into(),
                kind: ItemKind::Folder,
                size: total,
                files: 1,
            }],
            total_size: total,
            text_preview: None,
            thumbnail: None,
            resume: None,
        };
        proto::send(&mut stream.send, &offer).await.unwrap();
        let id = TransferId::from_bytes(raw_id);
        victim
            .event(|event| {
                matches!(event, Event::IncomingRequest(r) if r.transfer.id == id).then_some(())
            })
            .await;
        victim.node.respond_incoming(id, true).unwrap();
        let answer: TransferAnswer = proto::recv(&mut stream.recv).await.unwrap();
        assert!(answer.accept);
        (stream, id)
    }

    fn rand_id() -> [u8; 16] {
        let mut id = [0u8; 16];
        id.copy_from_slice(&Identity::generate().public_key().as_bytes()[..16]);
        id
    }

    pub struct Sender {
        pub stream: BiStream,
        pub hasher: blake3::Hasher,
        pub entries: u64,
        pub bytes: u64,
    }

    impl Sender {
        pub fn new(stream: BiStream) -> Self {
            Sender {
                stream,
                hasher: blake3::Hasher::new(),
                entries: 0,
                bytes: 0,
            }
        }

        /// Send one entry; write errors are ignored because the victim may
        /// already have hung up.
        pub async fn entry(&mut self, path: &[&str], kind: EntryKind, data: &[u8]) {
            let header = TransferEntry {
                item: 0,
                path: path.iter().map(|s| s.to_string()).collect(),
                kind,
                size: data.len() as u64,
                mtime: None,
                offset: None,
            };
            let wire = Frame::encode(&header).unwrap().to_wire();
            self.hasher.update(&wire);
            self.hasher.update(data);
            self.entries += 1;
            self.bytes += data.len() as u64;
            let _ = self.stream.send.write_all(&wire).await;
            let _ = self.stream.send.write_all(data).await;
        }

        pub async fn end(&mut self, corrupt: bool) -> Option<TransferResult> {
            let mut hash = *self.hasher.finalize().as_bytes();
            if corrupt {
                hash[0] ^= 1;
            }
            let end = TransferEnd {
                hash,
                entries: self.entries,
                bytes: self.bytes,
            };
            let _ = proto::send(&mut self.stream.send, &end).await;
            let _ = self.stream.send.shutdown().await;
            proto::recv(&mut self.stream.recv).await.ok()
        }
    }
}

/// Every file below `root`, relative, with forward slashes. Only lists
/// names (some files, like the profile lock, cannot be read while in use).
fn all_files(root: &Path) -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(root, &path, out);
            } else {
                out.push(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_sender_cannot_leave_the_download_directory() {
    use freedrop_core::proto::EntryKind;

    let hub = MemoryHub::new();
    let mut bob = Peer::start(&hub, "Bob").await;
    bob.node.set_visibility(Visibility::Everyone);
    let before = all_files(bob.dir.path());

    // 1. Plain traversal components abort the transfer.
    for path in [
        vec!["..", "escape.txt"],
        vec!["ok", "..", "..", "escape.txt"],
        vec!["."],
        vec![""],
    ] {
        let mallory = hostile::connect(&bob).await;
        let (stream, id) = hostile::offer_folder(&mallory, &mut bob, "evil", 4).await;
        let mut sender = hostile::Sender::new(stream);
        sender.entry(&[], EntryKind::Dir, b"").await;
        sender.entry(&path, EntryKind::File, b"oops").await;
        let result = sender.end(false).await;
        assert!(!result.is_some_and(|r| r.ok), "{path:?} was accepted");
        let transfer = bob.finished(id).await;
        assert_eq!(transfer.state, TransferState::Failed, "{path:?}");
        assert_eq!(
            all_files(bob.dir.path()),
            before,
            "{path:?} left files behind"
        );
    }

    // 2. Separators, drive letters and device names inside a component are
    //    defused; everything stays below the folder.
    let mallory = hostile::connect(&bob).await;
    let (stream, id) = hostile::offer_folder(&mallory, &mut bob, "../../evil", 12).await;
    let mut sender = hostile::Sender::new(stream);
    sender.entry(&[], EntryKind::Dir, b"").await;
    sender
        .entry(&["../../up.txt"], EntryKind::File, b"aaa")
        .await;
    sender
        .entry(&["..\\..\\win.txt"], EntryKind::File, b"bbb")
        .await;
    sender.entry(&["C:", "CON"], EntryKind::File, b"ccc").await;
    sender.entry(&["/abs/olute"], EntryKind::File, b"ddd").await;
    let result = sender.end(false).await.expect("result");
    assert!(result.ok, "{:?}", result.error);
    let transfer = bob.finished(id).await;
    assert_eq!(transfer.state, TransferState::Done);
    let folder = bob.downloads().join(".._.._evil");
    assert_eq!(transfer.saved_paths, vec![folder.clone()]);
    assert_eq!(
        all_files(&folder),
        [".._.._up.txt", ".._.._win.txt", "C_/_CON", "_abs_olute"]
    );
    let mut expected = before.clone();
    expected.extend(
        all_files(&folder)
            .into_iter()
            .map(|f| format!("downloads/.._.._evil/{f}")),
    );
    expected.sort();
    assert_eq!(all_files(bob.dir.path()), expected);
}

#[tokio::test(flavor = "multi_thread")]
async fn hostile_sender_cannot_exceed_the_offer_or_fake_the_hash() {
    use freedrop_core::proto::EntryKind;

    let hub = MemoryHub::new();
    let mut bob = Peer::start(&hub, "Bob").await;
    bob.node.set_visibility(Visibility::Everyone);

    // More data than offered.
    let mallory = hostile::connect(&bob).await;
    let (stream, id) = hostile::offer_folder(&mallory, &mut bob, "big", 10).await;
    let mut sender = hostile::Sender::new(stream);
    sender.entry(&["a"], EntryKind::File, &[1u8; 8]).await;
    sender.entry(&["b"], EntryKind::File, &[2u8; 3]).await;
    assert!(!sender.end(false).await.is_some_and(|r| r.ok));
    assert_eq!(bob.finished(id).await.state, TransferState::Failed);

    // Correct amount, wrong checksum: nothing may be kept.
    let mallory = hostile::connect(&bob).await;
    let (stream, id) = hostile::offer_folder(&mallory, &mut bob, "tampered", 4).await;
    let mut sender = hostile::Sender::new(stream);
    sender.entry(&["a"], EntryKind::File, b"data").await;
    let result = sender.end(true).await.expect("result");
    assert!(!result.ok);
    let transfer = bob.finished(id).await;
    assert_eq!(transfer.state, TransferState::Failed);
    assert!(transfer.error.unwrap().contains("integrity"));

    // An entry of the wrong kind for its item.
    let mallory = hostile::connect(&bob).await;
    let (stream, id) = hostile::offer_folder(&mallory, &mut bob, "kinds", 4).await;
    let mut sender = hostile::Sender::new(stream);
    sender.entry(&[], EntryKind::Text, b"text").await;
    assert!(!sender.end(false).await.is_some_and(|r| r.ok));
    assert_eq!(bob.finished(id).await.state, TransferState::Failed);

    let leftovers: Vec<_> = fs::read_dir(bob.downloads())
        .map(|dir| dir.map(|e| e.unwrap().file_name()).collect())
        .unwrap_or_default();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn strangers_cannot_connect_in_mine_mode_or_pair_without_a_code() {
    use freedrop_core::Identity;
    use freedrop_core::backend::{ConnectOptions, PeerAddr, Transport};

    let hub = MemoryHub::new();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;

    // Alice is in `mine` mode: a stranger who knows her address and even her
    // device ID gets no TLS certificate, with or without a made-up knock.
    let identity = Identity::generate();
    let transport =
        QuicTransport::bind(&identity, SocketAddr::new(Ipv4Addr::LOCALHOST.into(), 0)).unwrap();
    for knock in [None, Some(vec![0x42u8; 24])] {
        let attempt = transport
            .connect(
                &[PeerAddr::Quic(alice.addr)],
                ConnectOptions {
                    expected_peer: None,
                    knock,
                },
            )
            .await;
        assert!(
            attempt.is_err(),
            "a stranger completed a handshake in mine mode"
        );
    }

    // The paired device still gets through (its knock is valid).
    let text_id = bob
        .node
        .send_text(alice.id(), "still works".into())
        .await
        .unwrap();
    assert_eq!(bob.finished(text_id).await.state, TransferState::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_found_without_an_address_are_asked_for_one() {
    use freedrop_core::backend::{Introducer, PeerAddr};
    use freedrop_core::intro::{Request, Response};

    // Like Bluetooth LE: sightings say who is there but not where.
    let hub = MemoryHub::without_addresses();
    let mut alice = Peer::start(&hub, "Alice").await;
    let mut bob = Peer::start(&hub, "Bob").await;

    // Pairing works through an introduction (the host admits everyone while
    // it shows a code) ...
    pair(&mut alice, &mut bob).await;
    let after_pairing = hub.introductions();
    assert!(after_pairing > 0);

    // ... and so does a transfer in `mine` mode, where both the introduction
    // and the connection after it need a knock of their own.
    let id = bob
        .node
        .send_text(alice.id(), "over the side channel".into())
        .await
        .unwrap();
    assert_eq!(bob.finished(id).await.state, TransferState::Done);
    assert_eq!(alice.finished(id).await.state, TransferState::Done);
    assert!(hub.introductions() > after_pairing);

    // A stranger asking gets nothing in `mine` mode, with or without a
    // made-up knock.
    let stranger = hub.discovery().introducer();
    let ask = async |participant: &str, knock: Option<Vec<u8>>| {
        let addr = PeerAddr::Other {
            transport: "memory".into(),
            address: participant.into(),
        };
        let request = Request {
            knock,
            link: None,
            seal: None,
        };
        let response = stranger.ask(&addr, &request.encode()).await;
        Response::decode(&response.unwrap()).unwrap()
    };
    for participant in ["1", "2"] {
        for knock in [None, Some(vec![0x42u8; 24])] {
            assert_eq!(ask(participant, knock).await, Response::Refused);
        }
    }

    // Visible to everyone, Alice (the first participant) tells where she is,
    // but not in the clear (as FreeDrop 1.1 asks) unless she allows that.
    alice.node.set_visibility(Visibility::Everyone);
    assert_eq!(ask("1", None).await, Response::Refused);
    let mut settings = alice.node.get_settings();
    settings.allow_legacy_peers = true;
    alice.node.set_settings(settings).unwrap();
    assert_eq!(ask("1", None).await, Response::Reachable(vec![alice.addr]));
    assert_eq!(ask("2", None).await, Response::Refused);
}

// ------------------------------------------------------------------ IPv6

async fn start_v6(hub: &MemoryHub, name: &str) -> Peer {
    let dir = tempfile::tempdir().unwrap();
    Peer::start_at(hub, name, dir, Ipv6Addr::LOCALHOST.into()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn pairing_and_transfers_over_ipv6() {
    let hub = MemoryHub::new();
    let mut alice = start_v6(&hub, "Alice").await;
    let mut bob = start_v6(&hub, "Bob").await;
    assert!(alice.addr.is_ipv6() && bob.addr.is_ipv6());
    pair(&mut alice, &mut bob).await;

    let content = pseudo_random(1024 * 1024 + 5, 11);
    let source = alice.scratch("v6.bin");
    fs::write(&source, &content).unwrap();
    let id = alice.node.send_files(bob.id(), vec![source]).await.unwrap();
    let received = bob.finished(id).await;
    assert_eq!(received.state, TransferState::Done, "{:?}", received.error);
    assert_eq!(fs::read(bob.downloads().join("v6.bin")).unwrap(), content);

    let id = bob
        .node
        .send_text(alice.id(), "via ::1".into())
        .await
        .unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Done);
}

#[tokio::test(flavor = "multi_thread")]
async fn ipv6_endpoints_are_introduced() {
    // Found without an address, both on IPv6 only: the introduction has to
    // carry the IPv6 endpoint.
    let hub = MemoryHub::without_addresses();
    let mut alice = start_v6(&hub, "Alice").await;
    let mut bob = start_v6(&hub, "Bob").await;
    pair(&mut alice, &mut bob).await;
    let id = bob
        .node
        .send_text(alice.id(), "introduced over IPv6".into())
        .await
        .unwrap();
    assert_eq!(alice.finished(id).await.state, TransferState::Done);
    assert!(hub.introductions() > 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn connecting_falls_back_to_the_address_that_answers() {
    use freedrop_core::backend::{ConnectOptions, PeerAddr, Transport};

    let hub = MemoryHub::new();
    let alice = start_v6(&hub, "Alice").await;
    alice.node.set_visibility(Visibility::Everyone);

    // A port nobody listens on, ranked the same as Alice's and tried first.
    let dead = std::net::UdpSocket::bind((Ipv6Addr::LOCALHOST, 0))
        .unwrap()
        .local_addr()
        .unwrap();
    let identity = freedrop_core::Identity::generate();
    let transport = QuicTransport::bind(&identity, (Ipv6Addr::LOCALHOST, 0).into()).unwrap();
    let conn = transport
        .connect(
            &[
                PeerAddr::Quic(dead),
                // Not reachable from an IPv6-only socket: skipped.
                PeerAddr::Quic((Ipv4Addr::LOCALHOST, alice.addr.port()).into()),
                // Link-local without a scope: tried on every interface, last.
                PeerAddr::Quic("[fe80::1]:9".parse().unwrap()),
                PeerAddr::Quic(alice.addr),
            ],
            ConnectOptions {
                expected_peer: Some(alice.id()),
                knock: None,
            },
        )
        .await
        .unwrap();
    assert!(conn.remote().starts_with("[::1]:"), "{}", conn.remote());
    conn.close(0, "done");
    transport.shutdown().await;

    // Nothing usable at all is an error right away.
    let only_v4 = [PeerAddr::Quic("127.0.0.1:9".parse().unwrap())];
    let options = ConnectOptions {
        expected_peer: None,
        knock: None,
    };
    assert!(transport.connect(&only_v4, options).await.is_err());
}

// ------------------------------------------------------------ direct link

mod direct_link {
    use std::net::IpAddr;
    use std::sync::Mutex;

    use async_trait::async_trait;
    use freedrop_core::backend::{HostedLink, Introducer, Link, PeerAddr};
    use freedrop_core::intro::{LinkOffer, Request, Response};
    use freedrop_core::link::{LinkCredentials, LinkSecret};

    use super::*;

    /// Pretends to set up a network: everything is on loopback anyway, but
    /// it claims to share no network with anybody, so the nodes have to ask
    /// for a link.
    #[derive(Default)]
    struct FakeLink {
        hosted: Mutex<u32>,
        joined: Mutex<Vec<LinkCredentials>>,
        released: Mutex<u32>,
    }

    #[async_trait]
    impl Link for FakeLink {
        fn name(&self) -> &'static str {
            "fake"
        }
        fn can_host(&self) -> bool {
            true
        }
        fn can_join(&self) -> bool {
            true
        }
        fn on_link(&self, _ip: IpAddr) -> bool {
            false
        }
        fn idle_timeout(&self) -> Duration {
            Duration::from_secs(1)
        }
        async fn host(&self) -> freedrop_core::Result<HostedLink> {
            // Slow enough that the first answer is "pending".
            tokio::time::sleep(Duration::from_millis(600)).await;
            *self.hosted.lock().unwrap() += 1;
            Ok(HostedLink {
                ssid: "DIRECT-fd-Test".into(),
                passphrase: "not a real passphrase".into(),
                address: Ipv4Addr::LOCALHOST,
                prefix: 8,
                frequency: None,
            })
        }
        async fn join(&self, credentials: &LinkCredentials) -> freedrop_core::Result<()> {
            self.joined.lock().unwrap().push(credentials.clone());
            Ok(())
        }
        async fn release(&self) {
            *self.released.lock().unwrap() += 1;
        }
    }

    async fn released(link: &FakeLink) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while *link.released.lock().unwrap() == 0 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "link was never released"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn devices_without_a_common_network_make_one() {
        let hub = MemoryHub::without_addresses();
        let alice_link = Arc::new(FakeLink::default());
        let bob_link = Arc::new(FakeLink::default());
        let mut alice = Peer::start_with(
            &hub,
            "Alice",
            tempfile::tempdir().unwrap(),
            Ipv4Addr::LOCALHOST.into(),
            vec![alice_link.clone()],
        )
        .await;
        let mut bob = Peer::start_with(
            &hub,
            "Bob",
            tempfile::tempdir().unwrap(),
            Ipv4Addr::LOCALHOST.into(),
            vec![bob_link.clone()],
        )
        .await;

        // Bob pairs with Alice: Alice (asked) hosts, Bob joins.
        pair(&mut alice, &mut bob).await;
        assert_eq!(*alice_link.hosted.lock().unwrap(), 1);
        let joined = bob_link.joined.lock().unwrap().clone();
        assert_eq!(joined.len(), 1);
        assert_eq!(joined[0].ssid, "DIRECT-fd-Test");
        assert_eq!(joined[0].endpoint.port(), alice.addr.port());

        // In `mine` mode the link request needs the knock like any other.
        let id = bob
            .node
            .send_text(alice.id(), "across the direct link".into())
            .await
            .unwrap();
        let sent = bob.finished(id).await;
        let received = alice.finished(id).await;
        assert_eq!(sent.state, TransferState::Done);
        assert_eq!(received.state, TransferState::Done);
        // Both sides know the transfer ran over the link.
        assert!(sent.direct && received.direct);

        // A stranger asking for a link gets nothing in `mine` mode.
        let stranger = hub.discovery().introducer();
        let secret = LinkSecret::new();
        let request = Request {
            knock: None,
            link: Some(LinkOffer {
                can_join: true,
                can_host: false,
                key: secret.public(),
            }),
            seal: Some(secret.public()),
        };
        let addr = PeerAddr::Other {
            transport: "memory".into(),
            address: "1".into(),
        };
        let response = stranger.ask(&addr, &request.encode()).await.unwrap();
        assert_eq!(Response::decode(&response).unwrap(), Response::Refused);

        // Once nothing uses it, both sides let go of the link.
        released(&alice_link).await;
        released(&bob_link).await;
    }
}

// ------------------------------------------------------------- clipboard

mod clipboard_sync {
    use freedrop_core::clipboard::{
        ClipboardItem, MIME_PNG, MIME_TEXT, MemoryClipboard, RemoteOffer,
    };
    use freedrop_core::{ClipboardConfig, ClipboardState};

    use super::*;

    /// Start clipboard sync on a peer with an in-memory clipboard.
    fn attach(peer: &Peer) -> MemoryClipboard {
        let clipboard = MemoryClipboard::new();
        peer.node
            .clipboard_start(Arc::new(clipboard.clone()))
            .unwrap();
        clipboard
    }

    async fn offer_on(clipboard: &MemoryClipboard) -> RemoteOffer {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            if let Some(offer) = clipboard.remote_offer() {
                return offer;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no clipboard offer arrived"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn no_offer_on(clipboard: &MemoryClipboard) {
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(clipboard.remote_offer(), None);
    }

    async fn offer_gone(clipboard: &MemoryClipboard) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while clipboard.remote_offer().is_some() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the clipboard offer never went away"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    /// Paste like an application would: on a thread outside the runtime.
    async fn paste(clipboard: &MemoryClipboard, mime: &'static str) -> Option<Vec<u8>> {
        let clipboard = clipboard.clone();
        tokio::task::spawn_blocking(move || clipboard.paste(mime))
            .await
            .unwrap()
            .unwrap()
    }

    fn text(value: &str) -> Vec<ClipboardItem> {
        vec![ClipboardItem::text(value)]
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn copy_is_announced_and_fetched_only_on_paste() {
        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;
        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);
        assert_eq!(alice.node.clipboard_status().state, ClipboardState::Running);
        assert_eq!(
            alice.node.clipboard_status().backend.as_deref(),
            Some("memory")
        );

        bob_clip.copy(text("bob's own"));
        // Bob's copy reaches Alice as an offer too; wait for it so the two
        // directions do not race below.
        offer_on(&alice_clip).await;

        let picture = pseudo_random(300_000, 9);
        alice_clip.copy(vec![
            ClipboardItem::text("hello bob"),
            ClipboardItem::png(picture.clone()),
        ]);
        let offer = offer_on(&bob_clip).await;
        assert_eq!(offer.from, alice.id());
        let kinds: Vec<(&str, u64)> = offer
            .kinds
            .iter()
            .map(|k| (k.mime.as_str(), k.size))
            .collect();
        assert_eq!(kinds, [(MIME_TEXT, 9), (MIME_PNG, 300_000)]);
        assert_eq!(bob_clip.available(), [MIME_TEXT, MIME_PNG]);

        // Announced, but no content has moved yet.
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(bob_clip.fetch_count(), 0);
        assert_eq!(alice.node.clipboard_status().last_sync_at, None);
        assert_eq!(bob.node.clipboard_status().last_sync_at, None);

        // Pasting fetches exactly what is pasted.
        assert_eq!(paste(&bob_clip, MIME_TEXT).await.unwrap(), b"hello bob");
        assert_eq!(bob_clip.fetch_count(), 1);
        assert!(alice.node.clipboard_status().last_sync_at.is_some());
        assert!(bob.node.clipboard_status().last_sync_at.is_some());
        assert_eq!(paste(&bob_clip, MIME_PNG).await.unwrap(), picture);

        // And the other direction.
        bob_clip.copy(text("hello alice"));
        let offer = offer_on(&alice_clip).await;
        assert_eq!(offer.from, bob.id());
        assert_eq!(paste(&alice_clip, MIME_TEXT).await.unwrap(), b"hello alice");
        // Bob copied locally, so Alice's earlier offer no longer shadows it.
        assert_eq!(bob_clip.remote_offer(), None);
        assert_eq!(paste(&bob_clip, MIME_TEXT).await.unwrap(), b"hello alice");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn offers_expire_and_local_content_comes_back() {
        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;
        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);
        alice
            .node
            .set_clipboard_config(ClipboardConfig {
                ttl_secs: 2,
                ..ClipboardConfig::default()
            })
            .unwrap();
        assert!(
            alice
                .node
                .set_clipboard_config(ClipboardConfig {
                    ttl_secs: 121,
                    ..ClipboardConfig::default()
                })
                .is_err()
        );
        // Bob has something of his own that is never synced (sync is off
        // while he copies it).
        let mut settings = bob.node.get_settings();
        settings.clipboard_sync = false;
        bob.node.set_settings(settings.clone()).unwrap();
        bob_clip.copy(text("bob's own"));
        settings.clipboard_sync = true;
        bob.node.set_settings(settings).unwrap();

        alice_clip.copy(text("short lived"));
        offer_on(&bob_clip).await;
        assert_eq!(bob_clip.available(), [MIME_TEXT]);
        offer_gone(&bob_clip).await;
        // After expiry a paste yields Bob's own content, without any fetch.
        assert_eq!(paste(&bob_clip, MIME_TEXT).await.unwrap(), b"bob's own");
        assert_eq!(bob_clip.fetch_count(), 0);

        // A paste that races the expiry is refused by the copier.
        alice_clip.copy(text("again"));
        let offer = offer_on(&bob_clip).await;
        tokio::time::sleep(Duration::from_millis(2300)).await;
        let late = {
            let bob_clip = bob_clip.clone();
            tokio::task::spawn_blocking(move || {
                use freedrop_core::clipboard::ClipboardBackend;
                // Put the expired offer back to simulate the race.
                bob_clip.offer(offer).unwrap();
                bob_clip.paste(MIME_TEXT)
            })
            .await
            .unwrap()
        };
        assert!(late.is_err(), "expired content was still served");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn synced_content_is_not_echoed_back() {
        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;
        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);

        alice_clip.copy(text("ping"));
        offer_on(&bob_clip).await;
        // Placing the offer on Bob's clipboard is not a local copy.
        no_offer_on(&alice_clip).await;
        assert_eq!(paste(&bob_clip, MIME_TEXT).await.unwrap(), b"ping");
        // A clipboard manager on Bob's side re-publishes what was pasted.
        bob_clip.copy(text("ping"));
        no_offer_on(&alice_clip).await;
        // Genuinely new content does travel.
        bob_clip.copy(text("pong"));
        offer_on(&alice_clip).await;
        assert_eq!(paste(&alice_clip, MIME_TEXT).await.unwrap(), b"pong");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn sensitive_and_oversized_content_is_not_synced() {
        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;
        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);

        // Marked private by the source application.
        alice_clip.copy_sensitive(text("hunter2"));
        no_offer_on(&bob_clip).await;

        // A private copy also takes back what was announced before.
        alice_clip.copy(text("public"));
        offer_on(&bob_clip).await;
        alice_clip.copy_sensitive(text("hunter2"));
        offer_gone(&bob_clip).await;

        // Larger than the sender's limit.
        let limit = ClipboardConfig {
            max_bytes: 4096,
            ..ClipboardConfig::default()
        };
        alice.node.set_clipboard_config(limit).unwrap();
        alice_clip.copy(vec![ClipboardItem::png(pseudo_random(5000, 1))]);
        no_offer_on(&bob_clip).await;
        alice_clip.copy(text("small enough"));
        offer_on(&bob_clip).await;

        // Larger than the receiver's limit.
        alice
            .node
            .set_clipboard_config(ClipboardConfig::default())
            .unwrap();
        bob.node.set_clipboard_config(limit).unwrap();
        alice_clip.copy(vec![ClipboardItem::png(pseudo_random(5000, 2))]);
        // The earlier offer from Alice is void, the new one is not taken.
        offer_gone(&bob_clip).await;
        no_offer_on(&bob_clip).await;
        assert!(
            bob.node
                .set_clipboard_config(ClipboardConfig {
                    max_bytes: 10,
                    ..limit
                })
                .is_err()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn strangers_are_neither_told_nor_served() {
        use freedrop_core::clipboard::OfferedKind;
        use freedrop_core::proto::{self, ClipboardAnnounce, ClipboardData, ClipboardFetch};

        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        let carol = Peer::start(&hub, "Carol").await;
        pair(&mut alice, &mut bob).await;
        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);
        let carol_clip = attach(&carol);
        // Everyone can see and reach everyone.
        for peer in [&alice, &bob, &carol] {
            peer.node.set_visibility(Visibility::Everyone);
        }
        alice.sees(&carol, Trust::Stranger).await;
        carol.sees(&alice, Trust::Stranger).await;

        alice_clip.copy(text("for my devices only"));
        offer_on(&bob_clip).await;
        no_offer_on(&carol_clip).await;
        carol_clip.copy(text("spam"));
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(alice_clip.remote_offer().map(|o| o.from), None);

        // A stranger that speaks the protocol by hand gets nowhere either.
        let mut mallory = hostile::connect(&alice).await;
        let announce = ClipboardAnnounce {
            id: [9; 16],
            kinds: vec![OfferedKind {
                mime: MIME_TEXT.into(),
                size: 4,
            }],
            time: 1,
            ttl_ms: 60_000,
        };
        proto::send(&mut mallory.control.send, &announce)
            .await
            .unwrap();
        no_offer_on(&alice_clip).await;
        let mut stream = mallory.conn.open_stream().await.unwrap();
        let fetch = ClipboardFetch {
            id: [9; 16],
            mime: MIME_TEXT.into(),
        };
        proto::send(&mut stream.send, &fetch).await.unwrap();
        let reply = proto::recv::<_, ClipboardData>(&mut stream.recv).await;
        assert!(
            matches!(reply, Err(Error::Remote { ref code, .. }) if code == "not_accepting"),
            "{reply:?}"
        );
        // Bob, a member, still pastes fine.
        assert_eq!(
            paste(&bob_clip, MIME_TEXT).await.unwrap(),
            b"for my devices only"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_switch_and_status_work() {
        let hub = MemoryHub::new();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;

        let status = alice.node.clipboard_status();
        assert_eq!(status.state, ClipboardState::Stopped);
        assert!(status.supported);
        alice
            .node
            .clipboard_mark_unsupported("no data-control protocol");
        let status = alice.node.clipboard_status();
        assert_eq!(status.state, ClipboardState::Unsupported);
        assert!(!status.supported);
        assert_eq!(status.reason.as_deref(), Some("no data-control protocol"));

        let alice_clip = attach(&alice);
        let bob_clip = attach(&bob);
        assert!(
            alice
                .node
                .clipboard_start(Arc::new(MemoryClipboard::new()))
                .is_err()
        );
        assert_eq!(alice.node.clipboard_status().state, ClipboardState::Running);

        // Bob switches clipboard sharing off: he neither receives ...
        let mut settings = bob.node.get_settings();
        assert!(settings.clipboard_sync, "sharing is on by default");
        settings.clipboard_sync = false;
        bob.node.set_settings(settings.clone()).unwrap();
        assert!(!bob.node.clipboard_status().enabled);
        alice_clip.copy(text("anyone?"));
        no_offer_on(&bob_clip).await;
        // ... nor announces.
        bob_clip.copy(text("private"));
        no_offer_on(&alice_clip).await;

        // Switching off while an offer is shown takes it away again.
        settings.clipboard_sync = true;
        bob.node.set_settings(settings.clone()).unwrap();
        alice_clip.copy(text("now you see me"));
        offer_on(&bob_clip).await;
        settings.clipboard_sync = false;
        bob.node.set_settings(settings).unwrap();
        offer_gone(&bob_clip).await;

        alice.node.clipboard_stop();
        assert_eq!(alice.node.clipboard_status().state, ClipboardState::Stopped);
    }
}

// ------------------------------------------------- side channel security

/// The Bluetooth-style introduction with someone in the middle
/// (`docs/SECURITY-TRANSPORT.md`): answers are sealed to the asker and signed
/// by the device it expects; knocks are bound to the asker's key; plain
/// answers are only taken from devices that predate protocol version 2.
mod side_channel_security {
    use std::sync::Mutex;

    use freedrop_core::Identity;
    use freedrop_core::intro::{self, Request, Response};
    use freedrop_core::memory::IntroductionTap;

    use super::*;

    /// Status byte of a sealed answer.
    const SEALED: u8 = 2;

    /// Forwards everything as it is and keeps a copy.
    #[derive(Default)]
    struct Recorder(Mutex<Vec<(Vec<u8>, Vec<u8>)>>);

    impl IntroductionTap for Recorder {
        fn relay(&self, request: &[u8], forward: &dyn Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
            let answer = forward(request);
            self.0
                .lock()
                .unwrap()
                .push((request.to_vec(), answer.clone()));
            answer
        }
    }

    /// Rewrites each request before forwarding it and reports what the
    /// asked device answered to the rewritten one.
    struct Rewriter<F>(F, Mutex<Vec<Vec<u8>>>);

    impl<F: Fn(Request) -> Request + Send + Sync> IntroductionTap for Rewriter<F> {
        fn relay(&self, request: &[u8], forward: &dyn Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
            let rewritten = (self.0)(Request::decode(request).unwrap());
            let answer = forward(&rewritten.encode());
            self.1.lock().unwrap().push(answer.clone());
            answer
        }
    }

    /// Answers by itself, never asking the real device.
    struct Impostor(Identity, SocketAddr);

    impl IntroductionTap for Impostor {
        fn relay(&self, request: &[u8], _forward: &dyn Fn(&[u8]) -> Vec<u8>) -> Vec<u8> {
            let request = Request::decode(request).unwrap();
            let answer = Response::Reachable(vec![self.1]);
            match request.seal {
                Some(key) => intro::seal_response(&answer, &key, &self.0).unwrap(),
                None => answer.encode(),
            }
        }
    }

    fn allow_legacy(peer: &Peer, allow: bool) {
        let mut settings = peer.node.get_settings();
        settings.allow_legacy_peers = allow;
        peer.node.set_settings(settings).unwrap();
    }

    async fn failed_send(from: &mut Peer, to: &Peer) -> String {
        let id = from
            .node
            .send_text(to.id(), "should not arrive".into())
            .await
            .unwrap();
        let transfer = from.finished(id).await;
        assert_eq!(transfer.state, TransferState::Failed);
        transfer.error.unwrap_or_default()
    }

    async fn pair_without_addresses() -> (MemoryHub, Peer, Peer) {
        let hub = MemoryHub::without_addresses();
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        pair(&mut alice, &mut bob).await;
        (hub, alice, bob)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn answers_are_sealed_and_show_nothing_in_the_clear() {
        let (hub, mut alice, mut bob) = pair_without_addresses().await;
        let recorder = Arc::new(Recorder::default());
        hub.tap(recorder.clone());

        let id = bob
            .node
            .send_text(alice.id(), "through the tap".into())
            .await
            .unwrap();
        assert_eq!(bob.finished(id).await.state, TransferState::Done);
        assert_eq!(alice.finished(id).await.state, TransferState::Done);

        let seen = recorder.0.lock().unwrap().clone();
        assert!(!seen.is_empty());
        let port = alice.addr.port().to_be_bytes();
        let endpoint = [127, 0, 0, 1, port[0], port[1]];
        for (request, answer) in &seen {
            // Every request carries a sealing key, every answer is sealed.
            assert!(Request::decode(request).unwrap().seal.is_some());
            assert_eq!(answer[1], SEALED, "plain answer: {answer:?}");
            assert!(!answer.windows(6).any(|w| w == endpoint));
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_knock_cannot_be_moved_to_another_key() {
        let (hub, alice, mut bob) = pair_without_addresses().await;
        // Takes Bob's knock (good for Alice's group) and swaps in its own
        // key, so that the answer would be sealed to it.
        let mallory = freedrop_core::link::LinkSecret::new();
        let mallory_key = mallory.public();
        let rewriter = Arc::new(Rewriter(
            move |mut request: Request| {
                request.seal = Some(mallory_key);
                request
            },
            Mutex::new(Vec::new()),
        ));
        hub.tap(rewriter.clone());

        failed_send(&mut bob, &alice).await;
        let answers = rewriter.1.lock().unwrap().clone();
        assert!(!answers.is_empty());
        for answer in answers {
            assert_eq!(Response::decode(&answer).unwrap(), Response::Refused);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stripped_answer_from_a_current_device_is_refused() {
        let hub = MemoryHub::without_addresses();
        let alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        alice.node.set_visibility(Visibility::Everyone);
        // Alice still answers older devices, so the stripped request below
        // gets a plain answer instead of a refusal.
        allow_legacy(&alice, true);
        bob.sees(&alice, Trust::Stranger).await;
        // Drops the sealing key, so Alice answers in the clear (as she
        // would to an older device), and passes that on.
        let rewriter = Arc::new(Rewriter(
            |mut request: Request| {
                request.seal = None;
                request
            },
            Mutex::new(Vec::new()),
        ));
        hub.tap(rewriter.clone());

        let error = failed_send(&mut bob, &alice).await;
        assert!(error.contains("not sealed"), "{error}");
        assert!(
            rewriter
                .1
                .lock()
                .unwrap()
                .iter()
                .any(|answer| answer[1] != SEALED),
            "Alice should have answered in the clear"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_impostor_cannot_answer_for_a_device() {
        let hub = MemoryHub::without_addresses();
        let alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        alice.node.set_visibility(Visibility::Everyone);
        bob.sees(&alice, Trust::Stranger).await;
        // A properly sealed, properly signed answer - by the wrong device.
        hub.tap(Arc::new(Impostor(
            Identity::generate(),
            "127.0.0.1:9".parse().unwrap(),
        )));
        let error = failed_send(&mut bob, &alice).await;
        assert!(error.contains("another device"), "{error}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn older_devices_work_unless_refused() {
        // Everybody looks like FreeDrop 1.1: plain requests, plain answers.
        let hub = MemoryHub::without_addresses();
        hub.announce_proto(1);
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        alice.node.set_visibility(Visibility::Everyone);
        bob.sees(&alice, Trust::Stranger).await;
        let rewriter = Arc::new(Rewriter(
            |mut request: Request| {
                request.seal = None;
                request
            },
            Mutex::new(Vec::new()),
        ));
        hub.tap(rewriter);

        // Refused by default: the asker says why, before sending anything.
        let asked = hub.introductions();
        let error = failed_send(&mut bob, &alice).await;
        assert!(error.contains("older FreeDrop"), "{error}");
        assert_eq!(hub.introductions(), asked, "nothing should have been sent");

        // Allowed on both sides when the user wants it.
        allow_legacy(&alice, true);
        allow_legacy(&bob, true);
        let id = bob
            .node
            .send_text(alice.id(), "from an old friend".into())
            .await
            .unwrap();
        alice
            .event(|event| match event {
                Event::IncomingRequest(request) => Some(request.transfer.id),
                _ => None,
            })
            .await;
        alice.node.respond_incoming(id, true).unwrap();
        assert_eq!(bob.finished(id).await.state, TransferState::Done);

        // The asked device refuses plain requests unless allowed.
        allow_legacy(&alice, false);
        let stranger = hub.discovery().introducer();
        let addr = freedrop_core::backend::PeerAddr::Other {
            transport: "memory".into(),
            address: "1".into(),
        };
        use freedrop_core::backend::Introducer;
        let plain = Request::default();
        let answer = stranger.ask(&addr, &plain.encode()).await.unwrap();
        assert_eq!(Response::decode(&answer).unwrap(), Response::Refused);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn older_paired_devices_are_still_introduced() {
        // In `mine` mode a FreeDrop 1.1 device only verifies plain knocks;
        // a route to it must not use a bound one.
        let hub = MemoryHub::without_addresses();
        hub.announce_proto(1);
        let mut alice = Peer::start(&hub, "Alice").await;
        let mut bob = Peer::start(&hub, "Bob").await;
        allow_legacy(&alice, true);
        allow_legacy(&bob, true);
        pair(&mut alice, &mut bob).await;
        let recorder = Arc::new(Recorder::default());
        hub.tap(recorder.clone());
        let id = bob
            .node
            .send_text(alice.id(), "the old way".into())
            .await
            .unwrap();
        assert_eq!(bob.finished(id).await.state, TransferState::Done);
        for (request, _) in recorder.0.lock().unwrap().iter() {
            let request = Request::decode(request).unwrap();
            assert!(request.seal.is_none() && request.knock.is_some());
        }

        // Refused up front when the user wants nothing to do with them.
        allow_legacy(&bob, false);
        let asked = hub.introductions();
        let error = failed_send(&mut bob, &alice).await;
        assert!(error.contains("older FreeDrop"), "{error}");
        assert_eq!(hub.introductions(), asked, "nothing should have been sent");
    }
}
