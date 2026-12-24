//! Turning a protocol on and off while the node runs.
//!
//! The node takes its adapters once, at start. [`Switchable`] is the adapter
//! it gets: it reports [`ProtocolState::Off`] while switched off, and builds,
//! starts and stops the real adapter when the user flips the switch in
//! settings. Every module is off by default (`docs/INTEROP.md` section 1).
//!
//! Switching off stops the real adapter, reports every peer it had found as
//! lost and ignores anything it still says afterwards: a late peer, a state
//! or an incoming offer from a stopped adapter never reaches the node.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use freedrop_core::external::{
    ExternalHost, ExternalIncoming, ExternalPeer, ExternalProtocol, IncomingSink, OutgoingOffer,
    Presence, ProtocolId, ProtocolState, SendOutcome, TransferCtl,
};
use freedrop_core::{Error, Result};

/// Builds a fresh adapter each time the protocol is switched on.
pub type Factory = Box<dyn Fn() -> Arc<dyn ExternalProtocol> + Send + Sync>;

/// A running adapter and the host it was given.
type Run = (Arc<dyn ExternalProtocol>, Arc<Tracker>);

/// An adapter that can be switched on and off; see the module documentation.
pub struct Switchable {
    id: ProtocolId,
    make: Factory,
    enabled: AtomicBool,
    host: Mutex<Option<Arc<dyn ExternalHost>>>,
    presence: Mutex<Presence>,
    browsing: AtomicBool,
    /// The running adapter and the host it was given. Held across start and
    /// shutdown so that switching is serialized.
    running: tokio::sync::Mutex<Option<Run>>,
}

impl Switchable {
    /// `enabled` is the setting at start-up.
    pub fn new(id: ProtocolId, enabled: bool, make: Factory) -> Arc<Self> {
        Arc::new(Self {
            id,
            make,
            enabled: AtomicBool::new(enabled),
            host: Mutex::new(None),
            presence: Mutex::new(Presence::Hidden),
            browsing: AtomicBool::new(false),
            running: tokio::sync::Mutex::new(None),
        })
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    /// Follow the switch in settings. Before the node started the adapter,
    /// this only records the setting.
    pub async fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
        let host = self.host.lock().unwrap().clone();
        if let Some(host) = host {
            self.apply(host).await;
        }
    }

    /// Bring the running adapter in line with the switch.
    async fn apply(&self, host: Arc<dyn ExternalHost>) {
        let mut running = self.running.lock().await;
        let on = self.enabled();
        match (on, running.is_some()) {
            (true, false) => {
                let adapter = (self.make)();
                let tracker = Arc::new(Tracker::new(host.clone()));
                if let Err(err) = adapter.start(tracker.clone()).await {
                    tracker.close();
                    host.state(
                        self.id,
                        ProtocolState::Unavailable {
                            reason: err.to_string(),
                        },
                    );
                    return;
                }
                let presence = self.presence.lock().unwrap().clone();
                adapter.set_presence(presence).await;
                if self.browsing.load(Ordering::SeqCst) {
                    adapter.set_browsing(true).await;
                }
                *running = Some((adapter, tracker));
            }
            (false, true) => {
                let (adapter, tracker) = running.take().expect("checked");
                let peers = tracker.close();
                adapter.shutdown().await;
                for key in peers {
                    host.peer_lost(self.id, &key);
                }
                host.state(self.id, ProtocolState::Off);
            }
            (false, false) => host.state(self.id, ProtocolState::Off),
            (true, true) => {}
        }
    }

    async fn adapter(&self) -> Option<Arc<dyn ExternalProtocol>> {
        self.running
            .lock()
            .await
            .as_ref()
            .map(|(adapter, _)| adapter.clone())
    }
}

#[async_trait]
impl ExternalProtocol for Switchable {
    fn id(&self) -> ProtocolId {
        self.id
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()> {
        *self.host.lock().unwrap() = Some(host.clone());
        self.apply(host).await;
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        *self.presence.lock().unwrap() = presence.clone();
        if let Some(adapter) = self.adapter().await {
            adapter.set_presence(presence).await;
        }
    }

    async fn set_browsing(&self, on: bool) {
        self.browsing.store(on, Ordering::SeqCst);
        if let Some(adapter) = self.adapter().await {
            adapter.set_browsing(on).await;
        }
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> Result<SendOutcome> {
        match self.adapter().await {
            Some(adapter) => adapter.send(peer, offer, ctl).await,
            None => Err(Error::InvalidState(format!(
                "{} is turned off",
                self.id.as_str()
            ))),
        }
    }

    async fn shutdown(&self) {
        if let Some((adapter, tracker)) = self.running.lock().await.take() {
            tracker.close();
            adapter.shutdown().await;
        }
    }
}

/// The protocols this crate implements (LocalSend, Quick Share, MTA, Xiaomi), each
/// behind a [`Switchable`], for
/// `freedrop_net::NetConfig::external`. `enabled` gives the setting at
/// start-up (everything is off by default); `state_dir` is the application's
/// data directory, each protocol keeps its keys under `interop/<protocol>`.
/// Quick Share advertises and browses on `hub` when one is given (pass the
/// same hub as `NetConfig::mdns_hub`).
#[cfg(all(feature = "localsend", feature = "quickshare"))]
pub fn standard_modules(
    state_dir: &std::path::Path,
    hub: Option<Arc<freedrop_net::MdnsHub>>,
    enabled: impl Fn(ProtocolId) -> bool,
) -> Vec<Arc<Switchable>> {
    use crate::ModuleContext;
    use crate::localsend::{LocalSend, LocalSendConfig};
    use crate::quickshare::{QuickShare, QuickShareConfig};

    // The name and kind are placeholders until the node hands over the
    // presence, which every adapter gets right after it starts.
    let ctx = |protocol: ProtocolId| ModuleContext {
        device_name: "FreeDrop".into(),
        device_kind: freedrop_core::DeviceKind::current(),
        state_dir: state_dir.join("interop").join(protocol.as_str()),
    };
    #[cfg(feature = "xiaomi")]
    let hub_xiaomi = hub.clone();
    let localsend = ctx(ProtocolId::LocalSend);
    let quickshare = ctx(ProtocolId::QuickShare);
    #[allow(unused_mut)]
    let mut modules = vec![
        Switchable::new(
            ProtocolId::LocalSend,
            enabled(ProtocolId::LocalSend),
            Box::new(move || {
                Arc::new(LocalSend::new(
                    localsend.clone(),
                    LocalSendConfig::default(),
                ))
            }),
        ),
        Switchable::new(
            ProtocolId::QuickShare,
            enabled(ProtocolId::QuickShare),
            Box::new(move || {
                let config = QuickShareConfig::default();
                Arc::new(match &hub {
                    Some(hub) => QuickShare::with_hub(quickshare.clone(), config, hub.clone()),
                    None => QuickShare::new(quickshare.clone(), config),
                })
            }),
        ),
    ];
    // MTA needs a Bluetooth LE and Wi-Fi Direct radio, which only Windows
    // has so far: elsewhere it shows as unavailable.
    #[cfg(feature = "mta")]
    {
        let mta = ctx(ProtocolId::Oppo);
        modules.push(Switchable::new(
            ProtocolId::Oppo,
            enabled(ProtocolId::Oppo),
            Box::new(move || {
                #[cfg(windows)]
                let radio: Option<Arc<dyn crate::mta::Radio>> =
                    Some(Arc::new(crate::mta::winrt::WinRadio::new()));
                #[cfg(not(windows))]
                let radio = None;
                Arc::new(crate::mta::Mta::new(
                    mta.clone(),
                    crate::mta::MtaConfig::default(),
                    radio,
                ))
            }),
        ));
    }
    #[cfg(feature = "xiaomi")]
    {
        let xiaomi = ctx(ProtocolId::Xiaomi);
        let hub_for_xiaomi = hub_xiaomi;
        modules.push(Switchable::new(
            ProtocolId::Xiaomi,
            enabled(ProtocolId::Xiaomi),
            Box::new(move || {
                Arc::new(crate::xiaomi::Xiaomi::build(
                    xiaomi.clone(),
                    crate::xiaomi::XiaomiConfig::default(),
                    hub_for_xiaomi.clone(),
                ))
            }),
        ));
    }
    modules
}

/// The host as one run of an adapter sees it: remembers the peers it
/// reported and goes deaf once that run is over.
struct Tracker {
    host: Arc<dyn ExternalHost>,
    open: AtomicBool,
    peers: Mutex<HashSet<String>>,
}

impl Tracker {
    fn new(host: Arc<dyn ExternalHost>) -> Self {
        Self {
            host,
            open: AtomicBool::new(true),
            peers: Mutex::new(HashSet::new()),
        }
    }

    /// End this run; returns the peers still listed.
    fn close(&self) -> Vec<String> {
        self.open.store(false, Ordering::SeqCst);
        self.peers.lock().unwrap().drain().collect()
    }

    fn open(&self) -> bool {
        self.open.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl ExternalHost for Tracker {
    fn peer_found(&self, peer: ExternalPeer) {
        let mut peers = self.peers.lock().unwrap();
        if self.open() {
            peers.insert(peer.key.clone());
            drop(peers);
            self.host.peer_found(peer);
        }
    }

    fn peer_lost(&self, protocol: ProtocolId, key: &str) {
        let mut peers = self.peers.lock().unwrap();
        if self.open() && peers.remove(key) {
            drop(peers);
            self.host.peer_lost(protocol, key);
        }
    }

    fn state(&self, protocol: ProtocolId, state: ProtocolState) {
        if self.open() {
            self.host.state(protocol, state);
        }
    }

    async fn incoming(&self, request: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
        if !self.open() {
            return None;
        }
        self.host.incoming(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freedrop_core::DeviceKind;
    use freedrop_core::external::PeerCaps;
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Log {
        events: Mutex<Vec<String>>,
    }

    #[async_trait]
    impl ExternalHost for Log {
        fn peer_found(&self, peer: ExternalPeer) {
            self.events
                .lock()
                .unwrap()
                .push(format!("found {}", peer.key));
        }
        fn peer_lost(&self, _: ProtocolId, key: &str) {
            self.events.lock().unwrap().push(format!("lost {key}"));
        }
        fn state(&self, _: ProtocolId, state: ProtocolState) {
            self.events.lock().unwrap().push(format!("{state:?}"));
        }
        async fn incoming(&self, _: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
            None
        }
    }

    struct Fake {
        host: Mutex<Option<Arc<dyn ExternalHost>>>,
        presence: Mutex<Option<Presence>>,
        browsing: AtomicBool,
    }

    #[async_trait]
    impl ExternalProtocol for Fake {
        fn id(&self) -> ProtocolId {
            ProtocolId::LocalSend
        }
        async fn start(&self, host: Arc<dyn ExternalHost>) -> Result<()> {
            host.state(ProtocolId::LocalSend, ProtocolState::Ready);
            host.peer_found(ExternalPeer {
                protocol: ProtocolId::LocalSend,
                key: "p".into(),
                name: "Phone".into(),
                kind: DeviceKind::Android,
                model: None,
                caps: PeerCaps::ALL,
                auth: Default::default(),
            });
            *self.host.lock().unwrap() = Some(host);
            Ok(())
        }
        async fn set_presence(&self, presence: Presence) {
            *self.presence.lock().unwrap() = Some(presence);
        }
        async fn set_browsing(&self, on: bool) {
            self.browsing.store(on, Ordering::SeqCst);
        }
        async fn send(
            &self,
            _: &str,
            _: OutgoingOffer,
            _: Arc<dyn TransferCtl>,
        ) -> Result<SendOutcome> {
            Ok(SendOutcome::Done)
        }
        async fn shutdown(&self) {}
    }

    #[tokio::test]
    async fn switching_starts_and_stops_the_adapter() {
        let built = Arc::new(AtomicUsize::new(0));
        let last: Arc<Mutex<Option<Arc<Fake>>>> = Arc::default();
        let (b, l) = (built.clone(), last.clone());
        let switch = Switchable::new(
            ProtocolId::LocalSend,
            false,
            Box::new(move || {
                b.fetch_add(1, Ordering::SeqCst);
                let fake = Arc::new(Fake {
                    host: Mutex::new(None),
                    presence: Mutex::new(None),
                    browsing: AtomicBool::new(false),
                });
                *l.lock().unwrap() = Some(fake.clone());
                fake
            }),
        );
        let log = Arc::new(Log::default());
        switch.start(log.clone()).await.unwrap();
        assert_eq!(built.load(Ordering::SeqCst), 0);
        let everyone = Presence::Everyone {
            name: "Desk".into(),
            kind: DeviceKind::Windows,
            until: None,
        };
        switch.set_presence(everyone.clone()).await;
        switch.set_browsing(true).await;
        assert!(
            switch
                .send(
                    "p",
                    OutgoingOffer {
                        items: vec![],
                        thumbnail: None
                    },
                    Arc::new(crate::host::SimpleCtl::default())
                )
                .await
                .is_err()
        );

        // On: built, started, told the current presence and browsing.
        switch.set_enabled(true).await;
        let fake = last.lock().unwrap().clone().unwrap();
        assert_eq!(*fake.presence.lock().unwrap(), Some(everyone));
        assert!(fake.browsing.load(Ordering::SeqCst));

        // Off: its peer is lost, and what it says afterwards is ignored.
        switch.set_enabled(false).await;
        let stale = fake.host.lock().unwrap().clone().unwrap();
        stale.state(ProtocolId::LocalSend, ProtocolState::Ready);
        stale.peer_lost(ProtocolId::LocalSend, "p");
        assert_eq!(
            *log.events.lock().unwrap(),
            ["Off", "Ready", "found p", "lost p", "Off"]
        );

        switch.set_enabled(true).await;
        assert_eq!(built.load(Ordering::SeqCst), 2);
        switch.shutdown().await;
    }
}
