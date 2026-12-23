//! FreeDrop's AirDrop service (`docs/AIRDROP.md` section 4): it finds a
//! Wi-Fi card AirDrop can use, takes it from Windows while FreeDrop holds a
//! lease, runs AWDL on it through a radio process and a virtual interface,
//! and gives it back.
//!
//! The service never sees file contents: FreeDrop speaks AirDrop itself, on
//! the interface this service brings up.

#[cfg(test)]
mod adapter_tests;
pub mod awdl;
pub mod catalog;
pub mod protocol;
pub mod server;
pub mod service;
#[cfg(windows)]
pub mod windows;
