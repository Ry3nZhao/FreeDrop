//! Bluetooth LE discovery for FreeDrop.
//!
//! Devices announce themselves in Bluetooth LE advertisements so that they
//! find each other without sharing a network. The advertisement carries the
//! same information as the mDNS announcement, squeezed into 24 bytes (see
//! [`advert`]); it does not carry a network address. A device found this way
//! is reported with a `ble` address, and reaching it takes a transport that
//! can turn that into a link (planned: a GATT exchange that either reveals
//! the peer's address on a shared network or sets up a Wi-Fi Direct group).
//!
//! * [`advert`] - the advertisement format, shared by all platforms.
//! * [`tracker`] - turns the stream of received advertisements into
//!   `Found` / `Lost` events.
//! * [`BleDiscovery`] - the platform backend: WinRT on Windows; on Android
//!   the [`bridge`] driven by the application's own radio (see
//!   [`install_radio`]). Other platforms report that they are unsupported.
//! * [`bridge`] - the backend for a radio that lives outside this crate.
//!   Compiled everywhere so that its logic is tested on any machine.

pub mod advert;
pub mod bridge;
pub mod tracker;

pub use bridge::{BridgedDiscovery, Radio, RadioSink};

#[cfg(windows)]
mod winrt;
#[cfg(windows)]
pub use winrt::BleDiscovery;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::{BleDiscovery, install_radio};

#[cfg(not(any(windows, target_os = "android")))]
mod unsupported;
#[cfg(not(any(windows, target_os = "android")))]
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
