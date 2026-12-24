//! The service's state: which card, who wants AWDL, and taking the card and
//! giving it back. Platform work (drivers, the radio process, the virtual
//! interface) is behind [`Platform`], so this runs against a fake in tests.

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{broadcast, watch};
use tokio::time::Instant;
use tracing::{info, warn};

use crate::catalog::{self, Device, Entry, Found};
use crate::protocol::{CardInfo, ErrorCode, Event, Mode, RadioState, Reply};

/// How long the card stays taken after the last lease ends (`docs/AIRDROP.md`
/// section 2.1).
pub const IDLE: Duration = Duration::from_secs(90);
/// Longest lease a client may ask for; it renews before it runs out.
pub const MAX_LEASE: Duration = Duration::from_secs(120);
const TICK: Duration = Duration::from_secs(1);

/// The card the service manages.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Card {
    pub device: Device,
    pub entry: &'static Entry,
    pub hardware_id: String,
}

/// AWDL running on the card.
pub trait Radio: Send {
    fn interface_index(&self) -> u32;
    fn address(&self) -> [u8; 6];
    /// Set to an error when the radio or the AWDL node stops by itself.
    fn failed(&self) -> watch::Receiver<Option<String>>;
    fn peer_count(&self) -> watch::Receiver<usize>;
    /// Stop the node and the radio process. Blocking.
    fn stop(self: Box<Self>);
}

/// What the service needs from the operating system. Every method may
/// block; the service calls them off the runtime's workers.
pub trait Platform: Send + Sync + 'static {
    fn devices(&self) -> io::Result<Vec<Device>>;
    /// Our driver package is in the driver store (PCIe cards).
    fn driver_installed(&self, card: &Card) -> bool;
    /// The card is bound to our driver (or WinUSB), not the vendor's.
    fn bound_to_us(&self, card: &Card) -> io::Result<bool>;
    /// Bind the card to our driver.
    fn take(&self, card: &Card) -> io::Result<()>;
    /// Give the card back to the vendor's driver.
    fn give_back(&self, card: &Card) -> io::Result<()>;
    /// Start the radio process and AWDL on a taken card.
    fn start_radio(&self, card: &Card) -> io::Result<Box<dyn Radio>>;
}

struct Inner {
    mode: Mode,
    card: Result<Card, String>,
    state: RadioState,
    /// Connection ID -> when its lease runs out.
    leases: HashMap<u64, Instant>,
    /// When the last lease ended.
    idle_since: Option<Instant>,
    radio: Option<Box<dyn Radio>>,
}

pub struct Service<P: Platform> {
    platform: Arc<P>,
    inner: Mutex<Inner>,
    /// Serialises taking and giving back.
    transition: tokio::sync::Mutex<()>,
    events: broadcast::Sender<Event>,
    version: String,
}

impl<P: Platform> Service<P> {
    /// Find the card and make sure it is not left taken from an earlier run.
    pub async fn start(platform: P, mode: Mode) -> Arc<Self> {
        let platform = Arc::new(platform);
        let card = {
            let platform = platform.clone();
            blocking(move || find_card(platform.as_ref())).await
        };
        if let Err(reason) = &card {
            info!("AirDrop unavailable: {reason}");
        }
        let (events, _) = broadcast::channel(64);
        let service = Arc::new(Service {
            platform,
            inner: Mutex::new(Inner {
                mode,
                card,
                state: RadioState::Windows,
                leases: HashMap::new(),
                idle_since: None,
                radio: None,
            }),
            transition: tokio::sync::Mutex::new(()),
            events,
            version: env!("CARGO_PKG_VERSION").into(),
        });
        // A card still on our driver with no radio running: a crash or a
        // power cut while it was taken. Give it back first.
        service.give_back_if_left_taken().await;
        tokio::spawn(service.clone().housekeeping());
        service
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn set_state(&self, state: RadioState) {
        self.lock().state = state;
        let _ = self.events.send(Event::Radio { state });
    }

    pub fn state(&self) -> RadioState {
        self.lock().state
    }

    /// The `awdl` event of the running radio.
    pub fn awdl(&self) -> Option<Event> {
        self.lock().radio.as_ref().map(|radio| Event::Awdl {
            interface_index: radio.interface_index(),
            address: mac(radio.address()),
        })
    }

    pub fn lease_count(&self) -> usize {
        self.lock().leases.len()
    }

    pub fn hello(&self) -> Reply {
        let inner = self.lock();
        let (card, unsupported) = match &inner.card {
            Ok(card) => (
                Some(CardInfo {
                    name: card.entry.name.into(),
                    hardware_id: card.hardware_id.clone(),
                    backend: card.entry.backend.name().into(),
                    bus: card.entry.bus,
                    driver_installed: self.platform.driver_installed(card),
                }),
                None,
            ),
            Err(reason) => (None, Some(reason.clone())),
        };
        Reply::Hello {
            api: crate::protocol::API,
            version: self.version.clone(),
            card,
            unsupported,
            mode: inner.mode,
        }
    }

    /// Hold AWDL for connection `conn` for `lease`; brings it up if needed.
    pub async fn acquire(self: &Arc<Self>, conn: u64, lease: Duration) -> Reply {
        {
            let mut inner = self.lock();
            if inner.mode == Mode::Off {
                return Reply::error(ErrorCode::ModeOff, "AirDrop is turned off");
            }
            if let Err(reason) = &inner.card {
                return Reply::error(ErrorCode::NoCard, reason.clone());
            }
            inner
                .leases
                .insert(conn, Instant::now() + lease.min(MAX_LEASE));
            inner.idle_since = None;
        }
        match self.bring_up().await {
            Ok(()) => Reply::Ok,
            Err((code, message)) => {
                self.lock().leases.remove(&conn);
                Reply::error(code, message)
            }
        }
    }

    pub fn release(&self, conn: u64) {
        let mut inner = self.lock();
        if inner.leases.remove(&conn).is_some() && inner.leases.is_empty() {
            inner.idle_since = Some(Instant::now());
        }
    }

    pub async fn set_mode(self: &Arc<Self>, mode: Mode) -> Reply {
        self.lock().mode = mode;
        if mode == Mode::Off {
            self.lock().leases.clear();
            self.bring_down(None).await;
        }
        Reply::Ok
    }

    /// Turn off and make sure the card is the vendor's again, whatever
    /// state it was left in.
    pub async fn restore_windows_wifi(self: &Arc<Self>) -> Reply {
        self.lock().mode = Mode::Off;
        self.lock().leases.clear();
        self.bring_down(None).await;
        self.give_back_if_left_taken().await;
        Reply::Ok
    }

    /// The system is about to sleep: never sleep with the card taken.
    pub async fn suspend(self: &Arc<Self>) {
        self.lock().leases.clear();
        self.bring_down(None).await;
    }

    async fn bring_up(self: &Arc<Self>) -> Result<(), (ErrorCode, String)> {
        let _transition = self.transition.lock().await;
        let card = {
            let inner = self.lock();
            if inner.radio.is_some() {
                return Ok(());
            }
            inner
                .card
                .clone()
                .map_err(|reason| (ErrorCode::NoCard, reason))?
        };
        self.set_state(RadioState::Taking);
        let platform = self.platform.clone();
        let taken = card.clone();
        if let Err(err) = blocking(move || platform.take(&taken)).await {
            warn!("could not take {}: {err}", card.entry.name);
            self.fail(
                ErrorCode::Driver,
                format!("could not take the Wi-Fi card: {err}"),
            );
            self.give_back(&card).await;
            return Err((ErrorCode::Driver, err.to_string()));
        }
        let platform = self.platform.clone();
        let started = card.clone();
        match blocking(move || platform.start_radio(&started)).await {
            Ok(radio) => {
                let _ = self.events.send(Event::Awdl {
                    interface_index: radio.interface_index(),
                    address: mac(radio.address()),
                });
                self.watch_radio(radio.failed(), radio.peer_count());
                self.lock().radio = Some(radio);
                self.set_state(RadioState::Up);
                Ok(())
            }
            Err(err) => {
                warn!("radio for {} did not start: {err}", card.entry.name);
                self.fail(ErrorCode::Radio, format!("the radio did not start: {err}"));
                self.give_back(&card).await;
                Err((ErrorCode::Radio, err.to_string()))
            }
        }
    }

    async fn bring_down(self: &Arc<Self>, error: Option<String>) {
        let _transition = self.transition.lock().await;
        let (radio, card) = {
            let mut inner = self.lock();
            (inner.radio.take(), inner.card.clone())
        };
        let Some(radio) = radio else {
            return;
        };
        if let Some(message) = error {
            self.fail(ErrorCode::Radio, message);
        }
        self.set_state(RadioState::Returning);
        blocking(move || radio.stop()).await;
        if let Ok(card) = card {
            self.give_back(&card).await;
        }
        self.set_state(RadioState::Windows);
    }

    async fn give_back(&self, card: &Card) {
        let platform = self.platform.clone();
        let card = card.clone();
        if let Err(err) = blocking(move || platform.give_back(&card)).await {
            warn!("could not give the card back: {err}");
            self.fail(
                ErrorCode::Driver,
                format!("could not give the Wi-Fi card back to Windows: {err}"),
            );
            return;
        }
        self.set_state(RadioState::Windows);
    }

    async fn give_back_if_left_taken(&self) {
        let card = match &self.lock().card {
            Ok(card) => card.clone(),
            Err(_) => return,
        };
        if self.lock().radio.is_some() {
            return;
        }
        let platform = self.platform.clone();
        let checked = card.clone();
        if blocking(move || platform.bound_to_us(&checked))
            .await
            .unwrap_or(false)
        {
            info!("{} was left on our driver; giving it back", card.entry.name);
            self.give_back(&card).await;
        }
    }

    fn fail(&self, code: ErrorCode, message: String) {
        self.lock().state = RadioState::Error;
        let _ = self.events.send(Event::Radio {
            state: RadioState::Error,
        });
        let _ = self.events.send(Event::Error { code, message });
    }

    fn watch_radio(
        self: &Arc<Self>,
        mut failed: watch::Receiver<Option<String>>,
        mut peers: watch::Receiver<usize>,
    ) {
        let service = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    changed = failed.changed() => {
                        let reason = failed.borrow().clone();
                        if changed.is_err() || reason.is_some() {
                            if service.lock().radio.is_some() {
                                let reason = reason.unwrap_or_else(|| "the radio stopped".into());
                                service.bring_down(Some(reason)).await;
                            }
                            return;
                        }
                    }
                    changed = peers.changed() => {
                        if changed.is_err() {
                            return;
                        }
                        let count = *peers.borrow();
                        let _ = service.events.send(Event::PeerCount { count });
                    }
                }
            }
        });
    }

    /// Expire leases and give the card back once idle.
    async fn housekeeping(self: Arc<Self>) {
        let mut tick = tokio::time::interval(TICK);
        loop {
            tick.tick().await;
            if Arc::strong_count(&self) == 1 {
                return;
            }
            let idle_done = {
                let mut inner = self.lock();
                let now = Instant::now();
                let before = inner.leases.len();
                inner.leases.retain(|_, until| *until > now);
                if before > 0 && inner.leases.is_empty() {
                    inner.idle_since = Some(now);
                }
                inner.radio.is_some()
                    && inner.leases.is_empty()
                    && inner
                        .idle_since
                        .is_none_or(|since| now.duration_since(since) >= IDLE)
            };
            if idle_done {
                info!("no lease for {}s, giving the card back", IDLE.as_secs());
                self.bring_down(None).await;
            }
        }
    }
}

fn find_card<P: Platform>(platform: &P) -> Result<Card, String> {
    let devices = platform
        .devices()
        .map_err(|e| format!("could not list devices: {e}"))?;
    match catalog::find(&devices) {
        Found::Card {
            device,
            entry,
            hardware_id,
        } => Ok(Card {
            device,
            entry,
            hardware_id,
        }),
        Found::None(reason) => Err(reason),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(f)
        .await
        .expect("blocking task panicked")
}

pub fn mac(addr: [u8; 6]) -> String {
    addr.iter()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    pub(crate) struct Fake {
        pub taken: AtomicBool,
        pub takes: AtomicUsize,
        pub give_backs: AtomicUsize,
        pub fail_radio: AtomicBool,
        pub stopper: Mutex<Option<watch::Sender<Option<String>>>>,
    }

    pub(crate) struct FakeRadio {
        failed: watch::Receiver<Option<String>>,
        peers: watch::Receiver<usize>,
        _peers_tx: watch::Sender<usize>,
    }

    impl Radio for FakeRadio {
        fn interface_index(&self) -> u32 {
            42
        }
        fn address(&self) -> [u8; 6] {
            [2, 0, 0, 0, 0, 1]
        }
        fn failed(&self) -> watch::Receiver<Option<String>> {
            self.failed.clone()
        }
        fn peer_count(&self) -> watch::Receiver<usize> {
            self.peers.clone()
        }
        fn stop(self: Box<Self>) {}
    }

    impl Platform for Arc<Fake> {
        fn devices(&self) -> io::Result<Vec<Device>> {
            Ok(vec![Device {
                instance_id: r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086\1".into(),
                hardware_ids: vec![r"PCI\VEN_8086&DEV_2725&SUBSYS_00248086".into()],
            }])
        }
        fn driver_installed(&self, _card: &Card) -> bool {
            true
        }
        fn bound_to_us(&self, _card: &Card) -> io::Result<bool> {
            Ok(self.taken.load(Ordering::SeqCst))
        }
        fn take(&self, _card: &Card) -> io::Result<()> {
            self.takes.fetch_add(1, Ordering::SeqCst);
            self.taken.store(true, Ordering::SeqCst);
            Ok(())
        }
        fn give_back(&self, _card: &Card) -> io::Result<()> {
            self.give_backs.fetch_add(1, Ordering::SeqCst);
            self.taken.store(false, Ordering::SeqCst);
            Ok(())
        }
        fn start_radio(&self, _card: &Card) -> io::Result<Box<dyn Radio>> {
            if self.fail_radio.load(Ordering::SeqCst) {
                return Err(io::Error::other("no 2 MiB block below 4 GiB"));
            }
            let (tx, failed) = watch::channel(None);
            *self.stopper.lock().unwrap() = Some(tx);
            let (peers_tx, peers) = watch::channel(0);
            Ok(Box::new(FakeRadio {
                failed,
                peers,
                _peers_tx: peers_tx,
            }))
        }
    }

    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn takes_on_acquire_and_gives_back_when_idle() {
        let fake = Arc::new(Fake::default());
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        assert_eq!(service.acquire(1, Duration::from_secs(30)).await, Reply::Ok);
        assert_eq!(service.state(), RadioState::Up);
        assert_eq!(fake.takes.load(Ordering::SeqCst), 1);
        // A second client shares it.
        assert_eq!(service.acquire(2, Duration::from_secs(30)).await, Reply::Ok);
        assert_eq!(fake.takes.load(Ordering::SeqCst), 1);

        service.release(1);
        service.release(2);
        tokio::time::pause();
        tokio::time::advance(IDLE - Duration::from_secs(5)).await;
        settle().await;
        assert_eq!(service.state(), RadioState::Up);
        tokio::time::advance(Duration::from_secs(10)).await;
        settle().await;
        // Blocking work runs on real threads.
        tokio::time::resume();
        for _ in 0..100 {
            if service.state() == RadioState::Windows {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(service.state(), RadioState::Windows);
        assert!(!fake.taken.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_card_left_taken_is_given_back_at_start() {
        let fake = Arc::new(Fake::default());
        fake.taken.store(true, Ordering::SeqCst);
        let _service = Service::start(fake.clone(), Mode::OnDemand).await;
        assert!(!fake.taken.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_radio_that_fails_to_start_leaves_the_card_with_windows() {
        let fake = Arc::new(Fake::default());
        fake.fail_radio.store(true, Ordering::SeqCst);
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        let reply = service.acquire(1, Duration::from_secs(30)).await;
        assert!(matches!(
            reply,
            Reply::Error {
                code: ErrorCode::Radio,
                ..
            }
        ));
        assert!(!fake.taken.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_radio_that_dies_is_cleaned_up() {
        let fake = Arc::new(Fake::default());
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        let mut events = service.subscribe();
        assert_eq!(service.acquire(1, Duration::from_secs(30)).await, Reply::Ok);
        let stopper = fake.stopper.lock().unwrap().take().unwrap();
        stopper.send(Some("radio process exited".into())).unwrap();
        for _ in 0..100 {
            if service.state() == RadioState::Windows {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(service.state(), RadioState::Windows);
        assert!(!fake.taken.load(Ordering::SeqCst));
        let mut saw_error = false;
        while let Ok(event) = events.try_recv() {
            saw_error |= matches!(event, Event::Error { .. });
        }
        assert!(saw_error);
    }

    #[tokio::test]
    async fn off_and_restore() {
        let fake = Arc::new(Fake::default());
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        assert_eq!(service.acquire(1, Duration::from_secs(30)).await, Reply::Ok);
        assert_eq!(service.restore_windows_wifi().await, Reply::Ok);
        assert!(!fake.taken.load(Ordering::SeqCst));
        let reply = service.acquire(1, Duration::from_secs(30)).await;
        assert!(matches!(
            reply,
            Reply::Error {
                code: ErrorCode::ModeOff,
                ..
            }
        ));
        assert_eq!(service.set_mode(Mode::OnDemand).await, Reply::Ok);
        assert_eq!(service.acquire(1, Duration::from_secs(30)).await, Reply::Ok);
    }
}
