//! Windows backend on the WinRT Bluetooth LE advertisement API.
//!
//! The publisher puts the payload on air as manufacturer specific data; the
//! watcher listens to all advertisements and keeps those carrying FreeDrop's
//! company ID and magic byte. Neither needs pairing, a connection or
//! elevated rights.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use async_trait::async_trait;
use freedrop_core::backend::{Announcement, Discovery, DiscoveryEvent, Introducer};
use freedrop_core::{Error, Result};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::warn;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementPublisher, BluetoothLEAdvertisementPublisherStatus,
    BluetoothLEAdvertisementPublisherStatusChangedEventArgs,
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStatus, BluetoothLEAdvertisementWatcherStoppedEventArgs,
    BluetoothLEManufacturerData, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::BluetoothError;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::{GUID, Ref};

use crate::AdvertisingStatus;
use crate::advert::{Advert, COMPANY_ID, MAGIC};
use crate::gatt::{BleIntroducer, Exchanges, SERVICE_UUID};
use crate::tracker::{self, Reception, ScanState, lock};
use crate::winrt_gatt::{GattServer, Peers, WinClient, sync_server};

fn discovery_error(err: windows::core::Error) -> Error {
    Error::Discovery(format!("Bluetooth: {}", err.message()))
}

pub(crate) fn to_buffer(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

pub(crate) fn from_buffer(buffer: &IBuffer) -> windows::core::Result<Vec<u8>> {
    let mut bytes = vec![0u8; buffer.Length()? as usize];
    if !bytes.is_empty() {
        DataReader::FromBuffer(buffer)?.ReadBytes(&mut bytes)?;
    }
    Ok(bytes)
}

fn describe_error(error: BluetoothError) -> &'static str {
    match error {
        BluetoothError::RadioNotAvailable => "the Bluetooth radio is off or missing",
        BluetoothError::ResourceInUse => "the Bluetooth radio is busy",
        BluetoothError::DisabledByPolicy => "Bluetooth is disabled by policy",
        BluetoothError::NotSupported => "the Bluetooth adapter cannot advertise",
        BluetoothError::DisabledByUser => "Bluetooth is disabled in the system settings",
        BluetoothError::ConsentRequired => "Bluetooth access needs the user's consent",
        BluetoothError::TransportNotSupported => "the Bluetooth adapter lacks Low Energy",
        _ => "the system reported an unspecified Bluetooth error",
    }
}

struct Shared {
    scan: Arc<ScanState>,
    advertising: Mutex<AdvertisingStatus>,
    /// Counts publishers, so that a late status report of a replaced one
    /// cannot overwrite the status of its successor.
    generation: AtomicU64,
    /// Advertisers that matter for connecting, see [`crate::gatt`].
    peers: Arc<Peers>,
    exchanges: Arc<Exchanges>,
    server: Mutex<Option<GattServer>>,
}

/// Bluetooth LE implementation of [`Discovery`].
pub struct BleDiscovery {
    shared: Arc<Shared>,
    publisher: Mutex<Option<BluetoothLEAdvertisementPublisher>>,
    watcher: Mutex<Option<BluetoothLEAdvertisementWatcher>>,
    events: Mutex<Option<mpsc::Sender<DiscoveryEvent>>>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl BleDiscovery {
    /// Prepare the backend. Nothing touches the radio before
    /// [`Discovery::start`] or [`Discovery::announce`].
    pub fn new() -> Result<Self> {
        let scan: Arc<ScanState> = Arc::default();
        Ok(BleDiscovery {
            shared: Arc::new(Shared {
                exchanges: Arc::new(Exchanges::new(scan.clone())),
                scan,
                advertising: Mutex::new(AdvertisingStatus::Off),
                generation: AtomicU64::new(0),
                peers: Arc::default(),
                server: Mutex::new(None),
            }),
            publisher: Mutex::new(None),
            watcher: Mutex::new(None),
            events: Mutex::new(None),
            task: Mutex::new(None),
        })
    }

    /// What the radio is doing with our advertisement.
    pub fn advertising_status(&self) -> AdvertisingStatus {
        lock(&self.shared.advertising).clone()
    }

    /// The side channel to devices found by this backend: asks them over a
    /// Bluetooth connection how to reach them, and answers when asked.
    pub fn introducer(&self) -> Arc<dyn Introducer> {
        Arc::new(BleIntroducer::new(
            self.shared.scan.clone(),
            self.shared.exchanges.clone(),
            Arc::new(WinClient(self.shared.peers.clone())),
        ))
    }

    /// Accept Bluetooth connections while there is something to announce.
    async fn sync_server(&self, on: bool) {
        let shared = self.shared.clone();
        let _ = tokio::task::spawn_blocking(move || {
            sync_server(&shared.server, &shared.exchanges, on);
        })
        .await;
    }

    /// Is the scanner running?
    pub fn scanning(&self) -> bool {
        lock(&self.watcher).as_ref().is_some_and(|watcher| {
            watcher.Status().ok() == Some(BluetoothLEAdvertisementWatcherStatus::Started)
        })
    }

    fn start_watcher(
        &self,
        receptions: mpsc::UnboundedSender<Reception>,
    ) -> windows::core::Result<BluetoothLEAdvertisementWatcher> {
        let watcher = BluetoothLEAdvertisementWatcher::new()?;
        // The payload is in the advertisement itself; no scan requests needed.
        watcher.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        // Deliberately no `AdvertisementFilter`. With one (byte pattern or
        // manufacturer data alike) Windows hands over only about a quarter
        // of the matching advertisements, with gaps of ten seconds and more,
        // which is too close to the expiry time. Measured against a phone
        // advertising every 250 ms: 9-17 receptions in 30 s with a filter,
        // 41-64 without. So everything is received and sorted out below.
        let peers = self.shared.peers.clone();
        let service = GUID::from_u128(SERVICE_UUID);
        watcher.Received(&TypedEventHandler::new(
            move |_, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                let args = args.ok()?;
                let address = args.BluetoothAddress()?;
                let advertisement = args.Advertisement()?;
                let mut ours = false;
                for section in advertisement.GetManufacturerDataByCompanyId(COMPANY_ID)? {
                    let payload = from_buffer(&section.Data()?)?;
                    // 0xFFFF is anybody's test identifier.
                    if payload.first() == Some(&MAGIC) {
                        ours = true;
                        let _ = receptions.send((payload, address));
                    }
                }
                let server = advertisement
                    .ServiceUuids()?
                    .into_iter()
                    .any(|uuid| uuid == service);
                if ours || server {
                    peers.heard(
                        address,
                        args.BluetoothAddressType()?,
                        args.IsConnectable().unwrap_or(false),
                        server,
                        args.RawSignalStrengthInDBm().unwrap_or(i16::MIN),
                    );
                }
                Ok(())
            },
        ))?;
        watcher.Stopped(&TypedEventHandler::new(
            |_, args: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
                let error = args.ok()?.Error()?;
                if error != BluetoothError::Success {
                    warn!("Bluetooth scanning stopped: {}", describe_error(error));
                }
                Ok(())
            },
        ))?;
        watcher.Start()?;
        Ok(watcher)
    }

    fn start_publisher(
        &self,
        payload: &[u8],
    ) -> windows::core::Result<BluetoothLEAdvertisementPublisher> {
        let publisher = BluetoothLEAdvertisementPublisher::new()?;
        let data = BluetoothLEManufacturerData::Create(COMPANY_ID, &to_buffer(payload)?)?;
        publisher
            .Advertisement()?
            .ManufacturerData()?
            .Append(&data)?;

        let generation = self.shared.generation.fetch_add(1, Ordering::SeqCst) + 1;
        *lock(&self.shared.advertising) = AdvertisingStatus::Starting;
        let shared = self.shared.clone();
        publisher.StatusChanged(&TypedEventHandler::new(
            move |_, args: Ref<BluetoothLEAdvertisementPublisherStatusChangedEventArgs>| {
                let args = args.ok()?;
                let status = match args.Status()? {
                    BluetoothLEAdvertisementPublisherStatus::Started => AdvertisingStatus::On,
                    BluetoothLEAdvertisementPublisherStatus::Aborted => {
                        let reason = describe_error(args.Error()?);
                        warn!("Bluetooth advertising failed: {reason}");
                        AdvertisingStatus::Failed(reason.to_string())
                    }
                    BluetoothLEAdvertisementPublisherStatus::Stopped => AdvertisingStatus::Off,
                    _ => return Ok(()),
                };
                if shared.generation.load(Ordering::SeqCst) == generation {
                    *lock(&shared.advertising) = status;
                }
                Ok(())
            },
        ))?;
        publisher.Start()?;
        Ok(publisher)
    }
}

impl crate::control::Backend for BleDiscovery {
    fn set_expiry(&self, expiry: Option<std::time::Duration>) {
        lock(&self.shared.scan.tracker).set_expiry(expiry);
    }
}

#[async_trait]
impl Discovery for BleDiscovery {
    fn name(&self) -> &'static str {
        "ble"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        let (sender, receptions) = mpsc::unbounded_channel();
        // A machine without Bluetooth, or with it switched off, is an
        // ordinary situation and must not keep the node from starting.
        match self.start_watcher(sender) {
            Ok(watcher) => {
                if let Some(previous) = lock(&self.watcher).replace(watcher) {
                    let _ = previous.Stop();
                }
            }
            Err(err) => warn!("cannot scan for Bluetooth devices: {}", err.message()),
        }
        *lock(&self.events) = Some(events.clone());
        let task = tokio::spawn(tracker::run(self.shared.scan.clone(), receptions, events));
        if let Some(previous) = lock(&self.task).replace(task) {
            previous.abort();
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
        // The payload of a running publisher cannot be changed; replace it.
        if let Some(previous) = lock(&self.publisher).take() {
            self.shared.generation.fetch_add(1, Ordering::SeqCst);
            *lock(&self.shared.advertising) = AdvertisingStatus::Off;
            let _ = previous.Stop();
        }
        let announcing = payload.is_some();
        if let Some(payload) = payload {
            match self.start_publisher(&payload) {
                Ok(publisher) => *lock(&self.publisher) = Some(publisher),
                Err(err) => {
                    let err = discovery_error(err);
                    *lock(&self.shared.scan.own) = None;
                    *lock(&self.shared.advertising) = AdvertisingStatus::Failed(err.to_string());
                    self.sync_server(false).await;
                    return Err(err);
                }
            }
        }
        self.sync_server(announcing).await;
        Ok(())
    }

    async fn suspect(&self, key: &str) {
        lock(&self.shared.scan.tracker).suspect(key, Instant::now());
    }

    async fn shutdown(&self) {
        if let Some(publisher) = lock(&self.publisher).take() {
            self.shared.generation.fetch_add(1, Ordering::SeqCst);
            let _ = publisher.Stop();
        }
        *lock(&self.shared.scan.own) = None;
        *lock(&self.shared.advertising) = AdvertisingStatus::Off;
        self.sync_server(false).await;
        if let Some(watcher) = lock(&self.watcher).take() {
            let _ = watcher.Stop();
        }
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
