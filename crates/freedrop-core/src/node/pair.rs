//! Pairing flows: showing a code (host) and entering a code (joiner).

use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info};

use super::session::linger;
use super::{Inner, Route, Session, sync};
use crate::backend::BiStream;
use crate::group::{Group, MemberHint};
use crate::model::{Device, Event, PairingState};
use crate::pairing::{self, Pake, Role};
use crate::proto::{
    self, ErrorMsg, PairConfirm, PairDone, PairReply, PairStart, PairWelcome, close, errcode,
};
use crate::util::now_unix_ms;
use crate::{Error, Result};

/// Time limit for each protocol step once an attempt is running.
const STEP_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a joiner looks for devices that show a code.
const JOIN_SEARCH: Duration = Duration::from_secs(15);
/// After at least one candidate was tried: how long to wait for more.
const JOIN_SETTLE: Duration = Duration::from_secs(3);

/// State of a device that currently shows a pairing code.
pub(crate) struct Hosting {
    pub code: String,
    /// Milliseconds since the Unix epoch.
    pub expires_at: u64,
    /// Attempts that did not end in a successful pairing.
    failed: u32,
    /// An attempt is in flight; concurrent attempts are refused so that
    /// guesses cannot be parallelised.
    busy: bool,
}

/// Why one join attempt against one candidate failed.
enum AttemptError {
    /// The candidate proved it uses a different code (or is not our host).
    WrongCode,
    Other(Error),
}

impl From<Error> for AttemptError {
    fn from(err: Error) -> Self {
        AttemptError::Other(err)
    }
}

impl Inner {
    pub(crate) fn pairing_start(&self) -> Result<String> {
        let code = pairing::generate_code();
        let expires_at = now_unix_ms() + pairing::CODE_TTL.as_millis() as u64;
        {
            let mut st = self.lock();
            if st.joining.is_some() {
                return Err(Error::InvalidState(
                    "this device is currently joining another device".into(),
                ));
            }
            st.hosting = Some(Hosting {
                code: code.clone(),
                expires_at,
                failed: 0,
                busy: false,
            });
        }
        self.emit(Event::PairingState(PairingState::Hosting {
            code: code.clone(),
            expires_at,
        }));
        self.wake_announcer();
        Ok(code)
    }

    pub(crate) fn pairing_cancel(&self) {
        let was_active = {
            let mut st = self.lock();
            let hosting = st.hosting.take().is_some();
            let joining = st.joining.take();
            if let Some(token) = &joining {
                token.cancel();
            }
            hosting || joining.is_some()
        };
        if was_active {
            self.emit(Event::PairingState(PairingState::Idle));
            self.wake_announcer();
        }
    }

    pub(crate) async fn pairing_join(self: &Arc<Self>, code: &str) -> Result<Device> {
        let code = pairing::normalize_code(code)?;
        let cancel = CancellationToken::new();
        {
            let mut st = self.lock();
            if st.hosting.is_some() {
                return Err(Error::InvalidState(
                    "this device is showing a pairing code itself".into(),
                ));
            }
            if st.joining.is_some() {
                return Err(Error::InvalidState("already joining".into()));
            }
            st.joining = Some(cancel.clone());
        }
        self.emit(Event::PairingState(PairingState::Joining));

        let result = tokio::select! {
            result = self.join_search(&code) => result,
            _ = cancel.cancelled() => Err(Error::Cancelled),
            _ = self.shutdown.cancelled() => Err(Error::Cancelled),
        };

        let was_cancelled = self.lock().joining.take().is_none();
        match &result {
            Ok(device) => {
                self.emit(Event::PairingState(PairingState::Completed {
                    device: device.clone(),
                }));
            }
            // `pairing_cancel` already reported the idle state.
            Err(_) if was_cancelled => {}
            Err(err) => {
                self.emit(Event::PairingState(PairingState::Failed {
                    reason: err.to_string(),
                }));
            }
        }
        result
    }

    /// Try every device that announces the pairing flag until one accepts
    /// the code.
    async fn join_search(self: &Arc<Self>, code: &str) -> Result<Device> {
        let started = Instant::now();
        let mut tried: HashSet<String> = HashSet::new();
        let mut last_attempt: Option<Instant> = None;
        let mut wrong_code = false;
        let mut last_error: Option<Error> = None;
        loop {
            let candidates: Vec<(String, Route)> = {
                let st = self.lock();
                self.pairing_routes(&st)
                    .into_iter()
                    .filter(|(key, _)| !tried.contains(key))
                    .collect()
            };
            for (key, route) in candidates {
                tried.insert(key);
                match self.join_attempt(&route, code).await {
                    Ok(device) => return Ok(device),
                    Err(AttemptError::WrongCode) => wrong_code = true,
                    Err(AttemptError::Other(err)) => {
                        debug!("pairing candidate failed: {err}");
                        last_error = Some(err);
                    }
                }
                last_attempt = Some(Instant::now());
            }
            let settled = last_attempt.is_some_and(|at| at.elapsed() >= JOIN_SETTLE);
            if settled || started.elapsed() >= JOIN_SEARCH {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        Err(if wrong_code {
            Error::Pairing("the code does not match".into())
        } else if let Some(err) = last_error {
            Error::Pairing(format!("could not complete pairing: {err}"))
        } else {
            Error::Pairing("no nearby device is showing a pairing code".into())
        })
    }

    async fn join_attempt(
        self: &Arc<Self>,
        route: &Route,
        code: &str,
    ) -> std::result::Result<Device, AttemptError> {
        let session = self.connect_route(route).await?;
        let result = tokio::time::timeout(STEP_TIMEOUT * 2, self.join_exchange(&session, code))
            .await
            .unwrap_or(Err(AttemptError::Other(Error::Timeout)));
        // The welcome was the last message; close rather than leave it to
        // the handle being dropped, which a stream still open would delay.
        let reason = if result.is_ok() { "" } else { "pairing failed" };
        session.conn.close(close::DONE, reason);
        result
    }

    async fn join_exchange(
        self: &Arc<Self>,
        session: &Session,
        code: &str,
    ) -> std::result::Result<Device, AttemptError> {
        let mut stream = session.conn.open_stream().await?;
        let (pake, msg) = Pake::start(
            Role::Joiner,
            code,
            &self.identity.public_key(),
            &session.peer,
        );
        proto::send(&mut stream.send, &PairStart { msg }).await?;
        let reply: PairReply = proto::recv(&mut stream.recv).await?;
        let keys = pake.finish(&reply.msg)?;
        if !keys.verify(Role::Host, &reply.confirm) {
            return Err(AttemptError::WrongCode);
        }
        proto::send(
            &mut stream.send,
            &PairConfirm {
                confirm: keys.confirmation(Role::Joiner).to_vec(),
            },
        )
        .await?;
        let welcome: PairWelcome = proto::recv(&mut stream.recv).await?;

        let mut group = Group::from_bundle(welcome.group, &self.me)?;
        if !group.is_member(&session.peer_id) {
            return Err(Error::Pairing("the host is not a member of its own group".into()).into());
        }
        group.set_hint(MemberHint {
            id: session.peer_id,
            name: session.hello.name.clone(),
            kind: session.hello.kind,
        });

        // Install the new group. If this device belonged to a different group
        // it leaves that one and tells its former members.
        let farewell = {
            let mut st = self.lock();
            let mut farewell = None;
            if let Some(old) = st.group.as_mut()
                && old.id() != group.id()
            {
                let others: Vec<_> = old.members().filter(|id| *id != self.me).collect();
                let routes: Vec<Vec<Route>> = others
                    .iter()
                    .map(|id| self.routes_to(&st, id))
                    .filter(|routes| !routes.is_empty())
                    .collect();
                let old = st.group.as_mut().expect("checked above");
                if old.remove(&self.identity, &self.me, now_unix_ms()).is_ok() {
                    farewell = Some((routes, old.bundle(false)));
                }
            }
            st.group = Some(group);
            st.known.remove(&session.peer_id);
            st.sync_marks.clear();
            farewell
        };
        self.group_changed();
        if let Some((routes, bundle)) = farewell {
            for routes in routes {
                let inner = self.clone();
                let bundle = bundle.clone();
                tokio::spawn(async move { sync::push_public(&inner, routes, bundle).await });
            }
        }

        proto::send(&mut stream.send, &PairDone {}).await?;
        let _ = stream.send.shutdown().await;
        linger(session.conn.as_ref()).await;

        let device = {
            let st = self.lock();
            self.describe(&st, &session.peer_id)
        };
        info!("paired with {} ({})", device.name, device.id.short());
        Ok(device)
    }
}

/// Host side: a peer opened a stream with `PairStart`.
pub(crate) async fn host(
    inner: Arc<Inner>,
    session: Arc<Session>,
    mut stream: BiStream,
    start: PairStart,
) {
    let code = {
        let mut st = inner.lock();
        let now = now_unix_ms();
        match st.hosting.as_mut() {
            Some(hosting) if now < hosting.expires_at && !hosting.busy => {
                hosting.busy = true;
                Some(hosting.code.clone())
            }
            _ => None,
        }
    };
    let Some(code) = code else {
        let _ = proto::send(
            &mut stream.send,
            &ErrorMsg::new(
                errcode::NOT_PAIRING,
                "this device is not accepting pairing requests",
            ),
        )
        .await;
        let _ = stream.send.shutdown().await;
        linger(session.conn.as_ref()).await;
        return;
    };

    let result = tokio::time::timeout(
        STEP_TIMEOUT * 2,
        host_exchange(&inner, &session, &mut stream, &code, start),
    )
    .await
    .unwrap_or(Err(Error::Timeout));

    match result {
        Ok(device) => {
            inner.lock().hosting = None;
            info!("paired with {} ({})", device.name, device.id.short());
            inner.emit(Event::PairingState(PairingState::Completed { device }));
            inner.group_changed();
            linger(session.conn.as_ref()).await;
        }
        Err(err) => {
            debug!(
                "pairing attempt from {} failed: {err}",
                session.conn.remote()
            );
            let burned = {
                let mut st = inner.lock();
                match st.hosting.as_mut() {
                    Some(hosting) => {
                        hosting.busy = false;
                        hosting.failed += 1;
                        if hosting.failed >= pairing::MAX_ATTEMPTS {
                            st.hosting = None;
                            true
                        } else {
                            false
                        }
                    }
                    None => false,
                }
            };
            if burned {
                inner.emit(Event::PairingState(PairingState::Failed {
                    reason: "too many failed attempts; the code is no longer valid".into(),
                }));
                inner.wake_announcer();
            }
            let _ = proto::send(
                &mut stream.send,
                &ErrorMsg::new(errcode::PAIRING_FAILED, "pairing failed"),
            )
            .await;
            let _ = stream.send.shutdown().await;
            linger(session.conn.as_ref()).await;
        }
    }
}

async fn host_exchange(
    inner: &Arc<Inner>,
    session: &Session,
    stream: &mut BiStream,
    code: &str,
    start: PairStart,
) -> Result<Device> {
    let (pake, msg) = Pake::start(
        Role::Host,
        code,
        &session.peer,
        &inner.identity.public_key(),
    );
    let keys = pake.finish(&start.msg)?;
    proto::send(
        &mut stream.send,
        &PairReply {
            msg,
            confirm: keys.confirmation(Role::Host).to_vec(),
        },
    )
    .await?;
    let confirm: PairConfirm = tokio::time::timeout(STEP_TIMEOUT, proto::recv(&mut stream.recv))
        .await
        .map_err(|_| Error::Timeout)??;
    if !keys.verify(Role::Joiner, &confirm.confirm) {
        return Err(Error::Pairing("the code does not match".into()));
    }

    // The peer knows the code: make it a member.
    let (bundle, device) = {
        let mut st = inner.lock();
        if st.group.is_none() {
            st.group = Some(Group::create(&inner.identity));
        }
        inner.touch_own_hint(&mut st);
        let group = st.group.as_mut().expect("created above");
        group.endorse(&inner.identity, session.peer, now_unix_ms())?;
        group.set_hint(MemberHint {
            id: session.peer_id,
            name: session.hello.name.clone(),
            kind: session.hello.kind,
        });
        let bundle = group.bundle(true);
        st.known.remove(&session.peer_id);
        inner.persist(&st);
        (bundle, inner.describe(&st, &session.peer_id))
    };
    proto::send(&mut stream.send, &PairWelcome { group: bundle }).await?;
    // The joiner's acknowledgement is a courtesy: membership is already
    // recorded and will be synced even if this message gets lost.
    match tokio::time::timeout(STEP_TIMEOUT, proto::recv::<_, PairDone>(&mut stream.recv)).await {
        Ok(Ok(_)) => {}
        _ => debug!(
            "no pairing acknowledgement from {}",
            session.peer_id.short()
        ),
    }
    Ok(device)
}
