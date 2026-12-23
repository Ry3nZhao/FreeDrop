//! FreeDrop's AirDrop adapter (`freedrop-proto-airdrop`) against this
//! service's control server, on a fake card: the card is taken while the
//! adapter needs it, `awdl0` is used once it is up, and it is let go.

use std::io;
use std::net::Ipv6Addr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_core::DeviceKind;
use freedrop_core::external::{
    ExternalHost, ExternalIncoming, ExternalPeer, ExternalProtocol, IncomingSink, Presence,
    ProtocolId, ProtocolState,
};
use freedrop_proto_airdrop::{AirDrop, AirDropConfig, Interface, ServiceLink};

use crate::protocol::{self as ctl, ConnectError, Mode, RadioState};
use crate::server::serve;
use crate::service::Service;
use crate::service::tests::Fake;

/// Connects the adapter straight to a [`Service`]; its `awdl0` is loopback.
struct Direct {
    service: Option<Arc<Service<Arc<Fake>>>>,
    resolved: Mutex<Vec<u32>>,
}

#[async_trait]
impl ServiceLink for Direct {
    async fn connect(&self) -> Result<Box<dyn ctl::Stream>, ConnectError> {
        let Some(service) = &self.service else {
            return Err(ConnectError::NotRunning);
        };
        let (client, server) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(service.clone(), server));
        Ok(Box::new(client))
    }
    fn resolve(&self, interface_index: u32, address: &str) -> io::Result<(Ipv6Addr, u32)> {
        assert_eq!(address, "02:00:00:00:00:01");
        self.resolved.lock().unwrap().push(interface_index);
        Ok((Ipv6Addr::LOCALHOST, 0))
    }
    fn not_running(&self) -> String {
        "the FreeDrop AirDrop component is not installed".into()
    }
}

#[derive(Default)]
struct Host {
    states: Mutex<Vec<ProtocolState>>,
}

#[async_trait]
impl ExternalHost for Host {
    fn peer_found(&self, _peer: ExternalPeer) {}
    fn peer_lost(&self, _protocol: ProtocolId, _key: &str) {}
    fn state(&self, protocol: ProtocolId, state: ProtocolState) {
        assert_eq!(protocol, ProtocolId::AirDrop);
        self.states.lock().unwrap().push(state);
    }
    async fn incoming(&self, _request: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
        None
    }
}

impl Host {
    fn last(&self) -> Option<ProtocolState> {
        self.states.lock().unwrap().last().cloned()
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    for _ in 0..500 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("timed out waiting until {what}");
}

fn adapter(link: Arc<Direct>, dir: &std::path::Path) -> AirDrop {
    let mut config = AirDropConfig::new(dir.to_path_buf());
    config.interface = Interface::Service(link);
    config.port = 0;
    config.mdns = false;
    AirDrop::new(config)
}

fn everyone() -> Presence {
    Presence::Everyone {
        name: "Desk".into(),
        kind: DeviceKind::Windows,
        until: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_card_is_taken_while_needed_and_given_back_when_switched_off() {
    let fake = Arc::new(Fake::default());
    let service = Service::start(fake.clone(), Mode::OnDemand).await;
    let link = Arc::new(Direct {
        service: Some(service.clone()),
        resolved: Mutex::default(),
    });
    let dir = tempfile::tempdir().unwrap();
    let airdrop = adapter(link.clone(), dir.path());
    let host = Arc::new(Host::default());
    airdrop.start(host.clone()).await.unwrap();

    // Running, but nothing needs the card yet.
    until("ready", || host.last() == Some(ProtocolState::Ready)).await;
    assert_eq!(service.state(), RadioState::Windows);
    assert_eq!(fake.takes.load(Ordering::SeqCst), 0);

    // Visible to everyone: the card is taken and AirDrop receives on awdl0.
    airdrop.set_presence(everyone()).await;
    until("receiving", || airdrop.receiving_addr().is_some()).await;
    assert_eq!(service.state(), RadioState::Up);
    assert_eq!(service.lease_count(), 1);
    assert_eq!(*link.resolved.lock().unwrap(), [42]);
    assert!(
        host.states
            .lock()
            .unwrap()
            .contains(&ProtocolState::Starting)
    );
    assert_eq!(host.last(), Some(ProtocolState::Ready));

    // Hidden again: the lease goes (the service gives the card back after
    // its idle time) and so does the receiver.
    airdrop.set_presence(Presence::Hidden).await;
    until("released", || service.lease_count() == 0).await;
    assert!(airdrop.receiving_addr().is_none());

    // The send sheet: leased again, on the radio that is still up.
    airdrop.set_browsing(true).await;
    until("leased to send", || service.lease_count() == 1).await;
    assert_eq!(fake.takes.load(Ordering::SeqCst), 1);

    // Switched off: the card goes back to Windows straight away.
    airdrop.shutdown().await;
    until("given back", || service.state() == RadioState::Windows).await;
    assert_eq!(fake.give_backs.load(Ordering::SeqCst), 1);
    assert_eq!(service.lease_count(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_failed_take_is_shown_and_not_retried_until_asked_again() {
    let fake = Arc::new(Fake::default());
    fake.fail_radio.store(true, Ordering::SeqCst);
    let service = Service::start(fake.clone(), Mode::OnDemand).await;
    let link = Arc::new(Direct {
        service: Some(service.clone()),
        resolved: Mutex::default(),
    });
    let dir = tempfile::tempdir().unwrap();
    let airdrop = adapter(link, dir.path());
    let host = Arc::new(Host::default());
    airdrop.start(host.clone()).await.unwrap();
    until("ready", || host.last() == Some(ProtocolState::Ready)).await;

    airdrop.set_browsing(true).await;
    until("degraded", || {
        matches!(host.last(), Some(ProtocolState::Degraded { reason }) if reason.contains("2 MiB"))
    })
    .await;
    assert_eq!(fake.takes.load(Ordering::SeqCst), 1);
    // Taking swaps the driver: no retry on its own.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(fake.takes.load(Ordering::SeqCst), 1);

    // The sheet closed and opened again: one more try, which works.
    fake.fail_radio.store(false, Ordering::SeqCst);
    airdrop.set_browsing(false).await;
    airdrop.set_browsing(true).await;
    until("up", || service.state() == RadioState::Up).await;
    until("ready again", || host.last() == Some(ProtocolState::Ready)).await;
    assert_eq!(fake.takes.load(Ordering::SeqCst), 2);
    airdrop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn without_the_service_the_reason_is_shown() {
    let link = Arc::new(Direct {
        service: None,
        resolved: Mutex::default(),
    });
    let dir = tempfile::tempdir().unwrap();
    let airdrop = adapter(link, dir.path());
    let host = Arc::new(Host::default());
    airdrop.start(host.clone()).await.unwrap();
    until("unavailable", || {
        host.last()
            == Some(ProtocolState::Unavailable {
                reason: "the FreeDrop AirDrop component is not installed".into(),
            })
    })
    .await;
    airdrop.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_client_that_comes_later_finds_the_running_awdl() {
    let fake = Arc::new(Fake::default());
    let service = Service::start(fake.clone(), Mode::OnDemand).await;
    let link = Arc::new(Direct {
        service: Some(service.clone()),
        resolved: Mutex::default(),
    });
    let dir = tempfile::tempdir().unwrap();
    let first = adapter(link.clone(), dir.path());
    first.start(Arc::new(Host::default())).await.unwrap();
    first.set_browsing(true).await;
    until("up", || service.state() == RadioState::Up).await;

    // Up before it subscribed: it learns the interface from the subscription.
    let later_dir = tempfile::tempdir().unwrap();
    let later = adapter(link.clone(), later_dir.path());
    later.start(Arc::new(Host::default())).await.unwrap();
    later.set_presence(everyone()).await;
    until("receiving", || later.receiving_addr().is_some()).await;
    assert_eq!(fake.takes.load(Ordering::SeqCst), 1);
    assert_eq!(service.lease_count(), 2);
    later.shutdown().await;
    first.shutdown().await;
}
