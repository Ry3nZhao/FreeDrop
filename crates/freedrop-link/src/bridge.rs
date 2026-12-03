//! Links driven from outside this crate.
//!
//! On Android the Wi-Fi Direct API is only reachable from the Java side of
//! the application, which implements [`LinkDriver`]. Its calls block until
//! the network is up (or has failed) and are run off the async runtime.

use std::net::IpAddr;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use freedrop_core::backend::{HostedLink, Link};
use freedrop_core::link::LinkCredentials;
use freedrop_core::{Error, Result};

/// The platform's Wi-Fi Direct, as the application drives it. Every call
/// blocks until done and gives up on its own after some seconds.
pub trait LinkDriver: Send + Sync + 'static {
    fn can_host(&self) -> bool;
    fn can_join(&self) -> bool;

    /// Host a network named `ssid` with `passphrase`; return once others
    /// can join it.
    fn host(&self, ssid: &str, passphrase: &str) -> std::result::Result<HostedLink, String>;

    /// Join a network; return once this device has an address on it.
    fn join(&self, credentials: &LinkCredentials) -> std::result::Result<(), String>;

    /// Stop hosting and leave whatever was joined.
    fn release(&self);
}

/// [`Link`] on top of a [`LinkDriver`].
pub struct BridgedLink {
    driver: Arc<dyn LinkDriver>,
    hosted: Mutex<Option<HostedLink>>,
}

impl BridgedLink {
    pub fn new(driver: Arc<dyn LinkDriver>) -> Self {
        BridgedLink {
            driver,
            hosted: Mutex::new(None),
        }
    }

    fn hosted(&self) -> std::sync::MutexGuard<'_, Option<HostedLink>> {
        self.hosted.lock().unwrap_or_else(|e| e.into_inner())
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> std::result::Result<T, String> + Send + 'static,
) -> Result<T> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result.map_err(Error::Transport),
        Err(err) => Err(Error::Transport(format!("link driver failed: {err}"))),
    }
}

#[async_trait]
impl Link for BridgedLink {
    fn name(&self) -> &'static str {
        "wifi-direct"
    }

    fn can_host(&self) -> bool {
        self.driver.can_host()
    }

    fn can_join(&self) -> bool {
        self.driver.can_join()
    }

    fn on_link(&self, ip: IpAddr) -> bool {
        crate::on_local_network(ip)
    }

    async fn host(&self) -> Result<HostedLink> {
        if let Some(hosted) = self.hosted().clone() {
            return Ok(hosted);
        }
        let driver = self.driver.clone();
        let (ssid, passphrase) = (crate::random_ssid(), crate::random_passphrase());
        let hosted = blocking(move || driver.host(&ssid, &passphrase)).await?;
        *self.hosted() = Some(hosted.clone());
        Ok(hosted)
    }

    async fn join(&self, credentials: &LinkCredentials) -> Result<()> {
        let driver = self.driver.clone();
        let credentials = credentials.clone();
        blocking(move || driver.join(&credentials)).await
    }

    async fn release(&self) {
        self.hosted().take();
        let driver = self.driver.clone();
        let _ = blocking(move || {
            driver.release();
            Ok(())
        })
        .await;
    }
}
