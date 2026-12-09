//! macOS and iOS backend: CoreBluetooth.
//!
//! CoreBluetooth is an Objective-C API, reached through the `objc2`
//! bindings. The radio is a [`Radio`], so everything that does not touch
//! the system (what to advertise, what was heard, when a device is gone, the
//! GATT exchange) is the same [`BridgedDiscovery`] that Android uses.
//!
//! All CoreBluetooth objects are created on one private serial dispatch
//! queue, CoreBluetooth calls the delegate on that queue, and this module
//! calls CoreBluetooth only from closures running on it. The managers are
//! created with the first command that wants the radio, so a user who leaves
//! Bluetooth discovery off is never asked for the Bluetooth permission.
//!
//! What differs from the other platforms:
//!
//! * CoreBluetooth does not reveal Bluetooth addresses. Each remote device
//!   has a random identifier instead (stable while this process runs); its
//!   first six bytes stand in for the address.
//! * Apple documents only the local name and service UUIDs as advertisement
//!   fields an application may set. The FreeDrop payload is handed over as
//!   manufacturer data all the same, together with the service UUID; whether
//!   the system puts it on air is reported through the advertising status
//!   only as far as CoreBluetooth reports it.
//!
//! The bindings are `unsafe` throughout (every Objective-C call is), which is
//! why this crate denies rather than forbids `unsafe_code` and allows it in
//! this module only.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak, mpsc as std_mpsc};
use std::time::{Duration, Instant};

use dispatch2::{DispatchQueue, DispatchRetained};
use freedrop_core::Result;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, Message, define_class, msg_send};
use objc2_core_bluetooth::{
    CBATTError, CBATTRequest, CBAdvertisementDataIsConnectable,
    CBAdvertisementDataManufacturerDataKey, CBAdvertisementDataServiceUUIDsKey, CBAttribute,
    CBAttributePermissions, CBCentralManager, CBCentralManagerDelegate,
    CBCentralManagerScanOptionAllowDuplicatesKey, CBCharacteristic, CBCharacteristicProperties,
    CBCharacteristicWriteType, CBManagerState, CBMutableCharacteristic, CBMutableService,
    CBPeripheral, CBPeripheralDelegate, CBPeripheralManager, CBPeripheralManagerDelegate,
    CBService, CBUUID,
};
use objc2_foundation::{
    NSArray, NSData, NSDictionary, NSError, NSNumber, NSObject, NSObjectProtocol, NSString, NSUUID,
};
use tracing::{debug, warn};

use crate::AdvertisingStatus;
use crate::advert::{COMPANY_ID, MAGIC};
use crate::bridge::{BridgedDiscovery, Radio, RadioSink};
use crate::gatt::{CHARACTERISTIC_UUID, SERVICE_UUID};
use crate::tracker::lock;

pub use crate::bridge::BridgedDiscovery as BleDiscovery;

/// How long one GATT exchange may take, connection included.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(10);
/// A device advertising the FreeDrop service counts as nearby this long.
const SERVER_FRESHNESS: Duration = Duration::from_secs(30);
/// Remote devices remembered before old ones are forgotten.
const MAX_SEEN: usize = 128;

impl BridgedDiscovery {
    /// Prepare the backend. Nothing touches Bluetooth until the node asks
    /// for advertising or scanning.
    pub fn new() -> Result<Self> {
        Ok(Self::with_radio(Arc::new(CoreBluetoothRadio::new())))
    }
}

type Reply = std_mpsc::Sender<std::result::Result<Vec<u8>, String>>;

/// A remote device heard recently.
struct Seen {
    peripheral: Retained<CBPeripheral>,
    connectable: Option<bool>,
    /// It advertises the FreeDrop GATT service.
    server: bool,
    rssi: i64,
    at: Instant,
}

/// A GATT exchange in progress (client side).
struct Exchange {
    serial: u64,
    peripheral: Retained<CBPeripheral>,
    written: Vec<u8>,
    reply: Reply,
}

struct Objects {
    delegate: Retained<Delegate>,
    central: Retained<CBCentralManager>,
    manager: Retained<CBPeripheralManager>,
    /// The FreeDrop service is published on `manager`.
    service_added: bool,
}

#[derive(Default)]
struct State {
    advert: Option<Vec<u8>>,
    scan: bool,
    objects: Option<Objects>,
    seen: HashMap<u64, Seen>,
    exchanges: HashMap<u64, Exchange>,
    next_serial: u64,
}

// SAFETY: the Objective-C objects in `State` are created on `Core::queue`
// and their methods are only called from closures and delegate callbacks
// running on that serial queue. Other threads only read the plain Rust
// fields under the mutex, and entries holding objects are only removed on
// the queue. Retain and release themselves are thread safe.
unsafe impl Send for State {}

struct Core {
    queue: DispatchRetained<DispatchQueue>,
    sink: OnceLock<RadioSink>,
    state: Mutex<State>,
}

impl Core {
    /// Run `work` on the queue with the state locked.
    fn run(self: &Arc<Self>, work: impl FnOnce(&Arc<Core>, &mut State) + Send + 'static) {
        let core = self.clone();
        self.queue.exec_async(move || {
            let mut state = lock(&core.state);
            work(&core, &mut state);
        });
    }

    fn sink(&self) -> Option<&RadioSink> {
        self.sink.get()
    }

    /// Create the managers if that has not happened yet. Must run on the
    /// queue. CoreBluetooth answers with a state update for each.
    fn ensure_objects(self: &Arc<Self>, state: &mut State) {
        if state.objects.is_some() {
            return;
        }
        let delegate = Delegate::new(Arc::downgrade(self));
        // SAFETY: on the queue the managers are bound to; the delegate is
        // kept alive in `Objects` for as long as the managers.
        let (central, manager) = unsafe {
            (
                CBCentralManager::initWithDelegate_queue(
                    CBCentralManager::alloc(),
                    Some(ProtocolObject::from_ref(&*delegate)),
                    Some(&self.queue),
                ),
                CBPeripheralManager::initWithDelegate_queue(
                    CBPeripheralManager::alloc(),
                    Some(ProtocolObject::from_ref(&*delegate)),
                    Some(&self.queue),
                ),
            )
        };
        debug!("CoreBluetooth managers created");
        state.objects = Some(Objects {
            delegate,
            central,
            manager,
            service_added: false,
        });
    }

    /// Bring scanning in line with what is wanted. Runs on the queue.
    fn apply_scan(&self, state: &mut State) {
        let Some(objects) = &state.objects else {
            if let Some(sink) = self.sink() {
                sink.scanning(false);
            }
            return;
        };
        // SAFETY: on the queue (see `State`).
        let powered = unsafe { objects.central.state() } == CBManagerState::PoweredOn;
        let on = state.scan && powered;
        if on {
            // Every advertisement, repeatedly: the tracker needs to hear a
            // device again and again to know it is still there.
            let yes = NSNumber::new_bool(true);
            let value: &AnyObject = &yes;
            // SAFETY: a static NSString constant of CoreBluetooth.
            let key = unsafe { CBCentralManagerScanOptionAllowDuplicatesKey };
            let options = NSDictionary::from_slices(&[key], &[value]);
            // SAFETY: on the queue; nil services means all advertisements.
            unsafe {
                objects
                    .central
                    .scanForPeripheralsWithServices_options(None, Some(&options))
            };
        } else if powered {
            // SAFETY: on the queue.
            unsafe { objects.central.stopScan() };
        }
        if let Some(sink) = self.sink() {
            sink.scanning(on);
        }
    }

    /// Bring advertising (and the GATT service) in line with what is
    /// wanted. Runs on the queue.
    fn apply_advert(&self, state: &mut State) {
        let Some(objects) = &mut state.objects else {
            return;
        };
        let manager = &objects.manager;
        // SAFETY: on the queue.
        let manager_state = unsafe { manager.state() };
        if manager_state != CBManagerState::PoweredOn {
            objects.service_added = false;
            if let (Some(sink), Some(_), Some(reason)) =
                (self.sink(), &state.advert, unusable(manager_state))
            {
                sink.advertising(AdvertisingStatus::Failed(reason.into()));
            }
            return;
        }
        if !objects.service_added {
            // SAFETY: on the queue; a characteristic without a value makes
            // CoreBluetooth hand every read and write to the delegate.
            unsafe {
                let characteristic =
                    CBMutableCharacteristic::initWithType_properties_value_permissions(
                        CBMutableCharacteristic::alloc(),
                        &cb_uuid(CHARACTERISTIC_UUID),
                        CBCharacteristicProperties::Read | CBCharacteristicProperties::Write,
                        None,
                        CBAttributePermissions::Readable | CBAttributePermissions::Writeable,
                    );
                let service = CBMutableService::initWithType_primary(
                    CBMutableService::alloc(),
                    &cb_uuid(SERVICE_UUID),
                    true,
                );
                let characteristic: &CBCharacteristic = &characteristic;
                service.setCharacteristics(Some(&NSArray::from_slice(&[characteristic])));
                manager.addService(&service);
            }
            objects.service_added = true;
        }
        // SAFETY: on the queue.
        unsafe { manager.stopAdvertising() };
        match &state.advert {
            Some(payload) => {
                let mut data = COMPANY_ID.to_le_bytes().to_vec();
                data.extend_from_slice(payload);
                let data = NSData::from_vec(data);
                let services = NSArray::from_retained_slice(&[cb_uuid(SERVICE_UUID)]);
                let values: [&AnyObject; 2] = [&data, &services];
                // SAFETY: static NSString constants of CoreBluetooth.
                let keys = unsafe {
                    [
                        CBAdvertisementDataManufacturerDataKey,
                        CBAdvertisementDataServiceUUIDsKey,
                    ]
                };
                let advertisement = NSDictionary::from_slices(&keys, &values);
                // SAFETY: on the queue.
                unsafe { manager.startAdvertising(Some(&advertisement)) };
            }
            None => {
                if let Some(sink) = self.sink() {
                    sink.advertising(AdvertisingStatus::Off);
                }
            }
        }
    }

    /// End the exchange with `address`, if it is still the one numbered
    /// `serial` (any, if `None`), answering its caller. Runs on the queue.
    fn finish(
        &self,
        state: &mut State,
        address: u64,
        serial: Option<u64>,
        outcome: std::result::Result<Vec<u8>, String>,
    ) {
        let matches = state
            .exchanges
            .get(&address)
            .is_some_and(|exchange| serial.is_none_or(|serial| exchange.serial == serial));
        if !matches {
            return;
        }
        let Some(exchange) = state.exchanges.remove(&address) else {
            return;
        };
        if let Some(objects) = &state.objects {
            // SAFETY: on the queue.
            unsafe {
                objects
                    .central
                    .cancelPeripheralConnection(&exchange.peripheral)
            };
        }
        let _ = exchange.reply.send(outcome);
    }
}

/// Why a manager in `state` cannot be used, if it cannot.
fn unusable(state: CBManagerState) -> Option<&'static str> {
    match state {
        CBManagerState::PoweredOff => Some("Bluetooth is off"),
        CBManagerState::Unauthorized => Some("FreeDrop is not allowed to use Bluetooth"),
        CBManagerState::Unsupported => Some("this Mac does not support Bluetooth LE"),
        _ => None,
    }
}

fn cb_uuid(uuid: u128) -> Retained<CBUUID> {
    // SAFETY: 16 bytes make a 128 bit UUID.
    unsafe { CBUUID::UUIDWithData(&NSData::with_bytes(&uuid.to_be_bytes())) }
}

fn is_uuid(uuid: &CBUUID, expected: u128) -> bool {
    // SAFETY: plain getter.
    unsafe { uuid.data() }.to_vec() == expected.to_be_bytes()
}

/// Is `attribute` (a service or characteristic) the one with UUID `expected`?
fn has_uuid(attribute: &CBAttribute, expected: u128) -> bool {
    // SAFETY: plain getter.
    let uuid = unsafe { attribute.UUID() };
    is_uuid(&uuid, expected)
}

/// The stand-in address of a remote device: the first six bytes of its
/// CoreBluetooth identifier.
///
/// Read through the UUID's text form: `NSUUID::as_bytes` sends a message
/// whose argument encoding differs between Foundation versions, which objc2
/// rejects in debug builds.
fn address_of(identifier: &NSUUID) -> u64 {
    address_from_text(&identifier.UUIDString().to_string())
}

/// The first six bytes (twelve hex digits) of a UUID in text form.
fn address_from_text(uuid: &str) -> u64 {
    let digits: String = uuid
        .chars()
        .filter(char::is_ascii_hexdigit)
        .take(12)
        .collect();
    u64::from_str_radix(&digits, 16).unwrap_or(0)
}

fn peripheral_address(peripheral: &CBPeripheral) -> u64 {
    // SAFETY: plain getter.
    let identifier = unsafe { peripheral.identifier() };
    address_of(&identifier)
}

fn describe(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

/// The FreeDrop payload inside manufacturer data, if that is what it is.
fn freedrop_payload(manufacturer_data: &[u8]) -> Option<&[u8]> {
    let payload = manufacturer_data.strip_prefix(&COMPANY_ID.to_le_bytes())?;
    (payload.first() == Some(&MAGIC)).then_some(payload)
}

fn advertises_service(services: &NSArray) -> bool {
    services.iter().any(|object| {
        object
            .downcast::<CBUUID>()
            .is_ok_and(|uuid| is_uuid(&uuid, SERVICE_UUID))
    })
}

struct CoreBluetoothRadio {
    core: Arc<Core>,
}

impl CoreBluetoothRadio {
    fn new() -> Self {
        CoreBluetoothRadio {
            core: Arc::new(Core {
                queue: DispatchQueue::new("app.freedrop.ble", None),
                sink: OnceLock::new(),
                state: Mutex::new(State::default()),
            }),
        }
    }
}

impl Radio for CoreBluetoothRadio {
    fn attach(&self, sink: RadioSink) {
        let _ = self.core.sink.set(sink);
    }

    fn advertise(&self, payload: Option<&[u8]>) -> std::result::Result<(), String> {
        let payload = payload.map(<[u8]>::to_vec);
        self.core.run(move |core, state| {
            if payload.is_some() {
                core.ensure_objects(state);
            }
            state.advert = payload;
            core.apply_advert(state);
        });
        Ok(())
    }

    fn scan(&self, on: bool) -> std::result::Result<(), String> {
        self.core.run(move |core, state| {
            if on {
                core.ensure_objects(state);
            }
            state.scan = on;
            core.apply_scan(state);
        });
        Ok(())
    }

    fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String> {
        let (reply, outcome) = std_mpsc::channel();
        let written = written.to_vec();
        let serial = {
            let mut state = lock(&self.core.state);
            state.next_serial += 1;
            state.next_serial
        };
        self.core.run(move |_, state| {
            let Some(objects) = &state.objects else {
                let _ = reply.send(Err("Bluetooth is not in use".into()));
                return;
            };
            // SAFETY: on the queue.
            if let Some(reason) = unusable(unsafe { objects.central.state() }) {
                let _ = reply.send(Err(reason.into()));
                return;
            }
            let Some(peripheral) = state.seen.get(&address).map(|seen| seen.peripheral.clone())
            else {
                let _ = reply.send(Err("the device has not been seen".into()));
                return;
            };
            if state.exchanges.contains_key(&address) {
                let _ = reply.send(Err("already talking to the device".into()));
                return;
            }
            // SAFETY: on the queue; the delegate outlives the peripheral's
            // use (it is kept in `Objects`).
            unsafe {
                peripheral.setDelegate(Some(ProtocolObject::from_ref(&*objects.delegate)));
                objects.central.connectPeripheral_options(&peripheral, None);
            }
            state.exchanges.insert(
                address,
                Exchange {
                    serial,
                    peripheral,
                    written,
                    reply,
                },
            );
        });
        let result = outcome
            .recv_timeout(EXCHANGE_TIMEOUT)
            .unwrap_or_else(|_| Err("the device did not answer in time".into()));
        // Gone already unless it timed out; then hang up.
        self.core.run(move |core, state| {
            core.finish(state, address, Some(serial), Err("timed out".into()));
        });
        result
    }

    fn connectable(&self, address: u64) -> Option<bool> {
        lock(&self.core.state)
            .seen
            .get(&address)
            .and_then(|seen| seen.connectable)
    }

    fn servers(&self) -> Vec<u64> {
        let now = Instant::now();
        let state = lock(&self.core.state);
        let mut servers: Vec<(i64, u64)> = state
            .seen
            .iter()
            .filter(|(_, seen)| seen.server && now.duration_since(seen.at) < SERVER_FRESHNESS)
            .map(|(&address, seen)| (seen.rssi, address))
            .collect();
        servers.sort_by(|a, b| b.cmp(a));
        servers.into_iter().map(|(_, address)| address).collect()
    }
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements and `Delegate` does
    // not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "FreeDropBluetoothDelegate"]
    #[ivars = Weak<Core>]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    unsafe impl CBCentralManagerDelegate for Delegate {
        #[unsafe(method(centralManagerDidUpdateState:))]
        fn central_did_update_state(&self, central: &CBCentralManager) {
            self.with(|core, state| {
                // SAFETY: called on the queue.
                let manager_state = unsafe { central.state() };
                debug!("Bluetooth central state: {}", manager_state.0);
                core.apply_scan(state);
                if let Some(reason) = unusable(manager_state) {
                    let pending: Vec<u64> = state.exchanges.keys().copied().collect();
                    for address in pending {
                        core.finish(state, address, None, Err(reason.into()));
                    }
                }
            });
        }

        #[unsafe(method(centralManager:didDiscoverPeripheral:advertisementData:RSSI:))]
        fn did_discover(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            data: &NSDictionary<NSString, AnyObject>,
            rssi: &NSNumber,
        ) {
            // SAFETY: static NSString constants of CoreBluetooth.
            let (manufacturer_key, services_key, connectable_key) = unsafe {
                (
                    CBAdvertisementDataManufacturerDataKey,
                    CBAdvertisementDataServiceUUIDsKey,
                    CBAdvertisementDataIsConnectable,
                )
            };
            let manufacturer = data
                .objectForKey(manufacturer_key)
                .and_then(|object| object.downcast::<NSData>().ok())
                .map(|data| data.to_vec());
            let payload = manufacturer.as_deref().and_then(freedrop_payload);
            let server = data
                .objectForKey(services_key)
                .and_then(|object| object.downcast::<NSArray>().ok())
                .is_some_and(|services| advertises_service(&services));
            if payload.is_none() && !server {
                return;
            }
            let connectable = data
                .objectForKey(connectable_key)
                .and_then(|object| object.downcast::<NSNumber>().ok())
                .map(|number| number.as_bool());
            let address = peripheral_address(peripheral);
            let Some(core) = self.ivars().upgrade() else {
                return;
            };
            {
                let mut state = lock(&core.state);
                let now = Instant::now();
                if state.seen.len() >= MAX_SEEN && !state.seen.contains_key(&address) {
                    let busy: Vec<u64> = state.exchanges.keys().copied().collect();
                    if let Some(oldest) = state
                        .seen
                        .iter()
                        .filter(|(address, _)| !busy.contains(address))
                        .min_by_key(|(_, seen)| seen.at)
                        .map(|(&address, _)| address)
                    {
                        state.seen.remove(&oldest);
                    }
                }
                let entry = state.seen.entry(address).or_insert_with(|| Seen {
                    peripheral: peripheral.retain(),
                    connectable: None,
                    server: false,
                    rssi: i64::MIN,
                    at: now,
                });
                entry.at = now;
                entry.rssi = rssi.as_i64();
                entry.server |= server;
                if connectable.is_some() {
                    entry.connectable = connectable;
                }
            }
            if let (Some(payload), Some(sink)) = (payload, core.sink()) {
                sink.received(payload, address);
            }
        }

        #[unsafe(method(centralManager:didConnectPeripheral:))]
        fn did_connect(&self, _central: &CBCentralManager, peripheral: &CBPeripheral) {
            let services = NSArray::from_retained_slice(&[cb_uuid(SERVICE_UUID)]);
            // SAFETY: called on the queue.
            unsafe { peripheral.discoverServices(Some(&services)) };
        }

        #[unsafe(method(centralManager:didFailToConnectPeripheral:error:))]
        fn did_fail_to_connect(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            let reason = error.map_or_else(|| "cannot connect".into(), describe);
            self.fail(peripheral, reason);
        }

        #[unsafe(method(centralManager:didDisconnectPeripheral:error:))]
        fn did_disconnect(
            &self,
            _central: &CBCentralManager,
            peripheral: &CBPeripheral,
            error: Option<&NSError>,
        ) {
            let reason = error.map_or_else(|| "disconnected".into(), describe);
            self.fail(peripheral, reason);
        }
    }

    unsafe impl CBPeripheralDelegate for Delegate {
        #[unsafe(method(peripheral:didDiscoverServices:))]
        fn did_discover_services(&self, peripheral: &CBPeripheral, error: Option<&NSError>) {
            if let Some(error) = error {
                return self.fail(peripheral, describe(error));
            }
            // SAFETY: called on the queue.
            let service = unsafe { peripheral.services() }.and_then(|services| {
                services
                    .iter()
                    .find(|service| has_uuid(service, SERVICE_UUID))
            });
            match service {
                Some(service) => {
                    let wanted = NSArray::from_retained_slice(&[cb_uuid(CHARACTERISTIC_UUID)]);
                    // SAFETY: called on the queue.
                    unsafe { peripheral.discoverCharacteristics_forService(Some(&wanted), &service) };
                }
                None => self.fail(peripheral, "the device has no FreeDrop service".into()),
            }
        }

        #[unsafe(method(peripheral:didDiscoverCharacteristicsForService:error:))]
        fn did_discover_characteristics(
            &self,
            peripheral: &CBPeripheral,
            service: &CBService,
            error: Option<&NSError>,
        ) {
            if let Some(error) = error {
                return self.fail(peripheral, describe(error));
            }
            // SAFETY: called on the queue.
            let characteristic = unsafe { service.characteristics() }.and_then(|all| {
                all.iter()
                    .find(|c| has_uuid(c, CHARACTERISTIC_UUID))
            });
            let Some(characteristic) = characteristic else {
                return self.fail(peripheral, "the device has no FreeDrop characteristic".into());
            };
            let address = peripheral_address(peripheral);
            self.with(|_, state| {
                if let Some(exchange) = state.exchanges.get(&address) {
                    let data = NSData::with_bytes(&exchange.written);
                    // SAFETY: called on the queue. A value longer than one
                    // packet is sent as a long write by CoreBluetooth.
                    unsafe {
                        peripheral.writeValue_forCharacteristic_type(
                            &data,
                            &characteristic,
                            CBCharacteristicWriteType::WithResponse,
                        )
                    };
                }
            });
        }

        #[unsafe(method(peripheral:didWriteValueForCharacteristic:error:))]
        fn did_write(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            if let Some(error) = error {
                return self.fail(peripheral, describe(error));
            }
            // SAFETY: called on the queue.
            unsafe { peripheral.readValueForCharacteristic(characteristic) };
        }

        #[unsafe(method(peripheral:didUpdateValueForCharacteristic:error:))]
        fn did_read(
            &self,
            peripheral: &CBPeripheral,
            characteristic: &CBCharacteristic,
            error: Option<&NSError>,
        ) {
            if let Some(error) = error {
                return self.fail(peripheral, describe(error));
            }
            // SAFETY: called on the queue.
            let value = unsafe { characteristic.value() }.map_or_else(Vec::new, |data| data.to_vec());
            let address = peripheral_address(peripheral);
            self.with(|core, state| core.finish(state, address, None, Ok(value)));
        }
    }

    unsafe impl CBPeripheralManagerDelegate for Delegate {
        #[unsafe(method(peripheralManagerDidUpdateState:))]
        fn manager_did_update_state(&self, _manager: &CBPeripheralManager) {
            self.with(|core, state| core.apply_advert(state));
        }

        #[unsafe(method(peripheralManagerDidStartAdvertising:error:))]
        fn did_start_advertising(&self, _manager: &CBPeripheralManager, error: Option<&NSError>) {
            let Some(core) = self.ivars().upgrade() else {
                return;
            };
            if let Some(sink) = core.sink() {
                sink.advertising(match error {
                    Some(error) => AdvertisingStatus::Failed(describe(error)),
                    None => AdvertisingStatus::On,
                });
            }
        }

        #[unsafe(method(peripheralManager:didAddService:error:))]
        fn did_add_service(
            &self,
            _manager: &CBPeripheralManager,
            _service: &CBService,
            error: Option<&NSError>,
        ) {
            if let Some(error) = error {
                warn!("cannot publish the FreeDrop GATT service: {}", describe(error));
                self.with(|_, state| {
                    if let Some(objects) = &mut state.objects {
                        objects.service_added = false;
                    }
                });
            }
        }

        #[unsafe(method(peripheralManager:didReceiveReadRequest:))]
        fn did_receive_read(&self, manager: &CBPeripheralManager, request: &CBATTRequest) {
            let sink = self.ivars().upgrade().and_then(|core| core.sink().cloned());
            // SAFETY: called on the queue.
            unsafe {
                let result = match sink {
                    Some(sink) if has_uuid(&request.characteristic(), CHARACTERISTIC_UUID) => {
                        let client = request.central().identifier().UUIDString().to_string();
                        let value = sink.read(&client, request.offset());
                        request.setValue(Some(&NSData::from_vec(value)));
                        CBATTError::Success
                    }
                    _ => CBATTError::ReadNotPermitted,
                };
                manager.respondToRequest_withResult(request, result);
            }
        }

        #[unsafe(method(peripheralManager:didReceiveWriteRequests:))]
        fn did_receive_writes(&self, manager: &CBPeripheralManager, requests: &NSArray<CBATTRequest>) {
            let Some(first) = requests.firstObject() else {
                return;
            };
            let sink = self.ivars().upgrade().and_then(|core| core.sink().cloned());
            // SAFETY: called on the queue. CoreBluetooth wants one response,
            // to the first request, for the whole batch.
            unsafe {
                let accepted = sink.is_some_and(|sink| {
                    requests.iter().all(|request| {
                        if !has_uuid(&request.characteristic(), CHARACTERISTIC_UUID) {
                            return false;
                        }
                        let client = request.central().identifier().UUIDString().to_string();
                        let value = request.value().map_or_else(Vec::new, |data| data.to_vec());
                        sink.written(&client, request.offset(), &value)
                    })
                });
                let result = if accepted {
                    CBATTError::Success
                } else {
                    CBATTError::WriteNotPermitted
                };
                manager.respondToRequest_withResult(&first, result);
            }
        }
    }
);

impl Delegate {
    fn new(core: Weak<Core>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(core);
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }

    /// Run `work` with the state locked. Delegate methods run on the queue.
    fn with(&self, work: impl FnOnce(&Arc<Core>, &mut State)) {
        if let Some(core) = self.ivars().upgrade() {
            let mut state = lock(&core.state);
            work(&core, &mut state);
        }
    }

    /// The exchange with `peripheral` failed.
    fn fail(&self, peripheral: &CBPeripheral, reason: String) {
        let address = peripheral_address(peripheral);
        self.with(|core, state| core.finish(state, address, None, Err(reason)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_the_payload_in_manufacturer_data() {
        assert_eq!(
            freedrop_payload(&[0xFF, 0xFF, MAGIC, 0x30, 1]),
            Some(&[MAGIC, 0x30, 1][..])
        );
        assert_eq!(freedrop_payload(&[0x4C, 0x00, MAGIC]), None);
        assert_eq!(freedrop_payload(&[0xFF, 0xFF, 0x00]), None);
        assert_eq!(freedrop_payload(&[0xFF]), None);
    }

    #[test]
    fn addresses_come_from_the_identifier() {
        assert_eq!(
            address_from_text("01020304-0506-0708-090A-0B0C0D0E0F10"),
            0x0102_0304_0506
        );
        let uuid = NSUUID::from_string(&NSString::from_str("A1B2C3D4-E5F6-0708-090A-0B0C0D0E0F10"))
            .expect("a valid UUID");
        assert_eq!(address_of(&uuid), 0xA1B2_C3D4_E5F6);
    }
}
