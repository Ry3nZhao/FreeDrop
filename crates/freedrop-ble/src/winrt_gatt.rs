//! Windows side of the GATT exchange (see [`crate::gatt`]).
//!
//! The server is a `GattServiceProvider`. Windows advertises it in an
//! advertising set of its own - connectable, carrying the service UUID -
//! next to the manufacturer data of the publisher, which is not connectable.
//! The client connects by address without pairing.
//!
//! All WinRT calls here block, so they run on threads that may.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use tracing::{debug, warn};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristicProperties, GattCommunicationStatus, GattLocalCharacteristic,
    GattLocalCharacteristicParameters, GattProtectionLevel, GattProtocolError,
    GattReadRequestedEventArgs, GattServiceProvider, GattServiceProviderAdvertisingParameters,
    GattWriteOption, GattWriteRequestedEventArgs,
};
use windows::Devices::Bluetooth::{
    BluetoothAdapter, BluetoothAddressType, BluetoothCacheMode, BluetoothError, BluetoothLEDevice,
};
use windows::Foundation::TypedEventHandler;
use windows::core::{GUID, Ref};

use crate::gatt::{CHARACTERISTIC_UUID, Exchanges, GattClient, SERVICE_UUID};
use crate::tracker::lock;
use crate::winrt::{from_buffer, to_buffer};

/// Upper bound for one exchange as a client.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);
/// How long an advertiser is remembered after it was last heard.
const PEER_MEMORY: Duration = Duration::from_secs(30);

fn failed(what: &str) -> windows::core::Error {
    windows::core::Error::new(windows::core::HRESULT(0x8000_4005_u32 as i32), what)
}

/// The running GATT server.
pub(crate) struct GattServer {
    provider: GattServiceProvider,
    /// Keeps the characteristic and its handlers alive.
    _characteristic: GattLocalCharacteristic,
}

impl GattServer {
    /// Create the service. Blocks.
    pub(crate) fn create(exchanges: Arc<Exchanges>) -> windows::core::Result<GattServer> {
        let adapter = BluetoothAdapter::GetDefaultAsync()?.join()?;
        if !adapter.IsPeripheralRoleSupported()? {
            return Err(failed("the Bluetooth adapter cannot accept connections"));
        }
        let created = GattServiceProvider::CreateAsync(GUID::from_u128(SERVICE_UUID))?.join()?;
        if created.Error()? != BluetoothError::Success {
            return Err(failed("the system refused to create the GATT service"));
        }
        let provider = created.ServiceProvider()?;

        let parameters = GattLocalCharacteristicParameters::new()?;
        parameters.SetCharacteristicProperties(
            GattCharacteristicProperties::Read | GattCharacteristicProperties::Write,
        )?;
        // No pairing: the exchange is not trusted with anything.
        parameters.SetReadProtectionLevel(GattProtectionLevel::Plain)?;
        parameters.SetWriteProtectionLevel(GattProtectionLevel::Plain)?;
        let created = provider
            .Service()?
            .CreateCharacteristicAsync(GUID::from_u128(CHARACTERISTIC_UUID), &parameters)?
            .join()?;
        if created.Error()? != BluetoothError::Success {
            return Err(failed(
                "the system refused to create the GATT characteristic",
            ));
        }
        let characteristic = created.Characteristic()?;

        let on_write = exchanges.clone();
        characteristic.WriteRequested(&TypedEventHandler::new(
            move |_, args: Ref<GattWriteRequestedEventArgs>| {
                let args = args.ok()?;
                let deferral = args.GetDeferral()?;
                let outcome = (|| {
                    let client = args.Session()?.DeviceId()?.Id()?.to_string();
                    let request = args.GetRequestAsync()?.join()?;
                    let bytes = from_buffer(&request.Value()?)?;
                    let accepted = on_write.written(&client, request.Offset()? as usize, &bytes);
                    if request.Option()? == GattWriteOption::WriteWithResponse {
                        if accepted {
                            request.Respond()?;
                        } else {
                            request.RespondWithProtocolError(
                                GattProtocolError::InvalidAttributeValueLength()?,
                            )?;
                        }
                    }
                    Ok(())
                })();
                deferral.Complete()?;
                outcome
            },
        ))?;
        characteristic.ReadRequested(&TypedEventHandler::new(
            move |_, args: Ref<GattReadRequestedEventArgs>| {
                let args = args.ok()?;
                let deferral = args.GetDeferral()?;
                let outcome = (|| {
                    let client = args.Session()?.DeviceId()?.Id()?.to_string();
                    let request = args.GetRequestAsync()?.join()?;
                    let value = exchanges.read(&client, request.Offset()? as usize);
                    request.RespondWithValue(&to_buffer(&value)?)
                })();
                deferral.Complete()?;
                outcome
            },
        ))?;
        Ok(GattServer {
            provider,
            _characteristic: characteristic,
        })
    }

    /// Accept connections, or stop doing so.
    pub(crate) fn advertise(&self, on: bool) -> windows::core::Result<()> {
        if on {
            let parameters = GattServiceProviderAdvertisingParameters::new()?;
            parameters.SetIsConnectable(true)?;
            // Puts the service UUID into the advertisement, which is how
            // other devices find the address to connect to.
            parameters.SetIsDiscoverable(true)?;
            self.provider.StartAdvertisingWithParameters(&parameters)
        } else {
            self.provider.StopAdvertising()
        }
    }
}

/// What the watcher learned about one advertiser.
struct Peer {
    kind: BluetoothAddressType,
    connectable: bool,
    /// Its advertisement carries the FreeDrop service UUID.
    server: bool,
    rssi: i16,
    heard: Instant,
}

/// Advertisers of interest, by address. Filled by the watcher.
#[derive(Default)]
pub(crate) struct Peers(Mutex<HashMap<u64, Peer>>);

impl Peers {
    pub(crate) fn heard(
        &self,
        address: u64,
        kind: BluetoothAddressType,
        connectable: bool,
        server: bool,
        rssi: i16,
    ) {
        let now = Instant::now();
        let mut peers = lock(&self.0);
        peers.retain(|_, peer| now.duration_since(peer.heard) < PEER_MEMORY);
        let peer = peers.entry(address).or_insert(Peer {
            kind,
            connectable,
            server,
            rssi,
            heard: now,
        });
        // One address may send several kinds of advertisement; remember the
        // most useful answer to each question.
        peer.kind = kind;
        peer.connectable |= connectable;
        peer.server |= server;
        peer.rssi = rssi;
        peer.heard = now;
    }
}

/// GATT client on top of what the watcher knows.
pub(crate) struct WinClient(pub(crate) Arc<Peers>);

fn exchange(
    address: u64,
    kind: BluetoothAddressType,
    written: &[u8],
) -> windows::core::Result<Vec<u8>> {
    let cache = BluetoothCacheMode::Uncached;
    let device =
        BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(address, kind)?
            .join()?;
    let outcome = (|| {
        let services = device
            .GetGattServicesForUuidWithCacheModeAsync(GUID::from_u128(SERVICE_UUID), cache)?
            .join()?;
        if services.Status()? != GattCommunicationStatus::Success {
            return Err(failed("the device cannot be reached"));
        }
        let service = services
            .Services()?
            .GetAt(0)
            .map_err(|_| failed("the device does not offer the FreeDrop service"))?;
        let outcome = (|| {
            let characteristics = service
                .GetCharacteristicsForUuidWithCacheModeAsync(
                    GUID::from_u128(CHARACTERISTIC_UUID),
                    cache,
                )?
                .join()?;
            if characteristics.Status()? != GattCommunicationStatus::Success {
                return Err(failed("the FreeDrop service cannot be opened"));
            }
            let characteristic = characteristics
                .Characteristics()?
                .GetAt(0)
                .map_err(|_| failed("the FreeDrop service is incomplete"))?;
            let write = characteristic
                .WriteValueWithResultAsync(&to_buffer(written)?)?
                .join()?;
            if write.Status()? != GattCommunicationStatus::Success {
                return Err(failed("the request was not accepted"));
            }
            let read = characteristic.ReadValueWithCacheModeAsync(cache)?.join()?;
            if read.Status()? != GattCommunicationStatus::Success {
                return Err(failed("the response could not be read"));
            }
            from_buffer(&read.Value()?)
        })();
        let _ = service.Close();
        outcome
    })();
    // Closing the device drops the connection.
    let _ = device.Close();
    outcome
}

impl GattClient for WinClient {
    fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String> {
        let kind = lock(&self.0.0)
            .get(&address)
            .map_or(BluetoothAddressType::Random, |peer| peer.kind);
        // A connection attempt to a device that left can hang for a long
        // time; wait for it on the side and give up when it takes too long.
        let (sender, receiver) = mpsc::channel();
        let bytes = written.to_vec();
        std::thread::spawn(move || {
            let _ = sender.send(exchange(address, kind, &bytes));
        });
        match receiver.recv_timeout(EXCHANGE_TIMEOUT) {
            Ok(Ok(read)) => Ok(read),
            Ok(Err(err)) => Err(format!("Bluetooth: {}", err.message())),
            Err(_) => Err("Bluetooth: the device did not answer in time".into()),
        }
    }

    fn connectable(&self, address: u64) -> Option<bool> {
        lock(&self.0.0).get(&address).map(|peer| peer.connectable)
    }

    fn servers(&self) -> Vec<u64> {
        let now = Instant::now();
        let peers = lock(&self.0.0);
        let mut servers: Vec<(&u64, &Peer)> = peers
            .iter()
            .filter(|(_, peer)| {
                peer.server && peer.connectable && now.duration_since(peer.heard) < PEER_MEMORY
            })
            .collect();
        servers.sort_by_key(|(_, peer)| std::cmp::Reverse(peer.rssi));
        servers.into_iter().map(|(address, _)| *address).collect()
    }
}

/// Create the server and switch its advertising, logging instead of failing:
/// a machine that cannot accept Bluetooth connections still discovers.
pub(crate) fn sync_server(slot: &Mutex<Option<GattServer>>, exchanges: &Arc<Exchanges>, on: bool) {
    let mut slot = lock(slot);
    if slot.is_none() {
        if !on {
            return;
        }
        match GattServer::create(exchanges.clone()) {
            Ok(server) => *slot = Some(server),
            Err(err) => {
                warn!("cannot be asked over Bluetooth: {}", err.message());
                return;
            }
        }
    }
    if let Some(server) = slot.as_ref() {
        match server.advertise(on) {
            Ok(()) => debug!("accepting Bluetooth connections: {on}"),
            Err(err) => warn!("cannot change Bluetooth connectability: {}", err.message()),
        }
    }
}
