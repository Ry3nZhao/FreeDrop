//! Changing Bluetooth LE discovery while the node runs.
//!
//! A node gets its discovery backends once, when it starts. Whether the
//! Bluetooth backend should be on is something the user changes later, and
//! in one of the modes it follows the application's window. So the node is
//! handed a [`Gated`] backend, and the application keeps the [`BleControl`]
//! that opens and closes it:
//!
//! * closed, the radio is left alone: nothing is advertised, nothing is
//!   scanned for, no connection is accepted, and every device that was seen
//!   is reported lost;
//! * opened, the backend is started as if the node had just done so, with
//!   the announcement the node gave last.
//!
//! The control also carries the time after which a silent device counts as
//! gone (see [`crate::tracker`]).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_core::Result;
use freedrop_core::backend::{Announcement, Discovery, DiscoveryEvent};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, warn};

use crate::tracker::{EXPIRY, lock};

struct Knobs {
    active: watch::Sender<bool>,
    expiry: watch::Sender<Option<Duration>>,
}

/// The switch and the settings of a [`Gated`] backend. Cheap to clone; all
/// clones act on the same backend. Changes take effect right away, also
/// before the node is started.
#[derive(Clone)]
pub struct BleControl(Arc<Knobs>);

impl Default for BleControl {
    /// Open, with the default expiry time.
    fn default() -> Self {
        BleControl(Arc::new(Knobs {
            active: watch::Sender::new(true),
            expiry: watch::Sender::new(Some(EXPIRY)),
        }))
    }
}

impl std::fmt::Debug for BleControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BleControl")
            .field("active", &self.is_active())
            .field("expiry", &self.expiry())
            .finish()
    }
}

impl BleControl {
    pub fn new() -> Self {
        Self::default()
    }

    /// Open or close the backend.
    pub fn set_active(&self, active: bool) {
        self.0.active.send_if_modified(|current| {
            let changed = *current != active;
            *current = active;
            changed
        });
    }

    pub fn is_active(&self) -> bool {
        *self.0.active.borrow()
    }

    /// Silence after which a device counts as gone; `None` keeps devices
    /// until the node finds them unreachable or the backend is closed.
    pub fn set_expiry(&self, expiry: Option<Duration>) {
        self.0.expiry.send_if_modified(|current| {
            let changed = *current != expiry;
            *current = expiry;
            changed
        });
    }

    pub fn expiry(&self) -> Option<Duration> {
        *self.0.expiry.borrow()
    }
}

/// What [`Gated`] needs from a backend beyond [`Discovery`]: it must be
/// possible to start it again after a shutdown.
pub trait Backend: Discovery {
    /// See [`crate::tracker::Tracker::set_expiry`].
    fn set_expiry(&self, expiry: Option<Duration>);
}

#[derive(Default)]
struct State {
    /// Where the node wants its events; `None` before start and after shutdown.
    events: Option<mpsc::Sender<DiscoveryEvent>>,
    /// What the node announced last.
    announcement: Option<Announcement>,
    /// The backend is started.
    running: bool,
}

struct Core<B> {
    backend: B,
    control: BleControl,
    state: tokio::sync::Mutex<State>,
}

impl<B: Backend> Core<B> {
    /// Make the backend match the switch.
    async fn apply(&self) {
        let mut state = self.state.lock().await;
        let wanted = self.control.is_active() && state.events.is_some();
        if wanted && !state.running {
            let Some(events) = state.events.clone() else {
                return;
            };
            debug!("Bluetooth discovery switched on");
            if let Err(err) = self.backend.start(events).await {
                warn!("cannot start Bluetooth discovery: {err}");
                return;
            }
            state.running = true;
            if let Err(err) = self.backend.announce(state.announcement.clone()).await {
                warn!("cannot announce over Bluetooth: {err}");
            }
        } else if !wanted && state.running {
            debug!("Bluetooth discovery switched off");
            self.backend.shutdown().await;
            state.running = false;
        }
    }
}

/// A Bluetooth backend behind a switch, see the module documentation.
pub struct Gated<B> {
    core: Arc<Core<B>>,
    watcher: Mutex<Option<JoinHandle<()>>>,
}

impl<B: Backend> Gated<B> {
    pub fn new(backend: B, control: BleControl) -> Self {
        backend.set_expiry(control.expiry());
        Gated {
            core: Arc::new(Core {
                backend,
                control,
                state: tokio::sync::Mutex::default(),
            }),
            watcher: Mutex::new(None),
        }
    }
}

#[async_trait]
impl<B: Backend> Discovery for Gated<B> {
    fn name(&self) -> &'static str {
        self.core.backend.name()
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        self.core.state.lock().await.events = Some(events);
        let core = self.core.clone();
        let mut active = core.control.0.active.subscribe();
        let mut expiry = core.control.0.expiry.subscribe();
        let watcher = tokio::spawn(async move {
            loop {
                core.backend.set_expiry(*expiry.borrow_and_update());
                active.borrow_and_update();
                core.apply().await;
                tokio::select! {
                    changed = active.changed() => if changed.is_err() { break },
                    changed = expiry.changed() => if changed.is_err() { break },
                }
            }
        });
        if let Some(previous) = lock(&self.watcher).replace(watcher) {
            previous.abort();
        }
        // The node expects discovery to run when this returns.
        self.core.apply().await;
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let mut state = self.core.state.lock().await;
        state.announcement.clone_from(&announcement);
        if state.running {
            self.core.backend.announce(announcement).await
        } else {
            Ok(())
        }
    }

    async fn suspect(&self, key: &str) {
        if self.core.state.lock().await.running {
            self.core.backend.suspect(key).await;
        }
    }

    async fn refresh(&self) {
        if self.core.state.lock().await.running {
            self.core.backend.refresh().await;
        }
    }

    async fn shutdown(&self) {
        if let Some(watcher) = lock(&self.watcher).take() {
            watcher.abort();
        }
        let mut state = self.core.state.lock().await;
        state.events = None;
        state.announcement = None;
        if state.running {
            self.core.backend.shutdown().await;
            state.running = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use freedrop_core::backend::AdIdentity;

    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum Call {
        Start,
        Announce(Option<bool>),
        Shutdown,
        Expiry(Option<u64>),
    }

    #[derive(Clone, Default)]
    struct Fake {
        calls: Arc<Mutex<Vec<Call>>>,
        events: Arc<Mutex<Option<mpsc::Sender<DiscoveryEvent>>>>,
        expiry: Arc<Mutex<Option<Option<Duration>>>>,
    }

    impl Fake {
        fn take(&self) -> Vec<Call> {
            std::mem::take(&mut lock(&self.calls))
        }
    }

    #[async_trait]
    impl Discovery for Fake {
        fn name(&self) -> &'static str {
            "ble"
        }

        async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
            *lock(&self.events) = Some(events);
            lock(&self.calls).push(Call::Start);
            Ok(())
        }

        async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
            lock(&self.calls).push(Call::Announce(announcement.map(|a| a.pairing)));
            Ok(())
        }

        async fn shutdown(&self) {
            // What the real backends do: everything seen is gone.
            let events = lock(&self.events).take();
            if let Some(events) = events {
                let _ = events.send(DiscoveryEvent::Lost("ble:seen".into())).await;
            }
            lock(&self.calls).push(Call::Shutdown);
        }
    }

    impl Backend for Fake {
        fn set_expiry(&self, expiry: Option<Duration>) {
            // Only changes are of interest.
            if lock(&self.expiry).replace(expiry) != Some(expiry) {
                lock(&self.calls).push(Call::Expiry(expiry.map(|e| e.as_secs())));
            }
        }
    }

    fn announcement(pairing: bool) -> Announcement {
        Announcement {
            identity: AdIdentity::Anonymous,
            pairing,
            proto: 1,
            endpoints: vec![],
        }
    }

    /// Let the watcher task react to a change of the control.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn closed_the_backend_is_never_touched() {
        let fake = Fake::default();
        let control = BleControl::new();
        control.set_active(false);
        control.set_expiry(Some(Duration::from_secs(60)));
        let gated = Gated::new(fake.clone(), control.clone());
        assert_eq!(fake.take(), [Call::Expiry(Some(60))]);

        let (tx, _events) = mpsc::channel(8);
        gated.start(tx).await.unwrap();
        gated.announce(Some(announcement(false))).await.unwrap();
        gated.suspect("ble:seen").await;
        settle().await;
        gated.shutdown().await;
        assert_eq!(fake.take(), []);
    }

    #[tokio::test]
    async fn opening_starts_with_the_latest_announcement_and_closing_reports_lost() {
        let fake = Fake::default();
        let control = BleControl::new();
        control.set_active(false);
        let gated = Gated::new(fake.clone(), control.clone());
        let (tx, mut events) = mpsc::channel(8);
        gated.start(tx).await.unwrap();
        gated.announce(Some(announcement(false))).await.unwrap();
        gated.announce(Some(announcement(true))).await.unwrap();
        fake.take();

        control.set_active(true);
        control.set_active(true);
        settle().await;
        assert_eq!(fake.take(), [Call::Start, Call::Announce(Some(true))]);

        // While open, announcements go straight through.
        gated.announce(None).await.unwrap();
        assert_eq!(fake.take(), [Call::Announce(None)]);

        control.set_active(false);
        settle().await;
        assert_eq!(fake.take(), [Call::Shutdown]);
        assert_eq!(
            events.recv().await,
            Some(DiscoveryEvent::Lost("ble:seen".into()))
        );

        // And again, with what was announced last (nothing).
        control.set_active(true);
        settle().await;
        assert_eq!(fake.take(), [Call::Start, Call::Announce(None)]);
    }

    #[tokio::test]
    async fn open_by_default_and_the_expiry_time_follows_the_control() {
        let fake = Fake::default();
        let control = BleControl::new();
        let gated = Gated::new(fake.clone(), control.clone());
        let (tx, _events) = mpsc::channel(8);
        gated.start(tx).await.unwrap();
        settle().await;
        assert_eq!(
            fake.take(),
            [
                Call::Expiry(Some(EXPIRY.as_secs())),
                Call::Start,
                Call::Announce(None)
            ]
        );

        control.set_expiry(None);
        settle().await;
        assert_eq!(fake.take(), [Call::Expiry(None)]);

        gated.shutdown().await;
        assert_eq!(fake.take(), [Call::Shutdown]);
        // Nothing listens any more.
        control.set_active(false);
        control.set_active(true);
        settle().await;
        assert_eq!(fake.take(), []);
    }
}
