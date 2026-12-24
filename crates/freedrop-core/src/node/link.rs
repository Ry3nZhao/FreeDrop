//! Direct links (S2b-2): when a device found over a side channel shares no
//! network with us, ask it to host one and join it. See [`crate::link`].
//!
//! The asked device hosts, the asking device joins - so the asker can always
//! dial the host's well-known address on the new network, and the QUIC
//! connection goes in the direction it was going to go anyway.
//!
//! Setting up a network takes seconds, longer than one introduction should
//! keep a Bluetooth connection open. So the host answers the first request
//! with "pending" and starts in the background; the asker repeats the
//! request until the credentials arrive.
//!
//! A link is released when no connection has used it for a while
//! ([`Link::idle_timeout`]).

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tracing::{debug, info, warn};

use super::{Inner, Route};
use crate::backend::{Connection, HostedLink, Link, PeerAddr};
use crate::intro::{self, LinkAnswer, LinkOffer};
use crate::link::{LinkCredentials, LinkSecret, seal};
use crate::{Error, Result};

/// Upper bound for getting the credentials of a link from the other device
/// (it may have to start its network first).
const LINK_SETUP_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for joining a network.
const LINK_JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a failed attempt to host keeps us from trying again.
const HOST_RETRY: Duration = Duration::from_secs(10);
/// What a pending answer suggests, in milliseconds.
const RETRY_MS: u16 = 1000;
/// Bounds for honouring the other side's suggestion.
const RETRY_MIN: Duration = Duration::from_millis(250);
const RETRY_MAX: Duration = Duration::from_secs(3);
/// Upper bound for one introduction exchange.
const ASK_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Default)]
enum Hosting {
    #[default]
    Idle,
    Starting,
    Up(usize, HostedLink),
    Failed(Instant),
}

/// What the node's links are doing.
pub(crate) struct LinkState {
    hosting: Hosting,
    /// Index into the link backends, name of a network we joined and the
    /// host's address on it.
    joined: Option<(usize, String, Ipv4Addr)>,
    /// Connections that ran across a link; those not closed keep it up.
    /// Every session closes its connection explicitly when done, so
    /// holding them here does not keep them open; checking the session
    /// objects instead would not do, since streams outlive them.
    conns: Vec<Arc<dyn Connection>>,
    last_use: Instant,
}

impl Default for LinkState {
    fn default() -> Self {
        LinkState {
            hosting: Hosting::Idle,
            joined: None,
            conns: Vec::new(),
            last_use: Instant::now(),
        }
    }
}

fn in_subnet(ip: Ipv4Addr, net: Ipv4Addr, prefix: u8) -> bool {
    let mask = u32::MAX
        .checked_shl(32 - u32::from(prefix.min(32)))
        .unwrap_or(0);
    u32::from(ip) & mask == u32::from(net) & mask
}

impl Inner {
    fn link_lock(&self) -> std::sync::MutexGuard<'_, LinkState> {
        self.link.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn joinable_link(&self) -> Option<&Arc<dyn Link>> {
        self.backends.links.iter().find(|link| link.can_join())
    }

    /// After a plain introduction: should we ask for a link instead of
    /// dialling `addrs`? Yes if we could join one and none of the addresses
    /// is on a network we are on.
    pub(crate) fn wants_link(&self, addrs: &[PeerAddr]) -> bool {
        self.joinable_link().is_some()
            && !addrs.iter().any(|addr| match addr {
                PeerAddr::Quic(addr) => self
                    .backends
                    .links
                    .iter()
                    .any(|link| link.on_link(addr.ip())),
                _ => false,
            })
    }

    /// Our QUIC port, for the endpoint handed out with a hosted link.
    fn quic_port(&self) -> Option<u16> {
        self.backends
            .transports
            .iter()
            .flat_map(|transport| transport.local_endpoints())
            .find_map(|endpoint| match endpoint {
                PeerAddr::Quic(addr) if addr.port() != 0 => Some(addr.port()),
                _ => None,
            })
    }

    /// Host side: answer a [`LinkOffer`] from a device that was admitted.
    /// `None` if we cannot help, in which case the plain answer is given.
    pub(crate) fn answer_link(self: &Arc<Self>, offer: &LinkOffer) -> Option<LinkAnswer> {
        if !offer.can_join {
            return None;
        }
        let (index, link) = self
            .backends
            .links
            .iter()
            .enumerate()
            .find(|(_, link)| link.can_host())?;
        let port = self.quic_port()?;
        let mut state = self.link_lock();
        state.last_use = Instant::now();
        match &state.hosting {
            Hosting::Up(_, hosted) => {
                let credentials = LinkCredentials {
                    ssid: hosted.ssid.clone(),
                    passphrase: hosted.passphrase.clone(),
                    endpoint: std::net::SocketAddrV4::new(hosted.address, port),
                    frequency: hosted.frequency,
                };
                match seal(&offer.key, &credentials) {
                    Ok(sealed) => Some(LinkAnswer::Ready(sealed)),
                    Err(err) => {
                        warn!("cannot hand out the hosted network: {err}");
                        None
                    }
                }
            }
            Hosting::Starting => Some(LinkAnswer::Pending { retry_ms: RETRY_MS }),
            Hosting::Failed(at) if at.elapsed() < HOST_RETRY => None,
            Hosting::Idle | Hosting::Failed(_) => {
                state.hosting = Hosting::Starting;
                drop(state);
                let inner = self.clone();
                let link = link.clone();
                self.rt.spawn(async move {
                    let result = link.host().await;
                    let mut state = inner.link_lock();
                    state.last_use = Instant::now();
                    state.hosting = match result {
                        Ok(hosted) => {
                            info!("hosting {hosted:?} over {}", link.name());
                            Hosting::Up(index, hosted)
                        }
                        Err(err) => {
                            warn!("could not host a network over {}: {err}", link.name());
                            Hosting::Failed(Instant::now())
                        }
                    };
                });
                Some(LinkAnswer::Pending { retry_ms: RETRY_MS })
            }
        }
    }

    /// Asking side: get a link to the device behind `route` and return its
    /// address on it.
    pub(crate) async fn link_route(&self, route: &Route) -> Result<Vec<PeerAddr>> {
        let Some(link) = self.joinable_link() else {
            return Err(Error::Transport("the device is not on any network".into()));
        };
        self.check_legacy(route)?;
        let secret = LinkSecret::new();
        let offer = LinkOffer {
            can_join: true,
            can_host: self.backends.links.iter().any(|link| link.can_host()),
            key: secret.public(),
        };
        let deadline = Instant::now() + LINK_SETUP_TIMEOUT;
        let mut last = Error::Transport("no side channel can reach this device".into());
        for introducer in &self.backends.introducers {
            for addr in route.addrs.iter().filter(|addr| introducer.supports(addr)) {
                loop {
                    // One key for both: the answer is sealed to it, and so
                    // are the credentials inside (a device from before
                    // protocol 2 only does the latter). The knock is bound
                    // to it, so nobody in between can swap in their own.
                    let request = route.intro_request(&secret, Some(offer.clone()));
                    let asked =
                        tokio::time::timeout(ASK_TIMEOUT, introducer.ask(addr, &request.encode()))
                            .await
                            .unwrap_or(Err(Error::Timeout));
                    match asked
                        .and_then(|response| self.open_introduction(route, &response, &secret))
                    {
                        Ok(intro::Response::Link(LinkAnswer::Pending { retry_ms })) => {
                            let wait =
                                Duration::from_millis(retry_ms.into()).clamp(RETRY_MIN, RETRY_MAX);
                            if Instant::now() + wait > deadline {
                                return Err(Error::Timeout);
                            }
                            debug!("link pending, asking again in {wait:?}");
                            tokio::time::sleep(wait).await;
                        }
                        Ok(intro::Response::Link(LinkAnswer::Ready(sealed))) => {
                            let credentials = secret.open(&sealed)?;
                            return self.join_link(link, &credentials).await;
                        }
                        Ok(intro::Response::Reachable(_)) => {
                            return Err(Error::Transport(
                                "no common network, and the device cannot set up a direct link"
                                    .into(),
                            ));
                        }
                        Ok(intro::Response::Refused) => {
                            return Err(Error::Transport(
                                "the device refused the introduction".into(),
                            ));
                        }
                        Err(err) => {
                            debug!("link request over {} failed: {err}", introducer.name());
                            last = err;
                            break;
                        }
                    }
                }
            }
        }
        Err(last)
    }

    async fn join_link(
        &self,
        link: &Arc<dyn Link>,
        credentials: &LinkCredentials,
    ) -> Result<Vec<PeerAddr>> {
        let index = self
            .backends
            .links
            .iter()
            .position(|candidate| Arc::ptr_eq(candidate, link))
            .expect("the link is one of ours");
        let already = {
            let mut state = self.link_lock();
            state.last_use = Instant::now();
            state.joined.as_ref()
                == Some(&(index, credentials.ssid.clone(), *credentials.endpoint.ip()))
        };
        if !already {
            debug!("joining {credentials:?} over {}", link.name());
            tokio::time::timeout(LINK_JOIN_TIMEOUT, link.join(credentials))
                .await
                .unwrap_or(Err(Error::Timeout))?;
        }
        let mut state = self.link_lock();
        state.joined = Some((index, credentials.ssid.clone(), *credentials.endpoint.ip()));
        state.last_use = Instant::now();
        Ok(vec![PeerAddr::Quic(SocketAddr::V4(credentials.endpoint))])
    }

    /// Count `conn` as using a link for as long as it is in use.
    pub(crate) fn hold_link(&self, conn: &Arc<dyn Connection>) {
        let mut state = self.link_lock();
        state.conns.push(conn.clone());
        state.last_use = Instant::now();
    }

    /// Does an incoming connection come across a link: from a device on
    /// the network we host, or from the host of the network we joined?
    pub(crate) fn over_link(&self, conn: &Arc<dyn Connection>) -> bool {
        let Ok(SocketAddr::V4(remote)) = conn.remote().parse::<SocketAddr>() else {
            return false;
        };
        let ip = *remote.ip();
        let state = self.link_lock();
        let hosted = matches!(&state.hosting,
            Hosting::Up(_, hosted) if in_subnet(ip, hosted.address, hosted.prefix));
        let joined = matches!(&state.joined, Some((_, _, host)) if *host == ip);
        hosted || joined
    }

    /// Release links nobody uses any more.
    pub(crate) async fn link_reaper(self: Arc<Self>) {
        let idle = self
            .backends
            .links
            .iter()
            .map(|link| link.idle_timeout())
            .max()
            .unwrap_or(crate::link::LINK_IDLE);
        let interval = (idle / 4).clamp(Duration::from_millis(100), Duration::from_secs(10));
        loop {
            tokio::select! {
                _ = self.shutdown.cancelled() => return,
                _ = tokio::time::sleep(interval) => {}
            }
            let release: Vec<usize> = {
                let mut state = self.link_lock();
                state.conns.retain(|conn| !conn.is_closed());

                if !state.conns.is_empty() {
                    state.last_use = Instant::now();
                }
                if state.last_use.elapsed() < idle {
                    continue;
                }
                let mut release = Vec::new();
                if let Hosting::Up(index, _) = state.hosting {
                    release.push(index);
                    state.hosting = Hosting::Idle;
                }
                if let Some((index, _, _)) = state.joined.take() {
                    release.push(index);
                }
                release
            };
            for index in release {
                if let Some(link) = self.backends.links.get(index) {
                    info!("releasing the idle {} link", link.name());
                    link.release().await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnets() {
        let net = Ipv4Addr::new(192, 168, 137, 1);
        assert!(in_subnet(Ipv4Addr::new(192, 168, 137, 77), net, 24));
        assert!(!in_subnet(Ipv4Addr::new(192, 168, 138, 77), net, 24));
        assert!(in_subnet(Ipv4Addr::new(10, 1, 2, 3), net, 0));
        assert!(!in_subnet(Ipv4Addr::new(192, 168, 137, 2), net, 32));
    }
}
