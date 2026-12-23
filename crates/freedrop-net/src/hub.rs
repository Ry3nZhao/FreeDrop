//! One mDNS responder for everything on the local network.
//!
//! FreeDrop's own discovery ([`crate::MdnsDiscovery`]) and the external
//! protocols that use mDNS (Quick Share, Xiaomi, Huawei; see
//! `docs/EXTERNAL-PROTOCOLS.md` section 9) must not each open sockets on port
//! 5353: on Windows they fight the system's responder and each other, on
//! macOS mDNSResponder takes the packets. They share one [`MdnsHub`] instead.
//!
//! * [`MdnsHub::register`] / [`MdnsHub::unregister`] publish services.
//! * [`MdnsHub::subscribe`] browses a service type. The type is browsed
//!   once, whoever subscribes; every subscriber gets every event, and a late
//!   subscriber first gets the instances already resolved. When the last
//!   subscriber of a type is gone, browsing stops.
//!
//! [`crate::MdnsDiscovery`] built with [`crate::MdnsDiscovery::with_hub`]
//! browses `_freedrop._udp` on the hub's daemon directly; nobody else should
//! subscribe to that type.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freedrop_core::{Error, Result};
use mdns_sd::{IfKind, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tracing::debug;

/// The shared responder. Cheap to clone through its `Arc`.
pub struct MdnsHub {
    daemon: ServiceDaemon,
    browsers: Mutex<HashMap<String, Browser>>,
}

#[derive(Default)]
struct Browser {
    subscribers: Vec<mpsc::UnboundedSender<ServiceEvent>>,
    /// Resolved instances by full name, replayed to late subscribers.
    resolved: HashMap<String, ServiceEvent>,
}

impl Browser {
    /// Remember and forward one event; `false` once nobody listens.
    fn dispatch(&mut self, event: ServiceEvent) -> bool {
        match &event {
            ServiceEvent::ServiceResolved(service) => {
                self.resolved
                    .insert(service.fullname.clone(), event.clone());
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                self.resolved.remove(fullname);
            }
            _ => {}
        }
        self.subscribers.retain(|tx| tx.send(event.clone()).is_ok());
        !self.subscribers.is_empty()
    }
}

fn error(err: impl std::fmt::Display) -> Error {
    Error::Discovery(err.to_string())
}

impl MdnsHub {
    /// Start the responder on all non-loopback interfaces.
    pub fn new() -> Result<Arc<Self>> {
        let daemon = ServiceDaemon::new().map_err(error)?;
        daemon
            .disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])
            .map_err(error)?;
        Ok(Arc::new(Self {
            daemon,
            browsers: Mutex::new(HashMap::new()),
        }))
    }

    /// The underlying daemon, for [`crate::MdnsDiscovery`].
    pub fn daemon(&self) -> &ServiceDaemon {
        &self.daemon
    }

    /// Publish a service; returns its full name for [`Self::unregister`].
    pub fn register(&self, info: ServiceInfo) -> Result<String> {
        let fullname = info.get_fullname().to_owned();
        self.daemon.register(info).map_err(error)?;
        Ok(fullname)
    }

    /// Withdraw a service, giving the goodbye packet a moment to leave.
    pub async fn unregister(&self, fullname: &str) {
        if let Ok(done) = self.daemon.unregister(fullname) {
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
    }

    /// Browse `service_type` (e.g. `_FC9F5ED42C8A._tcp.local.`). Drop the
    /// receiver to stop. Must be called within a Tokio runtime.
    pub fn subscribe(
        self: &Arc<Self>,
        service_type: &str,
    ) -> Result<mpsc::UnboundedReceiver<ServiceEvent>> {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut browsers = self.browsers.lock().unwrap();
        if let Some(browser) = browsers.get_mut(service_type) {
            for event in browser.resolved.values() {
                let _ = tx.send(event.clone());
            }
            browser.subscribers.push(tx);
            return Ok(rx);
        }
        let events = self.daemon.browse(service_type).map_err(error)?;
        browsers.insert(
            service_type.to_owned(),
            Browser {
                subscribers: vec![tx],
                resolved: HashMap::new(),
            },
        );
        drop(browsers);
        let hub = Arc::downgrade(self);
        let ty = service_type.to_owned();
        tokio::spawn(async move {
            while let Ok(event) = events.recv_async().await {
                let Some(hub) = hub.upgrade() else { break };
                if !hub.dispatch(&ty, event) {
                    let _ = hub.daemon.stop_browse(&ty);
                    break;
                }
            }
            debug!("mDNS hub: stopped browsing {ty}");
        });
        Ok(rx)
    }

    /// Hand `event` to every subscriber of `ty`. Returns whether anyone is
    /// still listening.
    fn dispatch(&self, ty: &str, event: ServiceEvent) -> bool {
        let mut browsers = self.browsers.lock().unwrap();
        let Some(browser) = browsers.get_mut(ty) else {
            return false;
        };
        if browser.dispatch(event) {
            return true;
        }
        browsers.remove(ty);
        false
    }

    /// Stop the responder. Everyone using the hub loses mDNS; only the
    /// owner (the process shutting down) calls this.
    pub async fn shutdown(&self) {
        self.browsers.lock().unwrap().clear();
        if let Ok(done) = self.daemon.shutdown() {
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // No test opens a real responder: that binds port 5353 on every
    // interface and would make Windows ask about the firewall.

    #[test]
    fn events_fan_out_until_nobody_listens() {
        let (tx_a, mut a) = mpsc::unbounded_channel();
        let (tx_b, b) = mpsc::unbounded_channel();
        let mut browser = Browser {
            subscribers: vec![tx_a, tx_b],
            resolved: HashMap::new(),
        };
        assert!(browser.dispatch(ServiceEvent::SearchStarted("t".into())));
        assert!(matches!(a.try_recv(), Ok(ServiceEvent::SearchStarted(_))));
        drop(b);
        assert!(browser.dispatch(ServiceEvent::ServiceRemoved("t".into(), "x".into())));
        assert_eq!(browser.subscribers.len(), 1);
        drop(a);
        assert!(!browser.dispatch(ServiceEvent::SearchStopped("t".into())));
    }
}
