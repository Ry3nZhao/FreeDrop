//! Placeholder for platforms without a Bluetooth LE backend yet.

use std::sync::Arc;

use async_trait::async_trait;
use freedrop_core::backend::{Announcement, Discovery, DiscoveryEvent, Introducer};
use freedrop_core::{Error, Result};
use tokio::sync::mpsc;

use crate::AdvertisingStatus;

/// Bluetooth LE discovery. Not available on this platform: [`Self::new`]
/// always fails, so no instance ever exists.
pub struct BleDiscovery(());

impl BleDiscovery {
    pub fn new() -> Result<Self> {
        Err(Error::Discovery(
            "Bluetooth LE discovery is not implemented on this platform yet".into(),
        ))
    }

    pub fn advertising_status(&self) -> AdvertisingStatus {
        AdvertisingStatus::Off
    }

    pub fn scanning(&self) -> bool {
        false
    }

    pub fn introducer(&self) -> Arc<dyn Introducer> {
        // `new` never succeeds, so there is nobody to call this.
        unreachable!("no Bluetooth LE backend on this platform")
    }
}

impl crate::control::Backend for BleDiscovery {
    fn set_expiry(&self, _expiry: Option<std::time::Duration>) {}
}

#[async_trait]
impl Discovery for BleDiscovery {
    fn name(&self) -> &'static str {
        "ble"
    }

    async fn start(&self, _events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        Ok(())
    }

    async fn announce(&self, _announcement: Option<Announcement>) -> Result<()> {
        Ok(())
    }

    async fn shutdown(&self) {}
}
