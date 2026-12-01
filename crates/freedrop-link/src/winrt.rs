//! Windows: host a Wi-Fi Direct group in legacy mode.
//!
//! In legacy mode the group owner also behaves like an ordinary access
//! point with a network name and a WPA2 passphrase we choose, so the other
//! device can join with nothing but those two (no Wi-Fi Direct pairing
//! dialog on either side). Windows runs the group on a virtual adapter
//! next to its regular Wi-Fi connection and hands out addresses to clients
//! itself; its own address on the group is found by looking for the
//! interface address that appeared after the start.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use freedrop_core::backend::{HostedLink, Link};
use freedrop_core::link::LinkCredentials;
use freedrop_core::{Error, Result};
use tracing::{debug, warn};
use windows::Devices::WiFiDirect::{
    WiFiDirectAdvertisementListenStateDiscoverability, WiFiDirectAdvertisementPublisher,
    WiFiDirectAdvertisementPublisherStatus, WiFiDirectAdvertisementPublisherStatusChangedEventArgs,
    WiFiDirectError,
};
use windows::Foundation::TypedEventHandler;
use windows::Security::Credentials::PasswordCredential;
use windows::core::{HSTRING, Ref};

use crate::{local_ipv4, random_passphrase, random_ssid};

/// How long the group may take to start.
const START_TIMEOUT: Duration = Duration::from_secs(10);
/// How long the group's own address may take to appear.
const ADDRESS_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);
/// Where Windows usually puts the group owner, if no new address shows up.
const FALLBACK: (Ipv4Addr, u8) = (Ipv4Addr::new(192, 168, 137, 1), 24);

fn link_error(err: windows::core::Error) -> Error {
    Error::Transport(format!("Wi-Fi Direct: {err}"))
}

fn describe(error: WiFiDirectError) -> &'static str {
    match error {
        WiFiDirectError::RadioNotAvailable => "the Wi-Fi radio is off or missing",
        WiFiDirectError::ResourceInUse => "Wi-Fi Direct is in use by another application",
        _ => "unknown error",
    }
}

struct Group {
    publisher: WiFiDirectAdvertisementPublisher,
    hosted: HostedLink,
}

/// Hosts a legacy-mode Wi-Fi Direct group; cannot join one (yet).
pub(crate) struct WifiDirectHost {
    group: tokio::sync::Mutex<Option<Group>>,
}

impl WifiDirectHost {
    pub(crate) fn new() -> Self {
        WifiDirectHost {
            group: tokio::sync::Mutex::new(None),
        }
    }
}

fn start(
    ssid: &str,
    passphrase: &str,
) -> Result<(
    WiFiDirectAdvertisementPublisher,
    Arc<Mutex<Option<WiFiDirectError>>>,
)> {
    let publisher = WiFiDirectAdvertisementPublisher::new().map_err(link_error)?;
    let advertisement = publisher.Advertisement().map_err(link_error)?;
    advertisement
        .SetListenStateDiscoverability(WiFiDirectAdvertisementListenStateDiscoverability::Normal)
        .map_err(link_error)?;
    advertisement
        .SetIsAutonomousGroupOwnerEnabled(true)
        .map_err(link_error)?;
    let legacy = advertisement.LegacySettings().map_err(link_error)?;
    legacy.SetIsEnabled(true).map_err(link_error)?;
    legacy.SetSsid(&HSTRING::from(ssid)).map_err(link_error)?;
    let credential = PasswordCredential::new().map_err(link_error)?;
    credential
        .SetPassword(&HSTRING::from(passphrase))
        .map_err(link_error)?;
    legacy.SetPassphrase(&credential).map_err(link_error)?;

    let aborted = Arc::new(Mutex::new(None));
    let slot = aborted.clone();
    publisher
        .StatusChanged(&TypedEventHandler::new(
            move |_, args: Ref<WiFiDirectAdvertisementPublisherStatusChangedEventArgs>| {
                let args = args.ok()?;
                let status = args.Status()?;
                debug!("Wi-Fi Direct group status {}", status.0);
                if status == WiFiDirectAdvertisementPublisherStatus::Aborted {
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = Some(args.Error()?);
                }
                Ok(())
            },
        ))
        .map_err(link_error)?;
    publisher.Start().map_err(link_error)?;
    Ok((publisher, aborted))
}

#[async_trait]
impl Link for WifiDirectHost {
    fn name(&self) -> &'static str {
        "wifi-direct"
    }

    fn can_host(&self) -> bool {
        true
    }

    fn can_join(&self) -> bool {
        false
    }

    fn on_link(&self, ip: IpAddr) -> bool {
        crate::on_local_network(ip)
    }

    async fn host(&self) -> Result<HostedLink> {
        let mut group = self.group.lock().await;
        if let Some(group) = group.as_ref() {
            let status = group.publisher.Status().map_err(link_error)?;
            if status == WiFiDirectAdvertisementPublisherStatus::Started {
                return Ok(group.hosted.clone());
            }
        }
        if let Some(old) = group.take() {
            let _ = old.publisher.Stop();
        }

        let before: HashSet<Ipv4Addr> = local_ipv4().into_iter().map(|(ip, _)| ip).collect();
        let (ssid, passphrase) = (random_ssid(), random_passphrase());
        let (publisher, aborted) = start(&ssid, &passphrase)?;

        let deadline = Instant::now() + START_TIMEOUT;
        loop {
            let status = publisher.Status().map_err(link_error)?;
            if status == WiFiDirectAdvertisementPublisherStatus::Started {
                break;
            }
            if status == WiFiDirectAdvertisementPublisherStatus::Aborted {
                let error = aborted.lock().unwrap_or_else(|e| e.into_inner()).take();
                return Err(Error::Transport(format!(
                    "could not start a Wi-Fi Direct group: {}",
                    error.map_or("aborted", describe)
                )));
            }
            if Instant::now() > deadline {
                let _ = publisher.Stop();
                return Err(Error::Transport(
                    "the Wi-Fi Direct group did not start in time".into(),
                ));
            }
            tokio::time::sleep(POLL).await;
        }

        // Our address on the group: the one that was not there before.
        let deadline = Instant::now() + ADDRESS_TIMEOUT;
        let (address, prefix) = loop {
            let new = local_ipv4()
                .into_iter()
                .filter(|(ip, _)| !before.contains(ip) && !ip.is_link_local())
                .min_by_key(|(ip, _)| *ip != FALLBACK.0);
            if let Some(found) = new {
                break found;
            }
            if Instant::now() > deadline {
                warn!("no address appeared for the Wi-Fi Direct group, assuming {FALLBACK:?}");
                break FALLBACK;
            }
            tokio::time::sleep(POLL).await;
        };
        let hosted = HostedLink {
            ssid,
            passphrase,
            address,
            prefix,
            frequency: None,
        };
        debug!("Wi-Fi Direct group up: {hosted:?}");
        *group = Some(Group {
            publisher,
            hosted: hosted.clone(),
        });
        Ok(hosted)
    }

    async fn join(&self, _credentials: &LinkCredentials) -> Result<()> {
        Err(Error::Transport(
            "joining a Wi-Fi Direct group is not supported on Windows yet".into(),
        ))
    }

    async fn release(&self) {
        if let Some(group) = self.group.lock().await.take()
            && let Err(err) = group.publisher.Stop()
        {
            warn!("stopping the Wi-Fi Direct group failed: {err}");
        }
    }
}
