//! Linux side of the GATT exchange (see [`crate::gatt`]).
//!
//! The server is a GATT application registered with BlueZ; BlueZ itself
//! takes care of long writes and reads and hands over each piece with its
//! offset. The client connects to a device BlueZ has seen while scanning,
//! by address, without pairing.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use bluer::gatt::WriteOp;
use bluer::gatt::local::{
    Application, Characteristic, CharacteristicRead, CharacteristicWrite,
    CharacteristicWriteMethod, ReqError, Service,
};
use bluer::gatt::remote::CharacteristicWriteRequest;
use bluer::{Adapter, Device, Uuid};
use futures::FutureExt;
use tracing::debug;

use crate::bluez::{Shared, from_u64};
use crate::gatt::{CHARACTERISTIC_UUID, Exchanges, GattClient, SERVICE_UUID};
use crate::tracker::lock;

/// Upper bound for one exchange as a client.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(8);
/// Upper bound for setting up the connection. BlueZ cannot tell whether an
/// advertisement accepts connections, so the address an advertisement came
/// from is always tried first; when that one does not (Windows), the
/// attempt must give up early enough for the next candidate to get its turn
/// within the time an introduction may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
/// How long a device advertising the service is remembered after it was
/// last heard of. BlueZ reports the service UUID once per device and a new
/// signal strength only when it changed, and drops a device that went
/// silent, so this is only a backstop.
const SERVER_MEMORY: Duration = Duration::from_secs(120);

/// The GATT application with the FreeDrop service, answering from
/// `exchanges`.
pub(crate) fn application(exchanges: Arc<Exchanges>) -> Application {
    let on_read = exchanges.clone();
    let on_write = exchanges;
    Application {
        services: vec![Service {
            uuid: Uuid::from_u128(SERVICE_UUID),
            primary: true,
            characteristics: vec![Characteristic {
                uuid: Uuid::from_u128(CHARACTERISTIC_UUID),
                // No encryption flags: no pairing, the exchange is not
                // trusted with anything.
                read: Some(CharacteristicRead {
                    read: true,
                    fun: Box::new(move |request| {
                        let exchanges = on_read.clone();
                        async move {
                            let client = request.device_address.to_string();
                            let offset = usize::from(request.offset);
                            // Answering calls into the node, which may block.
                            tokio::task::spawn_blocking(move || exchanges.read(&client, offset))
                                .await
                                .map_err(|_| ReqError::Failed)
                        }
                        .boxed()
                    }),
                    ..Default::default()
                }),
                write: Some(CharacteristicWrite {
                    write: true,
                    method: CharacteristicWriteMethod::Fun(Box::new(move |value, request| {
                        let exchanges = on_write.clone();
                        async move {
                            let client = request.device_address.to_string();
                            if exchanges.written(&client, usize::from(request.offset), &value) {
                                Ok(())
                            } else {
                                Err(ReqError::InvalidValueLength)
                            }
                        }
                        .boxed()
                    })),
                    ..Default::default()
                }),
                ..Default::default()
            }],
            ..Default::default()
        }],
        ..Default::default()
    }
}

/// What the scanner learned about a device advertising the service.
struct Server {
    rssi: i16,
    heard: Instant,
}

/// Devices advertising the FreeDrop service (Windows does so from an
/// address of its own), by address. Filled by the scanner.
#[derive(Default)]
pub(crate) struct Peers(Mutex<HashMap<u64, Server>>);

impl Peers {
    pub(crate) fn heard(&self, address: u64, rssi: Option<i16>) {
        let now = Instant::now();
        let mut servers = lock(&self.0);
        servers.retain(|_, server| now.duration_since(server.heard) < SERVER_MEMORY);
        let server = servers.entry(address).or_insert(Server {
            rssi: i16::MIN,
            heard: now,
        });
        if let Some(rssi) = rssi {
            server.rssi = rssi;
        }
        server.heard = now;
    }

    /// A new signal strength; BlueZ reports it only when it changed.
    pub(crate) fn signal(&self, address: u64, rssi: i16) {
        if let Some(server) = lock(&self.0).get_mut(&address) {
            server.rssi = rssi;
            server.heard = Instant::now();
        }
    }

    /// BlueZ dropped the device: it has not been heard for a while.
    pub(crate) fn forget(&self, address: u64) {
        lock(&self.0).remove(&address);
    }
}

/// GATT client on top of what the scanner knows.
pub(crate) struct BluezClient(pub(crate) Arc<Shared>);

async fn talk(device: &Device, written: &[u8]) -> bluer::Result<Option<Vec<u8>>> {
    if !device.is_connected().await? {
        match tokio::time::timeout(CONNECT_TIMEOUT, device.connect()).await {
            Ok(connected) => connected?,
            Err(_) => return Ok(None),
        }
    }
    for service in device.services().await? {
        if service.uuid().await? != Uuid::from_u128(SERVICE_UUID) {
            continue;
        }
        for characteristic in service.characteristics().await? {
            if characteristic.uuid().await? != Uuid::from_u128(CHARACTERISTIC_UUID) {
                continue;
            }
            let request = CharacteristicWriteRequest {
                op_type: WriteOp::Request,
                ..Default::default()
            };
            characteristic.write_ext(written, &request).await?;
            return Ok(Some(characteristic.read().await?));
        }
    }
    Err(bluer::Error {
        kind: bluer::ErrorKind::NotFound,
        message: "the device does not offer the FreeDrop service".into(),
    })
}

async fn exchange(
    adapter: Adapter,
    address: u64,
    written: Vec<u8>,
) -> std::result::Result<Vec<u8>, String> {
    let device = adapter
        .device(from_u64(address))
        .map_err(|err| format!("Bluetooth: {err}"))?;
    // Somebody else's connection to the device (it may be asking us at the
    // same time) is used and left alone.
    let ours = !device.is_connected().await.unwrap_or(false);
    let outcome = tokio::time::timeout(EXCHANGE_TIMEOUT, talk(&device, &written)).await;
    if ours {
        // Also cancels a connection attempt still in progress.
        let _ = device.disconnect().await;
    }
    match outcome {
        Ok(Ok(Some(read))) => Ok(read),
        Ok(Ok(None)) => Err("Bluetooth: the device does not accept connections".into()),
        Ok(Err(err)) => Err(format!("Bluetooth: {err}")),
        Err(_) => Err("Bluetooth: the device did not answer in time".into()),
    }
}

impl GattClient for BluezClient {
    fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String> {
        let radio = lock(&self.0.radio)
            .clone()
            .ok_or("Bluetooth is not available")?;
        let (sender, receiver) = mpsc::channel();
        let bytes = written.to_vec();
        radio.runtime.spawn(async move {
            let _ = sender.send(exchange(radio.adapter, address, bytes).await);
        });
        // `exchange` gives up on its own; this only guards against a D-Bus
        // call that never returns.
        match receiver.recv_timeout(EXCHANGE_TIMEOUT + Duration::from_secs(2)) {
            Ok(outcome) => outcome,
            Err(_) => {
                debug!("Bluetooth exchange did not finish");
                Err("Bluetooth: the device did not answer in time".into())
            }
        }
    }

    fn connectable(&self, _address: u64) -> Option<bool> {
        // BlueZ does not say.
        None
    }

    fn servers(&self) -> Vec<u64> {
        let now = Instant::now();
        let known = lock(&self.0.peers.0);
        let mut servers: Vec<(&u64, &Server)> = known
            .iter()
            .filter(|(_, server)| now.duration_since(server.heard) < SERVER_MEMORY)
            .collect();
        servers.sort_by_key(|(_, server)| std::cmp::Reverse(server.rssi));
        servers.into_iter().map(|(address, _)| *address).collect()
    }
}
