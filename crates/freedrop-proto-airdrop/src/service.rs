//! Getting `awdl0` from `freedrop-airdropd` (`docs/AIRDROP.md` section 4.2).
//!
//! The service takes the Wi-Fi card only while someone holds a lease. The
//! adapter holds one while the send sheet is open, while a send runs and
//! while the local device is visible to everyone, renews it while it needs
//! it and releases it as soon as it does not. When the service reports
//! AWDL up on an interface, the adapter receives and browses there; when
//! the card goes back to Windows, it stops.
//!
//! A failed take is not retried by itself: taking the card swaps its
//! driver, and doing that every few seconds would keep cutting the
//! computer's Wi-Fi. The next request (opening the send sheet again,
//! becoming visible again) tries again.

use std::collections::VecDeque;
use std::io;
use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use freedrop_airdrop_ctl::{
    self as ctl, ConnectError, ErrorCode, Event, Mode, RadioState, Reply, Request,
};
use freedrop_core::external::ProtocolState;
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

pub(crate) use freedrop_airdrop_ctl::Reason;

use crate::{AWDL_INTERFACE, Shared};

/// How long one lease lasts; renewed at a third of that.
const LEASE: Duration = Duration::from_secs(45);
/// How often to look for a service that is not running.
const RECONNECT: Duration = Duration::from_secs(10);
/// How long the interface the service announced may take to show its
/// address.
const LINK_WAIT: Duration = Duration::from_secs(5);

/// The service, as the adapter sees it. [`PipeService`] is the real one.
#[async_trait]
pub trait ServiceLink: Send + Sync {
    async fn connect(&self) -> Result<Box<dyn ctl::Stream>, ConnectError>;
    /// The link-local address and scope to use on the interface the service
    /// announced (`interface_index`, AWDL MAC `address`).
    fn resolve(&self, interface_index: u32, address: &str) -> io::Result<(Ipv6Addr, u32)>;
    /// Why nothing answers, for the settings page.
    fn not_running(&self) -> String;
}

/// `freedrop-airdropd` on this machine.
#[derive(Debug, Default)]
pub struct PipeService;

#[async_trait]
impl ServiceLink for PipeService {
    async fn connect(&self) -> Result<Box<dyn ctl::Stream>, ConnectError> {
        ctl::connect().await
    }

    /// Only the interface named `awdl0` (a Wintun adapter, which takes an
    /// administrator to create) is used, whatever index the other end of
    /// the pipe names.
    fn resolve(&self, interface_index: u32, _address: &str) -> io::Result<(Ipv6Addr, u32)> {
        let link = crate::find_link(&crate::Interface::Named(AWDL_INTERFACE.into()))?;
        if link.1 != interface_index {
            warn!(
                "the service announced interface {interface_index}, {AWDL_INTERFACE} is {}",
                link.1
            );
        }
        Ok(link)
    }

    fn not_running(&self) -> String {
        if installed() {
            "the FreeDrop AirDrop service is not running (its log is in \
             %ProgramData%\\FreeDrop\\airdrop\\service.log)"
                .into()
        } else {
            "the FreeDrop AirDrop component is not installed".into()
        }
    }
}

/// The component's files are there (`installer/airdrop/common.ps1`).
fn installed() -> bool {
    #[cfg(windows)]
    {
        std::env::var_os("ProgramFiles").is_some_and(|dir| {
            std::path::Path::new(&dir)
                .join(r"FreeDrop\airdrop\freedrop-airdropd.exe")
                .is_file()
        })
    }
    #[cfg(not(windows))]
    {
        std::path::Path::new("/usr/lib/freedrop/freedrop-airdropd").is_file()
    }
}

/// What the adapter needs the card for, if anything.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Need {
    pub reason: Option<Reason>,
    /// Counts the times the card went from not needed to needed, so that a
    /// quick "no, yes again" still counts as asking again.
    pub asks: u64,
}

/// Keep talking to the service until `stop`.
pub(crate) async fn run(
    shared: Arc<Shared>,
    service: Arc<dyn ServiceLink>,
    mut need: watch::Receiver<Need>,
    stop: CancellationToken,
) {
    loop {
        let wait = match service.connect().await {
            Ok(stream) => {
                let session = Session::new(&shared, service.as_ref(), stream);
                let end = session.run(&mut need, &stop).await;
                shared.set_link(None).await;
                match end {
                    End::Stopped => return,
                    End::Lost(reason) => {
                        shared.report(ProtocolState::Unavailable { reason });
                        Duration::from_secs(2)
                    }
                }
            }
            Err(ConnectError::NotRunning) => {
                shared.report(ProtocolState::Unavailable {
                    reason: service.not_running(),
                });
                RECONNECT
            }
            Err(err) => {
                shared.report(ProtocolState::Unavailable {
                    reason: err.to_string(),
                });
                RECONNECT
            }
        };
        tokio::select! {
            _ = stop.cancelled() => return,
            _ = tokio::time::sleep(wait) => {}
        }
    }
}

enum End {
    /// The adapter stopped.
    Stopped,
    /// The connection closed or broke.
    Lost(String),
}

/// A request whose reply has not come yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pending {
    Hello,
    Acquire,
    Other,
}

struct Session<'a> {
    shared: &'a Arc<Shared>,
    service: &'a dyn ServiceLink,
    stream: Option<Box<dyn ctl::Stream>>,
    pending: VecDeque<Pending>,
    /// Hello said there is a card to use.
    usable: bool,
    radio: RadioState,
    awdl: Option<(u32, String)>,
    /// A lease is held or asked for.
    leased: bool,
    /// The ask an `acquire` in flight is for.
    acquiring: Option<u64>,
    /// Taking the card failed at this ask; wait for the next before
    /// trying again.
    failed: Option<u64>,
    /// The last failure, shown until AWDL comes up.
    error: Option<String>,
}

impl<'a> Session<'a> {
    fn new(
        shared: &'a Arc<Shared>,
        service: &'a dyn ServiceLink,
        stream: Box<dyn ctl::Stream>,
    ) -> Self {
        Session {
            shared,
            service,
            stream: Some(stream),
            pending: VecDeque::new(),
            usable: false,
            radio: RadioState::Windows,
            awdl: None,
            leased: false,
            acquiring: None,
            failed: None,
            error: None,
        }
    }

    async fn run(mut self, need: &mut watch::Receiver<Need>, stop: &CancellationToken) -> End {
        let (read, mut write) = tokio::io::split(self.stream.take().expect("new"));
        let mut lines = BufReader::new(read).lines();
        let mut renew = tokio::time::interval(LEASE / 3);
        renew.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        if self
            .request(&mut write, Request::Hello { api: ctl::API }, Pending::Hello)
            .await
            .is_err()
        {
            return End::Lost("the FreeDrop AirDrop service closed the connection".into());
        }
        loop {
            let result = tokio::select! {
                _ = stop.cancelled() => {
                    // Switched off: give the card back now rather than after
                    // the service's idle time (`docs/AIRDROP.md` section 7,
                    // "pause AirDrop").
                    if self.usable {
                        let _ = send(&mut write, &Request::SetMode { mode: Mode::Off }).await;
                    }
                    let _ = write.shutdown().await;
                    return End::Stopped;
                }
                line = lines.next_line() => match line {
                    Ok(Some(line)) => match serde_json::from_str::<Reply>(&line) {
                        Ok(reply) => self.on_reply(&mut write, reply, need).await,
                        Err(err) => {
                            debug!("unreadable line from the AirDrop service: {err}");
                            Ok(())
                        }
                    },
                    Ok(None) | Err(_) => {
                        return End::Lost("the FreeDrop AirDrop service stopped".into());
                    }
                },
                changed = need.changed() => match changed {
                    Ok(()) => {
                        let now = *need.borrow_and_update();
                        self.on_need(&mut write, now).await
                    }
                    Err(_) => return End::Stopped,
                },
                _ = renew.tick(), if self.leased && self.acquiring.is_none() => {
                    let now = *need.borrow();
                    self.on_need(&mut write, now).await
                }
            };
            if result.is_err() {
                return End::Lost("the FreeDrop AirDrop service closed the connection".into());
            }
        }
    }

    async fn request<W: AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        request: Request,
        pending: Pending,
    ) -> io::Result<()> {
        self.pending.push_back(pending);
        send(write, &request).await
    }

    async fn on_need<W: AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        need: Need,
    ) -> io::Result<()> {
        if !self.usable {
            return Ok(());
        }
        match need.reason {
            Some(reason) => {
                if self.failed == Some(need.asks) || self.acquiring.is_some() {
                    return Ok(());
                }
                self.failed = None;
                self.leased = true;
                self.acquiring = Some(need.asks);
                let lease_ms = LEASE.as_millis() as u64;
                self.request(
                    write,
                    Request::Acquire { reason, lease_ms },
                    Pending::Acquire,
                )
                .await
            }
            None => {
                if !std::mem::take(&mut self.leased) {
                    return Ok(());
                }
                self.request(write, Request::Release, Pending::Other).await
            }
        }
    }

    async fn on_reply<W: AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        reply: Reply,
        need: &mut watch::Receiver<Need>,
    ) -> io::Result<()> {
        let answered = match &reply {
            Reply::Event(_) => None,
            _ => self.pending.pop_front(),
        };
        match reply {
            Reply::Hello {
                card,
                unsupported,
                mode,
                ..
            } => {
                let Some(card) = card else {
                    // The service says which card and why, as a sentence.
                    self.shared.report(ProtocolState::Unavailable {
                        reason: unsupported.unwrap_or_else(|| {
                            "no Wi-Fi card that can do AirDrop was found".into()
                        }),
                    });
                    return Ok(());
                };
                info!("AirDrop service: {} ({})", card.name, card.backend);
                self.usable = true;
                if mode == Mode::Off {
                    // The switch in FreeDrop's settings is on.
                    self.request(
                        write,
                        Request::SetMode {
                            mode: Mode::OnDemand,
                        },
                        Pending::Other,
                    )
                    .await?;
                }
                // Answered with the radio's state as an event, which takes no
                // place among the replies.
                send(write, &Request::Subscribe).await?;
                self.report();
                let now = *need.borrow_and_update();
                self.on_need(write, now).await?;
            }
            Reply::Ok => {
                if answered == Some(Pending::Acquire) {
                    self.acquiring = None;
                }
            }
            Reply::Error { code, message } => match answered {
                Some(Pending::Hello) => {
                    self.shared.report(ProtocolState::Unavailable {
                        reason: format!(
                            "the AirDrop component does not match this version of FreeDrop; \
                             reinstall it ({message})"
                        ),
                    });
                }
                Some(Pending::Acquire) => {
                    self.failed = self.acquiring.take();
                    self.leased = false;
                    self.error = Some(match code {
                        ErrorCode::Driver | ErrorCode::Radio => {
                            format!("the Wi-Fi card could not be used for AirDrop: {message}")
                        }
                        _ => message,
                    });
                    self.report();
                    // Asked again while that one was failing: try again.
                    let now = *need.borrow();
                    self.on_need(write, now).await?;
                }
                _ => debug!("AirDrop service: {message}"),
            },
            Reply::Event(event) => {
                let asks = need.borrow().asks;
                self.on_event(write, event, asks).await?
            }
        }
        Ok(())
    }

    async fn on_event<W: AsyncWrite + Unpin>(
        &mut self,
        write: &mut W,
        event: Event,
        asks: u64,
    ) -> io::Result<()> {
        match event {
            Event::Radio { state } => {
                let was = std::mem::replace(&mut self.radio, state);
                match state {
                    RadioState::Up => {
                        self.error = None;
                        self.bring_up().await;
                    }
                    RadioState::Taking => {}
                    RadioState::Windows | RadioState::Returning | RadioState::Error => {
                        self.awdl = None;
                        self.shared.set_link(None).await;
                    }
                }
                if was == RadioState::Up && state == RadioState::Error {
                    // AWDL stopped under us (the radio program died, say):
                    // do not take the card straight back.
                    self.failed = Some(asks);
                    if self.leased && self.acquiring.is_none() {
                        self.leased = false;
                        self.request(write, Request::Release, Pending::Other)
                            .await?;
                    }
                }
                self.report();
            }
            Event::Awdl {
                interface_index,
                address,
            } => {
                self.awdl = Some((interface_index, address));
                if self.radio == RadioState::Up {
                    self.bring_up().await;
                    self.report();
                }
            }
            Event::Error { message, .. } => {
                warn!("AirDrop service: {message}");
                self.error = Some(message);
                self.report();
            }
            Event::PeerCount { count } => debug!("AWDL peers: {count}"),
        }
        Ok(())
    }

    /// AWDL is up: find the interface and use it.
    async fn bring_up(&mut self) {
        let Some((index, address)) = self.awdl.clone() else {
            return;
        };
        let deadline = tokio::time::Instant::now() + LINK_WAIT;
        loop {
            match self.service.resolve(index, &address) {
                Ok(link) => {
                    self.shared.set_link(Some(link)).await;
                    return;
                }
                Err(err) if tokio::time::Instant::now() >= deadline => {
                    self.error = Some(format!(
                        "AWDL is up but {AWDL_INTERFACE} cannot be used: {err}"
                    ));
                    return;
                }
                Err(_) => tokio::time::sleep(Duration::from_millis(250)).await,
            }
        }
    }

    fn report(&self) {
        if !self.usable {
            return;
        }
        let state = match (&self.error, self.radio) {
            (_, RadioState::Taking) => ProtocolState::Starting,
            (Some(error), _) => ProtocolState::Degraded {
                reason: error.clone(),
            },
            // Idle on demand is ready: the card is taken when needed.
            _ => ProtocolState::Ready,
        };
        self.shared.report(state);
    }
}

async fn send<W: AsyncWrite + Unpin>(write: &mut W, request: &Request) -> io::Result<()> {
    write.write_all(request.to_line().as_bytes()).await?;
    write.flush().await
}
