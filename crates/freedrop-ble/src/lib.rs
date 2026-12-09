//! Bluetooth LE discovery for FreeDrop.
//!
//! Devices announce themselves in Bluetooth LE advertisements so that they
//! find each other without sharing a network. The advertisement carries the
//! same information as the mDNS announcement, squeezed into 24 bytes (see
//! [`advert`]); it does not carry a network address. A device found this way
//! is reported with a `ble` address and is asked for its network address
//! over a short GATT connection (see [`gatt`]). Planned: setting up a Wi-Fi
//! Direct group the same way when the devices share no network.
//!
//! * [`advert`] - the advertisement format, shared by all platforms.
//! * [`tracker`] - turns the stream of received advertisements into
//!   `Found` / `Lost` events.
//! * [`gatt`] - the exchange that asks a device for its network address,
//!   shared by all platforms.
//! * [`BleDiscovery`] - the platform backend: WinRT on Windows, BlueZ on
//!   Linux; on Android the [`bridge`] driven by the application's own radio
//!   (see [`install_radio`]); on macOS and iOS the [`bridge`] driven
//!   by CoreBluetooth. Other platforms report that they are unsupported.
//! * [`bridge`] - the backend for a radio that lives outside this crate.
//!   Compiled everywhere so that its logic is tested on any machine.
//! * [`control`] - switching a backend on and off and changing its expiry
//!   time while the node runs.

pub mod advert;
pub mod bridge;
pub mod control;
pub mod gatt;
pub mod tracker;

pub use bridge::{BridgedDiscovery, Radio, RadioSink};
pub use control::{BleControl, Gated};

#[cfg(windows)]
mod winrt;
#[cfg(windows)]
mod winrt_gatt;
#[cfg(windows)]
pub use winrt::BleDiscovery;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::{BleDiscovery, install_radio};

#[cfg(target_os = "linux")]
mod bluez;
#[cfg(target_os = "linux")]
mod bluez_gatt;
#[cfg(target_os = "linux")]
pub use bluez::BleDiscovery;

// CoreBluetooth is reached through Objective-C bindings, all of them
// `unsafe`; this is the only module of the crate that may use `unsafe`.
#[cfg(any(target_os = "macos", target_os = "ios"))]
#[allow(unsafe_code)]
mod corebluetooth;
#[cfg(any(target_os = "macos", target_os = "ios"))]
pub use corebluetooth::BleDiscovery;

#[cfg(not(any(
    windows,
    target_os = "android",
    target_os = "linux",
    target_os = "macos",
    target_os = "ios"
)))]
mod unsupported;
#[cfg(not(any(
    windows,
    target_os = "android",
    target_os = "linux",
    target_os = "macos",
    target_os = "ios"
)))]
pub use unsupported::BleDiscovery;

/// Name of the address family used in `PeerAddr::Other` for devices seen
/// over Bluetooth LE. The address is the advertiser's Bluetooth address as
/// twelve lower case hex digits; it is random and changes over time.
pub const TRANSPORT: &str = "ble";

/// What the radio is doing with our advertisement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdvertisingStatus {
    /// Nothing to announce.
    Off,
    /// Handed to the system, not on air yet.
    Starting,
    /// On air.
    On,
    /// The system refused or aborted it.
    Failed(String),
}
