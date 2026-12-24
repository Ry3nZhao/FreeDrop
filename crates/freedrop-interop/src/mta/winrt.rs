//! The MTA radio on Windows: WinRT Bluetooth LE and Wi-Fi.
//!
//! - Scanning: an active watcher (the phone's name is in its scan
//!   response) whose reports are put together by [`Sightings`].
//! - GATT client: connect by address without pairing, read the status
//!   characteristic, write the P2P characteristic. Windows does long reads
//!   and writes itself.
//! - Advertising: a `GattServiceProvider` for the MTA service (connectable)
//!   and the MTA advertisement in legacy publishers. Windows cannot send a
//!   scan response, so the advertisement goes out as two advertisements
//!   (service UUID with the flags entry, then the name entry); whether
//!   phones put them together is to be seen with real phones, which is why
//!   [`Radio::limits`] reports it.
//! - Groups: we send over a legacy-mode Wi-Fi Direct group from
//!   `freedrop-link`; to receive we join the phone's `DIRECT-` network as
//!   an ordinary Wi-Fi network, which takes the computer off its usual
//!   Wi-Fi until the transfer ends, unless the adapter can do both.
//!
//! Nothing here is run by the tests: they cover the parts in
//! [`super::radio`] and the protocol over a simulated radio.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use freedrop_core::backend::Link;
use tokio::sync::mpsc;
use tracing::{debug, warn};
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementDataSection, BluetoothLEAdvertisementPublisher,
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher,
    BluetoothLEAdvertisementWatcherStoppedEventArgs, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::GenericAttributeProfile::{
    GattCharacteristic, GattCharacteristicProperties, GattCommunicationStatus, GattDeviceService,
    GattLocalCharacteristic, GattLocalCharacteristicParameters, GattLocalService,
    GattProtectionLevel, GattProtocolError, GattReadRequestedEventArgs, GattServiceProvider,
    GattServiceProviderAdvertisingParameters, GattWriteOption, GattWriteRequestedEventArgs,
};
use windows::Devices::Bluetooth::{
    BluetoothAdapter, BluetoothAddressType, BluetoothCacheMode, BluetoothError, BluetoothLEDevice,
};
use windows::Devices::WiFi::{
    WiFiAccessStatus, WiFiAdapter, WiFiConnectionStatus, WiFiReconnectionKind,
};
use windows::Foundation::TypedEventHandler;
use windows::Security::Credentials::PasswordCredential;
use windows::Storage::Streams::{DataReader, DataWriter, IBuffer};
use windows::core::{GUID, HSTRING, Ref};

use super::radio::{self, Reassembly, Sightings};
use super::wire::{self, Advert};
use super::{Group, Radio, Sighting, StatusFn, WriteFn};
use crate::{Error, Result};

/// One GATT exchange with a phone, connection included.
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
/// Finding and joining the phone's group.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// Getting an address on it.
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(15);
const POLL: Duration = Duration::from_millis(200);
const SCAN_ATTEMPTS: usize = 3;

/// What [`Radio::limits`] says on Windows.
const LIMITS: &str = "Windows cannot send a Bluetooth scan response, so phones may not list \
                      this computer as a receiver; sending to phones is not affected";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn bt(err: windows::core::Error) -> Error {
    Error::Unsupported(format!("Bluetooth: {}", err.message()))
}

fn wifi(err: windows::core::Error) -> Error {
    Error::Unsupported(format!("Wi-Fi: {}", err.message()))
}

fn failed(what: &str) -> Error {
    Error::Unsupported(what.to_owned())
}

fn timed_out(what: &str) -> Error {
    Error::Io(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        what.to_owned(),
    ))
}

fn guid(uuid: &str) -> GUID {
    GUID::from_u128(radio::uuid128(uuid).expect("valid constant"))
}

fn to_buffer(bytes: &[u8]) -> windows::core::Result<IBuffer> {
    let writer = DataWriter::new()?;
    writer.WriteBytes(bytes)?;
    writer.DetachBuffer()
}

fn from_buffer(buffer: &IBuffer) -> windows::core::Result<Vec<u8>> {
    let mut bytes = vec![0u8; buffer.Length()? as usize];
    if !bytes.is_empty() {
        DataReader::FromBuffer(buffer)?.ReadBytes(&mut bytes)?;
    }
    Ok(bytes)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Io(std::io::Error::other(e)))?
}

/// The GATT service and advertisements while we may be found.
struct Advertising {
    provider: GattServiceProvider,
    _characteristics: [GattLocalCharacteristic; 2],
    publishers: Vec<BluetoothLEAdvertisementPublisher>,
}

impl Drop for Advertising {
    fn drop(&mut self) {
        for publisher in &self.publishers {
            let _ = publisher.Stop();
        }
        let _ = self.provider.StopAdvertising();
    }
}

#[derive(Default)]
struct Inner {
    advertising: Mutex<Option<Advertising>>,
    watcher: Mutex<Option<BluetoothLEAdvertisementWatcher>>,
    /// Address type of each phone heard, for connecting to it.
    kinds: Arc<Mutex<HashMap<u64, BluetoothAddressType>>>,
}

/// Bluetooth LE and Wi-Fi of this Windows machine, for MTA.
#[derive(Default)]
pub struct WinRadio(Arc<Inner>);

impl WinRadio {
    /// Nothing is touched until the module starts using it.
    pub fn new() -> Self {
        Self::default()
    }
}

fn local_characteristic(
    service: &GattLocalService,
    uuid: &str,
    properties: GattCharacteristicProperties,
) -> Result<GattLocalCharacteristic> {
    let parameters = GattLocalCharacteristicParameters::new().map_err(bt)?;
    parameters
        .SetCharacteristicProperties(properties)
        .map_err(bt)?;
    // Phones connect without pairing.
    parameters
        .SetReadProtectionLevel(GattProtectionLevel::Plain)
        .map_err(bt)?;
    parameters
        .SetWriteProtectionLevel(GattProtectionLevel::Plain)
        .map_err(bt)?;
    let created = service
        .CreateCharacteristicAsync(guid(uuid), &parameters)
        .map_err(bt)?
        .join()
        .map_err(bt)?;
    if created.Error().map_err(bt)? != BluetoothError::Success {
        return Err(failed(
            "Windows refused to create an MTA GATT characteristic",
        ));
    }
    created.Characteristic().map_err(bt)
}

fn publish(sections: &[(u8, Vec<u8>)]) -> windows::core::Result<BluetoothLEAdvertisementPublisher> {
    let publisher = BluetoothLEAdvertisementPublisher::new()?;
    let data = publisher.Advertisement()?.DataSections()?;
    for (kind, bytes) in sections {
        data.Append(&BluetoothLEAdvertisementDataSection::Create(
            *kind,
            &to_buffer(bytes)?,
        )?)?;
    }
    publisher.Start()?;
    Ok(publisher)
}

fn start_advertising(
    advert: &Advert,
    status: StatusFn,
    writes: mpsc::UnboundedSender<Vec<u8>>,
) -> Result<Advertising> {
    let adapter = BluetoothAdapter::GetDefaultAsync()
        .map_err(bt)?
        .join()
        .map_err(bt)?;
    if !adapter.IsPeripheralRoleSupported().map_err(bt)? {
        return Err(failed(
            "the Bluetooth adapter cannot accept connections from phones",
        ));
    }
    let created = GattServiceProvider::CreateAsync(guid(wire::SERVICE_UUID))
        .map_err(bt)?
        .join()
        .map_err(bt)?;
    if created.Error().map_err(bt)? != BluetoothError::Success {
        return Err(failed("Windows refused to create the MTA GATT service"));
    }
    let provider = created.ServiceProvider().map_err(bt)?;
    let service = provider.Service().map_err(bt)?;

    let status_characteristic = local_characteristic(
        &service,
        wire::CHAR_STATUS_UUID,
        GattCharacteristicProperties::Read,
    )?;
    status_characteristic
        .ReadRequested(&TypedEventHandler::new(
            move |_, args: Ref<GattReadRequestedEventArgs>| {
                let args = args.ok()?;
                let deferral = args.GetDeferral()?;
                let outcome = (|| {
                    let request = args.GetRequestAsync()?.join()?;
                    let value = status();
                    // Long reads come in pieces at growing offsets.
                    let offset = (request.Offset()? as usize).min(value.len());
                    request.RespondWithValue(&to_buffer(&value[offset..])?)
                })();
                deferral.Complete()?;
                outcome
            },
        ))
        .map_err(bt)?;

    let p2p_characteristic = local_characteristic(
        &service,
        wire::CHAR_P2P_UUID,
        GattCharacteristicProperties::Write | GattCharacteristicProperties::WriteWithoutResponse,
    )?;
    let reassembly = Mutex::new(Reassembly::default());
    p2p_characteristic
        .WriteRequested(&TypedEventHandler::new(
            move |_, args: Ref<GattWriteRequestedEventArgs>| {
                let args = args.ok()?;
                let deferral = args.GetDeferral()?;
                let outcome = (|| {
                    let client = args.Session()?.DeviceId()?.Id()?.to_string();
                    let request = args.GetRequestAsync()?.join()?;
                    let bytes = from_buffer(&request.Value()?)?;
                    let written =
                        lock(&reassembly).write(&client, request.Offset()? as usize, &bytes);
                    if let Ok(Some(whole)) = &written {
                        let _ = writes.send(whole.clone());
                    }
                    if request.Option()? == GattWriteOption::WriteWithResponse {
                        match written {
                            Ok(_) => request.Respond()?,
                            Err(radio::BadWrite) => request
                                .RespondWithProtocolError(GattProtocolError::InvalidOffset()?)?,
                        }
                    }
                    Ok(())
                })();
                deferral.Complete()?;
                outcome
            },
        ))
        .map_err(bt)?;

    let parameters = GattServiceProviderAdvertisingParameters::new().map_err(bt)?;
    parameters.SetIsConnectable(true).map_err(bt)?;
    parameters.SetIsDiscoverable(true).map_err(bt)?;
    provider
        .StartAdvertisingWithParameters(&parameters)
        .map_err(bt)?;

    // Android sends the first two sections as the advertisement and the
    // name in the scan response; Windows can only send advertisements.
    let sections = radio::advert_sections(advert);
    let mut publishers = Vec::new();
    for part in [&sections[..2], &sections[2..]] {
        match publish(part) {
            Ok(publisher) => publishers.push(publisher),
            Err(err) => warn!(
                "MTA: Windows refused part of the advertisement: {}",
                err.message()
            ),
        }
    }
    if publishers.is_empty() {
        let _ = provider.StopAdvertising();
        return Err(failed("Windows refused the MTA Bluetooth advertisement"));
    }
    debug!("MTA: advertising as {:?}", advert.name);
    Ok(Advertising {
        provider,
        _characteristics: [status_characteristic, p2p_characteristic],
        publishers,
    })
}

fn start_watcher(
    found: mpsc::UnboundedSender<Sighting>,
    kinds: Arc<Mutex<HashMap<u64, BluetoothAddressType>>>,
) -> Result<BluetoothLEAdvertisementWatcher> {
    let watcher = BluetoothLEAdvertisementWatcher::new().map_err(bt)?;
    // The phone's name is in its scan response, which only active scanning
    // asks for.
    watcher
        .SetScanningMode(BluetoothLEScanningMode::Active)
        .map_err(bt)?;
    let sightings = Mutex::new(Sightings::default());
    watcher
        .Received(&TypedEventHandler::new(
            move |_, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
                let args = args.ok()?;
                let address = args.BluetoothAddress()?;
                let mut sections = Vec::new();
                for section in args.Advertisement()?.DataSections()? {
                    sections.push((section.DataType()?, from_buffer(&section.Data()?)?));
                }
                let heard = radio::read_sections(&sections);
                let advert = lock(&sightings).heard(address, heard, Instant::now());
                if let Some(advert) = advert {
                    lock(&kinds).insert(address, args.BluetoothAddressType()?);
                    let _ = found.send(Sighting {
                        handle: radio::handle_of(address),
                        advert,
                    });
                }
                Ok(())
            },
        ))
        .map_err(bt)?;
    watcher
        .Stopped(&TypedEventHandler::new(
            |_, args: Ref<BluetoothLEAdvertisementWatcherStoppedEventArgs>| {
                let error = args.ok()?.Error()?;
                if error != BluetoothError::Success {
                    warn!("MTA: Bluetooth scanning stopped ({})", error.0);
                }
                Ok(())
            },
        ))
        .map_err(bt)?;
    watcher.Start().map_err(bt)?;
    Ok(watcher)
}

fn characteristic(
    service: &GattDeviceService,
    uuid: &str,
    cache: BluetoothCacheMode,
) -> Result<GattCharacteristic> {
    let found = service
        .GetCharacteristicsForUuidWithCacheModeAsync(guid(uuid), cache)
        .map_err(bt)?
        .join()
        .map_err(bt)?;
    if found.Status().map_err(bt)? != GattCommunicationStatus::Success {
        return Err(failed("the phone's MTA service cannot be opened"));
    }
    found
        .Characteristics()
        .map_err(bt)?
        .GetAt(0)
        .map_err(|_| failed("the phone's MTA service is incomplete"))
}

fn exchange_blocking(address: u64, kind: BluetoothAddressType, write: WriteFn) -> Result<()> {
    let cache = BluetoothCacheMode::Uncached;
    let device =
        BluetoothLEDevice::FromBluetoothAddressWithBluetoothAddressTypeAsync(address, kind)
            .map_err(bt)?
            .join()
            .map_err(bt)?;
    let outcome = (|| {
        let services = device
            .GetGattServicesForUuidWithCacheModeAsync(guid(wire::SERVICE_UUID), cache)
            .map_err(bt)?
            .join()
            .map_err(bt)?;
        if services.Status().map_err(bt)? != GattCommunicationStatus::Success {
            return Err(failed("the phone cannot be reached over Bluetooth"));
        }
        let service = services
            .Services()
            .map_err(bt)?
            .GetAt(0)
            .map_err(|_| failed("the phone does not offer the MTA service"))?;
        let outcome = (|| {
            let status = characteristic(&service, wire::CHAR_STATUS_UUID, cache)?;
            let p2p = characteristic(&service, wire::CHAR_P2P_UUID, cache)?;
            let read = status
                .ReadValueWithCacheModeAsync(cache)
                .map_err(bt)?
                .join()
                .map_err(bt)?;
            if read.Status().map_err(bt)? != GattCommunicationStatus::Success {
                return Err(failed("the phone's MTA status could not be read"));
            }
            let answer = write(&from_buffer(&read.Value().map_err(bt)?).map_err(bt)?)?;
            let written = p2p
                .WriteValueWithResultAndOptionAsync(
                    &to_buffer(&answer).map_err(bt)?,
                    GattWriteOption::WriteWithResponse,
                )
                .map_err(bt)?
                .join()
                .map_err(bt)?;
            if written.Status().map_err(bt)? != GattCommunicationStatus::Success {
                return Err(failed("the phone did not take the request"));
            }
            Ok(())
        })();
        let _ = service.Close();
        outcome
    })();
    // Closing the device drops the connection.
    let _ = device.Close();
    outcome
}

/// Ends our Wi-Fi Direct group when dropped.
struct HostLease(Option<Arc<dyn Link>>);

impl Drop for HostLease {
    fn drop(&mut self) {
        if let Some(link) = self.0.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(async move { link.release().await });
        }
    }
}

/// Leaves the phone's network when dropped; Windows then goes back to the
/// network it connects to on its own.
struct JoinLease(WiFiAdapter);

impl Drop for JoinLease {
    fn drop(&mut self) {
        if let Err(err) = self.0.Disconnect() {
            warn!("MTA: leaving the phone's group failed: {}", err.message());
        }
    }
}

fn local_addresses() -> HashSet<Ipv4Addr> {
    freedrop_link::local_ipv4()
        .into_iter()
        .map(|(ip, _)| ip)
        .collect()
}

fn describe(status: WiFiConnectionStatus) -> &'static str {
    match status {
        WiFiConnectionStatus::InvalidCredential => "wrong passphrase",
        WiFiConnectionStatus::NetworkNotAvailable => "network not available",
        WiFiConnectionStatus::Timeout => "timed out",
        WiFiConnectionStatus::AccessRevoked => "access revoked",
        WiFiConnectionStatus::UnsupportedAuthenticationProtocol => "unsupported security",
        _ => "unknown error",
    }
}

fn join_blocking(ssid: &str, psk: &str) -> Result<(WiFiAdapter, HashSet<Ipv4Addr>)> {
    let access = WiFiAdapter::RequestAccessAsync()
        .map_err(wifi)?
        .join()
        .map_err(wifi)?;
    if access != WiFiAccessStatus::Allowed {
        return Err(failed(
            "Windows does not let FreeDrop control Wi-Fi (location access is off)",
        ));
    }
    let adapter = WiFiAdapter::FindAllAdaptersAsync()
        .map_err(wifi)?
        .join()
        .map_err(wifi)?
        .GetAt(0)
        .map_err(|_| failed("this computer has no Wi-Fi adapter"))?;
    let mut network = None;
    for _ in 0..SCAN_ATTEMPTS {
        adapter.ScanAsync().map_err(wifi)?.join().map_err(wifi)?;
        network = adapter
            .NetworkReport()
            .map_err(wifi)?
            .AvailableNetworks()
            .map_err(wifi)?
            .into_iter()
            .find(|n| n.Ssid().is_ok_and(|s| s == ssid));
        if network.is_some() {
            break;
        }
    }
    let network = network.ok_or_else(|| {
        failed(
            "the phone's Wi-Fi Direct group was not found (it may use a band this adapter lacks)",
        )
    })?;
    let before = local_addresses();
    let credential = PasswordCredential::new().map_err(wifi)?;
    credential.SetPassword(&HSTRING::from(psk)).map_err(wifi)?;
    let result = adapter
        .ConnectWithPasswordCredentialAsync(&network, WiFiReconnectionKind::Manual, &credential)
        .map_err(wifi)?
        .join()
        .map_err(wifi)?;
    let status = result.ConnectionStatus().map_err(wifi)?;
    if status != WiFiConnectionStatus::Success {
        return Err(failed(&format!(
            "could not join the phone's group: {}",
            describe(status)
        )));
    }
    Ok((adapter, before))
}

#[async_trait]
impl Radio for WinRadio {
    async fn advertise(
        &self,
        advert: Option<Advert>,
        status: StatusFn,
        writes: mpsc::UnboundedSender<Vec<u8>>,
    ) -> Result<()> {
        let inner = self.0.clone();
        blocking(move || {
            let mut slot = lock(&inner.advertising);
            // Stops the previous one first: one MTA service at a time.
            *slot = None;
            if let Some(advert) = advert {
                *slot = Some(start_advertising(&advert, status, writes)?);
            }
            Ok(())
        })
        .await
    }

    async fn scan(&self, found: Option<mpsc::UnboundedSender<Sighting>>) -> Result<()> {
        let inner = self.0.clone();
        blocking(move || {
            let mut slot = lock(&inner.watcher);
            if let Some(old) = slot.take() {
                let _ = old.Stop();
            }
            lock(&inner.kinds).clear();
            if let Some(found) = found {
                *slot = Some(start_watcher(found, inner.kinds.clone())?);
            }
            Ok(())
        })
        .await
    }

    async fn exchange(&self, handle: &str, write: WriteFn) -> Result<()> {
        let address = radio::address_of(handle).ok_or_else(|| Error::UnknownPeer(handle.into()))?;
        // Phones advertise from random addresses.
        let kind = lock(&self.0.kinds)
            .get(&address)
            .copied()
            .unwrap_or(BluetoothAddressType::Random);
        // A connection to a phone that left can hang for long; the blocked
        // thread finishes on its own.
        let task = tokio::task::spawn_blocking(move || exchange_blocking(address, kind, write));
        match tokio::time::timeout(EXCHANGE_TIMEOUT, task).await {
            Ok(joined) => joined.map_err(|e| Error::Io(std::io::Error::other(e)))?,
            Err(_) => Err(timed_out("the phone did not answer over Bluetooth in time")),
        }
    }

    async fn open_group(&self, _prefer_5ghz: bool) -> Result<Group> {
        // Windows picks the band of a legacy-mode group itself.
        let link = freedrop_link::platform_link()
            .ok_or_else(|| failed("Wi-Fi Direct is not available"))?;
        let hosted = link.host().await?;
        Ok(Group {
            ssid: hosted.ssid.clone(),
            psk: hosted.passphrase.clone(),
            // Windows does not tell; phones join legacy groups by name.
            mac: wire::PLACEHOLDER_MAC.into(),
            owner: IpAddr::V4(hosted.address),
            lease: Box::new(HostLease(Some(link))),
        })
    }

    async fn join_group(&self, ssid: &str, psk: &str) -> Result<Group> {
        let (name, passphrase) = (ssid.to_owned(), psk.to_owned());
        let task = tokio::task::spawn_blocking(move || join_blocking(&name, &passphrase));
        let (adapter, before) = match tokio::time::timeout(JOIN_TIMEOUT, task).await {
            Ok(joined) => joined.map_err(|e| Error::Io(std::io::Error::other(e)))??,
            Err(_) => return Err(timed_out("joining the phone's group took too long")),
        };
        let lease = JoinLease(adapter);
        // Android's group owner hands out 192.168.49.x and sits at .1.
        let deadline = Instant::now() + ADDRESS_TIMEOUT;
        let address = loop {
            let fresh: Vec<Ipv4Addr> = local_addresses()
                .into_iter()
                .filter(|ip| !before.contains(ip) && !ip.is_link_local())
                .collect();
            if let Some(ip) = fresh
                .iter()
                .find(|ip| ip.octets()[..3] == [192, 168, 49])
                .or(fresh.first())
            {
                break *ip;
            }
            if Instant::now() > deadline {
                return Err(timed_out("no address on the phone's group"));
            }
            tokio::time::sleep(POLL).await;
        };
        debug!("MTA: joined {ssid} as {address}");
        Ok(Group {
            ssid: ssid.to_owned(),
            psk: psk.to_owned(),
            mac: wire::PLACEHOLDER_MAC.into(),
            owner: IpAddr::V4(radio::owner_for(address)),
            lease: Box::new(lease),
        })
    }

    fn limits(&self) -> Option<&'static str> {
        Some(LIMITS)
    }
}
