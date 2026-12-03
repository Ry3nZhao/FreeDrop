//! Linux backend on BlueZ, reached over D-Bus through `bluer`.
//!
//! The advertisement is registered with BlueZ's advertising manager as a
//! connectable advertisement carrying the payload as manufacturer specific
//! data; there is no room left in it for the service UUID, and none is
//! needed: like on Android, the advertiser itself accepts the GATT
//! connection (see [`crate::gatt`]). Scanning is a BlueZ discovery session
//! limited to Low Energy, with duplicate filtering switched off so that every
//! received advertisement is reported. Nothing needs pairing or root rights;
//! the user only has to be allowed to talk to `bluetoothd`, which desktop
//! sessions are by default.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use bluer::adv::{Advertisement, AdvertisementHandle, Type};
use bluer::gatt::local::ApplicationHandle;
use bluer::{
    Adapter, AdapterEvent, Address, DeviceEvent, DeviceProperty, DiscoveryFilter,
    DiscoveryTransport, Session, Uuid,
};
use freedrop_core::backend::{Announcement, Discovery, DiscoveryEvent, Introducer};
use freedrop_core::{Error, Result};
use futures::stream::{BoxStream, SelectAll};
use futures::{StreamExt, pin_mut};
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::AdvertisingStatus;
use crate::advert::{Advert, COMPANY_ID, MAGIC};
use crate::bluez_gatt::{BluezClient, Peers, application};
use crate::gatt::{BleIntroducer, Exchanges, SERVICE_UUID};
use crate::tracker::{self, Reception, ScanState, lock};

/// Advertising interval asked for; the same as Android's. BlueZ before 5.68
/// (or without its experimental interface) does not know the setting, and
/// the kernel's default for extra advertisements is over a second.
const INTERVAL: Duration = Duration::from_millis(100);

pub(crate) fn to_u64(address: Address) -> u64 {
    address
        .0
        .iter()
        .fold(0, |acc, &byte| (acc << 8) | u64::from(byte))
}

pub(crate) fn from_u64(address: u64) -> Address {
    let bytes = address.to_be_bytes();
    Address::new([bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]])
}

/// The FreeDrop payload among a device's manufacturer data, if it sent one.
/// 0xFFFF is anybody's test identifier, so the magic byte must match too.
fn ours(data: &HashMap<u16, Vec<u8>>) -> Option<&Vec<u8>> {
    data.get(&COMPANY_ID).filter(|p| p.first() == Some(&MAGIC))
}

fn bluez_error(err: bluer::Error) -> Error {
    Error::Discovery(format!("Bluetooth: {err}"))
}

/// The connection to `bluetoothd` and its default adapter.
#[derive(Clone)]
pub(crate) struct Radio {
    /// Keeps the D-Bus connection alive.
    _session: Session,
    pub(crate) adapter: Adapter,
    /// The runtime the connection is served by.
    pub(crate) runtime: Handle,
}

pub(crate) struct Shared {
    scan: Arc<ScanState>,
    advertising: Mutex<AdvertisingStatus>,
    scanning: AtomicBool,
    /// Devices advertising the GATT service, see [`crate::gatt`].
    pub(crate) peers: Arc<Peers>,
    exchanges: Arc<Exchanges>,
    /// Set by [`Discovery::start`] when `bluetoothd` answers.
    pub(crate) radio: Mutex<Option<Radio>>,
}

/// What is registered with BlueZ while there is something to announce.
/// Dropping the handles unregisters them.
struct OnAir {
    _advertisement: AdvertisementHandle,
    _application: Option<ApplicationHandle>,
}

/// Bluetooth LE implementation of [`Discovery`].
pub struct BleDiscovery {
    shared: Arc<Shared>,
    on_air: tokio::sync::Mutex<Option<OnAir>>,
    events: Mutex<Option<mpsc::Sender<DiscoveryEvent>>>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
}

impl BleDiscovery {
    /// Prepare the backend. Nothing talks to BlueZ before
    /// [`Discovery::start`].
    pub fn new() -> Result<Self> {
        let scan: Arc<ScanState> = Arc::default();
        Ok(BleDiscovery {
            shared: Arc::new(Shared {
                exchanges: Arc::new(Exchanges::new(scan.clone())),
                scan,
                advertising: Mutex::new(AdvertisingStatus::Off),
                scanning: AtomicBool::new(false),
                peers: Arc::default(),
                radio: Mutex::new(None),
            }),
            on_air: tokio::sync::Mutex::new(None),
            events: Mutex::new(None),
            tasks: Mutex::new(Vec::new()),
        })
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
            Arc::new(BluezClient(self.shared.clone())),
        ))
    }

    fn radio(&self) -> Option<Radio> {
        lock(&self.shared.radio).clone()
    }

    /// Register the advertisement and the GATT service for `payload`.
    async fn go_on_air(&self, radio: &Radio, payload: Vec<u8>) -> bluer::Result<OnAir> {
        let advertisement = |interval: Option<Duration>| Advertisement {
            // Connectable: the GATT server answers on this address.
            advertisement_type: Type::Peripheral,
            manufacturer_data: BTreeMap::from([(COMPANY_ID, payload.clone())]),
            min_interval: interval,
            max_interval: interval,
            ..Default::default()
        };
        let handle = match radio.adapter.advertise(advertisement(Some(INTERVAL))).await {
            Ok(handle) => handle,
            Err(err) => {
                debug!("advertising with a set interval failed ({err}), trying without");
                radio.adapter.advertise(advertisement(None)).await?
            }
        };
        // A machine that cannot accept connections still discovers.
        let application = match radio
            .adapter
            .serve_gatt_application(application(self.shared.exchanges.clone()))
            .await
        {
            Ok(application) => {
                debug!("accepting Bluetooth connections");
                Some(application)
            }
            Err(err) => {
                warn!("cannot be asked over Bluetooth: {err}");
                None
            }
        };
        Ok(OnAir {
            _advertisement: handle,
            _application: application,
        })
    }
}

/// Connect to `bluetoothd` and pick the default adapter.
async fn connect() -> bluer::Result<Radio> {
    let session = Session::new().await?;
    let adapter = session.default_adapter().await?;
    if !adapter.is_powered().await? {
        warn!("Bluetooth adapter {} is switched off", adapter.name());
    }
    Ok(Radio {
        _session: session,
        adapter,
        runtime: Handle::current(),
    })
}

/// Listen to advertisements until discovery stops or fails.
async fn scan(
    shared: Arc<Shared>,
    adapter: Adapter,
    receptions: mpsc::UnboundedSender<Reception>,
) -> bluer::Result<()> {
    adapter
        .set_discovery_filter(DiscoveryFilter {
            transport: DiscoveryTransport::Le,
            // Report every advertisement, not only changed ones: that is
            // how silence is told apart from presence.
            duplicate_data: true,
            ..Default::default()
        })
        .await?;
    // Holds the discovery session; dropping it stops discovery.
    let discovery = adapter.discover_devices().await?;
    pin_mut!(discovery);
    shared.scanning.store(true, Ordering::SeqCst);
    let service = Uuid::from_u128(SERVICE_UUID);
    let mut watched = HashSet::new();
    let mut changes: SelectAll<BoxStream<'static, (Address, DeviceEvent)>> = SelectAll::new();
    loop {
        tokio::select! {
            event = discovery.next() => match event {
                Some(AdapterEvent::DeviceAdded(address)) => {
                    if !watched.insert(address) {
                        continue;
                    }
                    let device = adapter.device(address)?;
                    match device.events().await {
                        Ok(events) => changes.push(events.map(move |event| (address, event)).boxed()),
                        Err(err) => debug!("cannot follow {address}: {err}"),
                    }
                    // Devices BlueZ already knew are listed too, with what
                    // they last sent. Only one that is in range now (it has
                    // a signal strength) counts. What it sent with the
                    // advertisement that made BlueZ list it is read here:
                    // later advertisements arrive as changes, but the first
                    // one may not.
                    if let Ok(Some(rssi)) = device.rssi().await {
                        let server = device
                            .uuids()
                            .await
                            .ok()
                            .flatten()
                            .is_some_and(|uuids| uuids.contains(&service));
                        if server {
                            shared.peers.heard(to_u64(address), Some(rssi));
                        }
                        if let Ok(Some(data)) = device.manufacturer_data().await
                            && let Some(payload) = ours(&data)
                            && receptions.send((payload.clone(), to_u64(address))).is_err()
                        {
                            break;
                        }
                    }
                }
                Some(AdapterEvent::DeviceRemoved(address)) => {
                    watched.remove(&address);
                    shared.peers.forget(to_u64(address));
                }
                Some(AdapterEvent::PropertyChanged(_)) => {}
                None => break,
            },
            Some((address, DeviceEvent::PropertyChanged(property))) = changes.next(),
                if !changes.is_empty() =>
            {
                let address = to_u64(address);
                match property {
                    DeviceProperty::ManufacturerData(data) => {
                        if let Some(payload) = ours(&data)
                            && receptions.send((payload.clone(), address)).is_err()
                        {
                            break;
                        }
                    }
                    DeviceProperty::Uuids(uuids) if uuids.contains(&service) => {
                        shared.peers.heard(address, None);
                    }
                    DeviceProperty::Rssi(rssi) => shared.peers.signal(address, rssi),
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

impl crate::control::Backend for BleDiscovery {
    fn set_expiry(&self, expiry: Option<Duration>) {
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
        // A machine without Bluetooth, or without bluetoothd, is an
        // ordinary situation and must not keep the node from starting.
        let radio = match connect().await {
            Ok(radio) => Some(radio),
            Err(err) => {
                warn!("cannot use Bluetooth: {err}");
                None
            }
        };
        lock(&self.shared.radio).clone_from(&radio);
        let mut tasks = Vec::new();
        if let Some(radio) = radio {
            let shared = self.shared.clone();
            tasks.push(tokio::spawn(async move {
                if let Err(err) = scan(shared.clone(), radio.adapter, sender).await {
                    warn!("cannot scan for Bluetooth devices: {err}");
                } else {
                    warn!("Bluetooth scanning stopped");
                }
                shared.scanning.store(false, Ordering::SeqCst);
            }));
        }
        *lock(&self.events) = Some(events.clone());
        tasks.push(tokio::spawn(tracker::run(
            self.shared.scan.clone(),
            receptions,
            events,
        )));
        for previous in std::mem::replace(&mut *lock(&self.tasks), tasks) {
            previous.abort();
        }
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let payload = announcement
            .as_ref()
            .and_then(Advert::from_announcement)
            .map(|advert| advert.encode());
        let mut on_air = self.on_air.lock().await;
        {
            let mut own = lock(&self.shared.scan.own);
            if *own == payload {
                return Ok(());
            }
            own.clone_from(&payload);
        }
        // A registered advertisement cannot be changed; replace it.
        *on_air = None;
        let Some(payload) = payload else {
            *lock(&self.shared.advertising) = AdvertisingStatus::Off;
            return Ok(());
        };
        let Some(radio) = self.radio() else {
            *lock(&self.shared.scan.own) = None;
            let reason = "Bluetooth is not available";
            *lock(&self.shared.advertising) = AdvertisingStatus::Failed(reason.into());
            return Err(Error::Discovery(reason.into()));
        };
        *lock(&self.shared.advertising) = AdvertisingStatus::Starting;
        match self.go_on_air(&radio, payload).await {
            Ok(registered) => {
                *on_air = Some(registered);
                *lock(&self.shared.advertising) = AdvertisingStatus::On;
                Ok(())
            }
            Err(err) => {
                warn!("Bluetooth advertising failed: {err}");
                *lock(&self.shared.scan.own) = None;
                *lock(&self.shared.advertising) = AdvertisingStatus::Failed(err.to_string());
                Err(bluez_error(err))
            }
        }
    }

    async fn suspect(&self, key: &str) {
        lock(&self.shared.scan.tracker).suspect(key, Instant::now());
    }

    async fn shutdown(&self) {
        *self.on_air.lock().await = None;
        *lock(&self.shared.scan.own) = None;
        *lock(&self.shared.advertising) = AdvertisingStatus::Off;
        for task in std::mem::take(&mut *lock(&self.tasks)) {
            task.abort();
        }
        self.shared.scanning.store(false, Ordering::SeqCst);
        *lock(&self.shared.radio) = None;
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
    use super::*;

    #[test]
    fn addresses_convert_both_ways() {
        let address: Address = "12:34:56:78:9A:BC".parse().unwrap();
        assert_eq!(to_u64(address), 0x1234_5678_9abc);
        assert_eq!(from_u64(0x1234_5678_9abc), address);
        assert_eq!(
            crate::tracker::format_address(to_u64(address)),
            "123456789abc"
        );
    }
}
