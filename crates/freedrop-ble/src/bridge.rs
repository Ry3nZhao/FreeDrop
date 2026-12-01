//! Backend for platforms where the radio is driven from outside this crate.
//!
//! On Android the Bluetooth API is only reachable from the Java side of the
//! application. [`BridgedDiscovery`] holds everything that does not depend
//! on that: what to advertise, what was heard, when a device counts as gone.
//! The application supplies a [`Radio`] that carries the two commands across
//! (advertise this payload, scan or do not) and reports back through the
//! [`RadioSink`] it is given.
//!
//! The radio also carries the GATT exchange of [`crate::gatt`]: while it
//! advertises it accepts connections and passes what clients write and read
//! to the sink, and it connects out when asked to ([`Radio::exchange`]).
//!
//! The radio is expected to follow its commands as well as it can and to
//! keep doing so on its own: if Bluetooth is switched off or a permission is
//! missing it reports that through the sink and resumes when the obstacle is
//! gone, without being told again.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use freedrop_core::backend::{Announcement, Discovery, DiscoveryEvent, Introducer};
use freedrop_core::{Error, Result};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::AdvertisingStatus;
use crate::advert::Advert;
use crate::gatt::{BleIntroducer, Exchanges, GattClient};
use crate::tracker::{self, Reception, ScanState, lock};

/// The platform's Bluetooth LE advertiser and scanner.
///
/// Both commands state what is wanted from now on and return without
/// waiting for the radio; the outcome arrives through the [`RadioSink`]. An
/// error means the command could not be delivered at all.
pub trait Radio: Send + Sync + 'static {
    /// Called once, before any command: where to report to.
    fn attach(&self, sink: RadioSink);

    /// Advertise `payload` as manufacturer specific data under
    /// [`crate::advert::COMPANY_ID`], replacing what was advertised before.
    /// `None` stops advertising.
    fn advertise(&self, payload: Option<&[u8]>) -> std::result::Result<(), String>;

    /// Scan for advertisements whose manufacturer data under
    /// [`crate::advert::COMPANY_ID`] starts with [`crate::advert::MAGIC`],
    /// or stop scanning.
    fn scan(&self, on: bool) -> std::result::Result<(), String>;

    /// Connect to the device at `address`, write `written` to the FreeDrop
    /// characteristic ([`crate::gatt`]), read the characteristic back and
    /// disconnect. Blocks, and gives up on its own after a few seconds.
    fn exchange(&self, _address: u64, _written: &[u8]) -> std::result::Result<Vec<u8>, String> {
        Err("this radio cannot connect to other devices".into())
    }

    /// Whether advertisements from `address` accept connections, if known.
    fn connectable(&self, _address: u64) -> Option<bool> {
        None
    }

    /// Addresses recently seen advertising [`crate::gatt::SERVICE_UUID`],
    /// nearest first.
    fn servers(&self) -> Vec<u64> {
        Vec::new()
    }
}

/// The radio as the client half of [`crate::gatt`].
struct RadioClient(Arc<dyn Radio>);

impl GattClient for RadioClient {
    fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String> {
        self.0.exchange(address, written)
    }

    fn connectable(&self, address: u64) -> Option<bool> {
        self.0.connectable(address)
    }

    fn servers(&self) -> Vec<u64> {
        self.0.servers()
    }
}

struct Shared {
    scan: Arc<ScanState>,
    exchanges: Arc<Exchanges>,
    advertising: Mutex<AdvertisingStatus>,
    scanning: AtomicBool,
    /// Where receptions go while discovery is started.
    receptions: Mutex<Option<mpsc::UnboundedSender<Reception>>>,
}

/// How the radio reports to its [`BridgedDiscovery`]. Cheap to clone; every
/// method may be called from any thread and never blocks.
#[derive(Clone)]
pub struct RadioSink(Arc<Shared>);

impl RadioSink {
    /// An advertisement matching the scan filter was received: the
    /// manufacturer data without the company ID, and the sender's address.
    pub fn received(&self, payload: &[u8], address: u64) {
        if let Some(receptions) = lock(&self.0.receptions).as_ref() {
            let _ = receptions.send((payload.to_vec(), address));
        }
    }

    /// What became of the payload last handed to [`Radio::advertise`].
    pub fn advertising(&self, status: AdvertisingStatus) {
        // Reports lag behind commands. One about an advertisement that was
        // withdrawn in the meantime says nothing about the present, and
        // neither does "off" while one is wanted: the radio has not got to
        // the command yet and will report again when it has.
        let wanted = lock(&self.0.scan.own).is_some();
        let status = match (wanted, status) {
            (true, AdvertisingStatus::Off) => return,
            (true, status) => status,
            (false, _) => AdvertisingStatus::Off,
        };
        let mut current = lock(&self.0.advertising);
        if *current != status {
            match &status {
                AdvertisingStatus::Failed(reason) => {
                    warn!("Bluetooth advertising failed: {reason}")
                }
                other => debug!("advertising: {other:?}"),
            }
            *current = status;
        }
    }

    /// Is the scanner running?
    pub fn scanning(&self, on: bool) {
        if self.0.scanning.swap(on, Ordering::SeqCst) != on {
            debug!("scanning: {on}");
        }
    }

    /// A connected device wrote `bytes` at `offset` of the FreeDrop
    /// characteristic. `client` names the connection. Returns whether the
    /// write is to be acknowledged or rejected.
    pub fn written(&self, client: &str, offset: usize, bytes: &[u8]) -> bool {
        self.0.exchanges.written(client, offset, bytes)
    }

    /// A connected device reads the FreeDrop characteristic from `offset`:
    /// the bytes to send it.
    pub fn read(&self, client: &str, offset: usize) -> Vec<u8> {
        self.0.exchanges.read(client, offset)
    }

    /// The connection named `client` ended.
    pub fn gone(&self, client: &str) {
        self.0.exchanges.gone(client);
    }
}

/// Bluetooth LE implementation of [`Discovery`] on top of a [`Radio`].
pub struct BridgedDiscovery {
    shared: Arc<Shared>,
    radio: Arc<dyn Radio>,
    events: Mutex<Option<mpsc::Sender<DiscoveryEvent>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl BridgedDiscovery {
    /// Prepare the backend. The radio gets its sink right away and its first
    /// command with [`Discovery::start`] or [`Discovery::announce`].
    pub fn with_radio(radio: Arc<dyn Radio>) -> Self {
        let scan: Arc<ScanState> = Arc::default();
        let shared = Arc::new(Shared {
            exchanges: Arc::new(Exchanges::new(scan.clone())),
            scan,
            advertising: Mutex::new(AdvertisingStatus::Off),
            scanning: AtomicBool::new(false),
            receptions: Mutex::new(None),
        });
        radio.attach(RadioSink(shared.clone()));
        BridgedDiscovery {
            shared,
            radio,
            events: Mutex::new(None),
            task: Mutex::new(None),
        }
    }

    /// What the radio is doing with our advertisement.
    pub fn advertising_status(&self) -> AdvertisingStatus {
        lock(&self.shared.advertising).clone()
    }

    /// Is the scanner running?
    pub fn scanning(&self) -> bool {
        self.shared.scanning.load(Ordering::SeqCst)
    }

    /// The side channel to devices found by this backend: asks them over a
    /// Bluetooth connection how to reach them, and answers when asked.
    pub fn introducer(&self) -> Arc<dyn Introducer> {
        Arc::new(BleIntroducer::new(
            self.shared.scan.clone(),
            self.shared.exchanges.clone(),
            Arc::new(RadioClient(self.radio.clone())),
        ))
    }
}

impl crate::control::Backend for BridgedDiscovery {
    fn set_expiry(&self, expiry: Option<std::time::Duration>) {
        lock(&self.shared.scan.tracker).set_expiry(expiry);
    }
}

#[async_trait]
impl Discovery for BridgedDiscovery {
    fn name(&self) -> &'static str {
        "ble"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        let (sender, receptions) = mpsc::unbounded_channel();
        *lock(&self.shared.receptions) = Some(sender);
        *lock(&self.events) = Some(events.clone());
        let task = tokio::spawn(tracker::run(self.shared.scan.clone(), receptions, events));
        if let Some(previous) = lock(&self.task).replace(task) {
            previous.abort();
        }
        // A device without Bluetooth is an ordinary situation and must not
        // keep the node from starting.
        if let Err(err) = self.radio.scan(true) {
            warn!("cannot scan for Bluetooth devices: {err}");
        }
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let payload = announcement
            .as_ref()
            .and_then(Advert::from_announcement)
            .map(|advert| advert.encode());
        {
            let mut own = lock(&self.shared.scan.own);
            if *own == payload {
                return Ok(());
            }
            own.clone_from(&payload);
        }
        *lock(&self.shared.advertising) = match payload {
            Some(_) => AdvertisingStatus::Starting,
            None => AdvertisingStatus::Off,
        };
        if let Err(err) = self.radio.advertise(payload.as_deref()) {
            let err = Error::Discovery(format!("Bluetooth: {err}"));
            // Forget the payload so that the next announcement is tried again.
            *lock(&self.shared.scan.own) = None;
            *lock(&self.shared.advertising) = if payload.is_some() {
                AdvertisingStatus::Failed(err.to_string())
            } else {
                AdvertisingStatus::Off
            };
            return Err(err);
        }
        Ok(())
    }

    async fn suspect(&self, key: &str) {
        lock(&self.shared.scan.tracker).suspect(key, Instant::now());
    }

    async fn shutdown(&self) {
        *lock(&self.shared.scan.own) = None;
        *lock(&self.shared.advertising) = AdvertisingStatus::Off;
        let _ = self.radio.advertise(None);
        let _ = self.radio.scan(false);
        self.shared.scanning.store(false, Ordering::SeqCst);
        *lock(&self.shared.receptions) = None;
        if let Some(task) = lock(&self.task).take() {
            task.abort();
        }
        let lost = lock(&self.shared.scan.tracker).clear();
        let events = lock(&self.events).take();
        if let Some(events) = events {
            for event in lost {
                let _ = events.send(event).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use freedrop_core::backend::{AdIdentity, PeerAddr};
    use freedrop_core::{DeviceId, DeviceKind};

    use super::*;
    use crate::tracker::key_for;

    #[derive(Debug, PartialEq, Eq)]
    enum Command {
        Advertise(Option<Vec<u8>>),
        Scan(bool),
    }

    #[derive(Default)]
    struct FakeRadio {
        sink: Mutex<Option<RadioSink>>,
        commands: Mutex<Vec<Command>>,
        broken: AtomicBool,
    }

    impl FakeRadio {
        fn sink(&self) -> RadioSink {
            lock(&self.sink).clone().expect("attached")
        }

        fn take(&self) -> Vec<Command> {
            std::mem::take(&mut lock(&self.commands))
        }

        fn command(&self, command: Command) -> std::result::Result<(), String> {
            if self.broken.load(Ordering::SeqCst) {
                return Err("no bridge".into());
            }
            lock(&self.commands).push(command);
            Ok(())
        }
    }

    impl Radio for FakeRadio {
        fn attach(&self, sink: RadioSink) {
            *lock(&self.sink) = Some(sink);
        }

        fn advertise(&self, payload: Option<&[u8]>) -> std::result::Result<(), String> {
            self.command(Command::Advertise(payload.map(<[u8]>::to_vec)))
        }

        fn scan(&self, on: bool) -> std::result::Result<(), String> {
            self.command(Command::Scan(on))
        }
    }

    fn public(n: u8, pairing: bool) -> Announcement {
        Announcement {
            identity: AdIdentity::Public {
                id: DeviceId::from_public_key(&[n; 32]),
                name: format!("device {n}"),
                kind: DeviceKind::Android,
            },
            pairing,
            proto: 1,
            endpoints: vec![],
        }
    }

    fn payload(announcement: &Announcement) -> Vec<u8> {
        Advert::from_announcement(announcement).unwrap().encode()
    }

    fn setup() -> (Arc<FakeRadio>, BridgedDiscovery) {
        let radio = Arc::new(FakeRadio::default());
        let discovery = BridgedDiscovery::with_radio(radio.clone());
        (radio, discovery)
    }

    async fn next(events: &mut mpsc::Receiver<DiscoveryEvent>) -> DiscoveryEvent {
        tokio::time::timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("an event in time")
            .expect("the channel stays open")
    }

    #[tokio::test]
    async fn the_radio_is_told_only_when_the_payload_changes() {
        let (radio, discovery) = setup();
        let first = public(1, false);
        discovery.announce(Some(first.clone())).await.unwrap();
        discovery.announce(Some(first.clone())).await.unwrap();
        // The name is not part of the payload, so a rename changes nothing.
        let mut renamed = first.clone();
        if let AdIdentity::Public { name, .. } = &mut renamed.identity {
            *name = "another name".into();
        }
        discovery.announce(Some(renamed)).await.unwrap();
        assert_eq!(radio.take(), [Command::Advertise(Some(payload(&first)))]);

        let pairing = public(1, true);
        discovery.announce(Some(pairing.clone())).await.unwrap();
        discovery.announce(None).await.unwrap();
        discovery.announce(None).await.unwrap();
        assert_eq!(
            radio.take(),
            [
                Command::Advertise(Some(payload(&pairing))),
                Command::Advertise(None)
            ]
        );
    }

    #[tokio::test]
    async fn status_follows_the_radio_but_not_for_a_withdrawn_advertisement() {
        let (radio, discovery) = setup();
        let sink = radio.sink();
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);
        // Nothing is wanted: whatever the radio says, nothing is on air.
        sink.advertising(AdvertisingStatus::Failed("Bluetooth is off".into()));
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);

        discovery.announce(Some(public(1, false))).await.unwrap();
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Starting);
        // The radio reports its state from before the command reached it.
        sink.advertising(AdvertisingStatus::Off);
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Starting);
        sink.advertising(AdvertisingStatus::On);
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::On);
        sink.advertising(AdvertisingStatus::Failed("Bluetooth is off".into()));
        assert_eq!(
            discovery.advertising_status(),
            AdvertisingStatus::Failed("Bluetooth is off".into())
        );

        discovery.announce(None).await.unwrap();
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);
        sink.advertising(AdvertisingStatus::On);
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);

        assert!(!discovery.scanning());
        sink.scanning(true);
        assert!(discovery.scanning());
    }

    #[tokio::test]
    async fn receptions_become_sightings_except_our_own() {
        let (radio, discovery) = setup();
        let sink = radio.sink();
        let own = public(1, false);
        let other = public(2, false);
        // Before discovery is started nothing listens.
        sink.received(&payload(&other), 0x1111);

        let (tx, mut events) = mpsc::channel(8);
        discovery.start(tx).await.unwrap();
        discovery.announce(Some(own.clone())).await.unwrap();
        assert_eq!(
            radio.take(),
            [Command::Scan(true), Command::Advertise(Some(payload(&own)))]
        );

        sink.received(&payload(&own), 0x2222);
        sink.received(&[0x4C, 0x00, 0x02], 0x3333);
        sink.received(&payload(&other), 0xAABB_CCDD_EEFF);
        sink.received(&payload(&other), 0xAABB_CCDD_EEFF);
        let DiscoveryEvent::Found(sighting) = next(&mut events).await else {
            panic!("expected a sighting");
        };
        assert_eq!(sighting.key, key_for(&payload(&other)));
        assert_eq!(
            sighting.identity,
            AdIdentity::Public {
                id: DeviceId::from_public_key(&[2; 32]),
                name: String::new(),
                kind: DeviceKind::Android,
            }
        );
        assert_eq!(
            sighting.addrs,
            [PeerAddr::Other {
                transport: "ble".into(),
                address: "aabbccddeeff".into()
            }]
        );

        // Android restarts advertising from a new random address.
        sink.received(&payload(&other), 0x0102_0304_0506);
        let DiscoveryEvent::Found(moved) = next(&mut events).await else {
            panic!("expected the sighting again");
        };
        assert_eq!(moved.key, sighting.key);

        discovery.shutdown().await;
        assert_eq!(next(&mut events).await, DiscoveryEvent::Lost(sighting.key));
        assert_eq!(
            radio.take(),
            [Command::Advertise(None), Command::Scan(false)]
        );
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);
        assert!(!discovery.scanning());
        // The radio may still deliver what was in flight.
        sink.received(&payload(&other), 0x1111);
        sink.advertising(AdvertisingStatus::On);
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Off);
    }

    #[tokio::test]
    async fn a_command_that_cannot_be_delivered_is_reported_and_retried() {
        let (radio, discovery) = setup();
        radio.broken.store(true, Ordering::SeqCst);
        let (tx, _events) = mpsc::channel(8);
        // Scanning is best effort; the node starts regardless.
        discovery.start(tx).await.unwrap();
        let announcement = public(1, false);
        assert!(
            discovery
                .announce(Some(announcement.clone()))
                .await
                .is_err()
        );
        assert!(matches!(
            discovery.advertising_status(),
            AdvertisingStatus::Failed(_)
        ));

        radio.broken.store(false, Ordering::SeqCst);
        discovery
            .announce(Some(announcement.clone()))
            .await
            .unwrap();
        assert_eq!(
            radio.take(),
            [Command::Advertise(Some(payload(&announcement)))]
        );
        assert_eq!(discovery.advertising_status(), AdvertisingStatus::Starting);
    }
}
