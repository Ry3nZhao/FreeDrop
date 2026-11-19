//! Keeping the "my devices" group consistent between members.
//!
//! Group statements are self-authenticating (see [`crate::group`]), so a sync
//! is a plain two-message exchange: the initiator sends its replica, the
//! responder merges it and answers with the result.

use std::sync::Arc;

use tokio::io::AsyncWriteExt;
use tracing::debug;

use super::session::linger;
use super::{Inner, Route, Session};
use crate::backend::BiStream;
use crate::group::GroupBundle;
use crate::id::DeviceId;
use crate::proto::{self, ErrorMsg, GroupSync, GroupSyncReply, close, errcode};
use crate::util::now_unix_ms;
use crate::{Error, Result};

/// Initiate a sync with a member that is currently visible.
pub(crate) async fn sync_with(inner: &Arc<Inner>, peer: DeviceId) -> Result<()> {
    let bundle = {
        let st = inner.lock();
        match &st.group {
            Some(group) if group.is_member(&peer) => group.bundle(true),
            _ => return Ok(()),
        }
    };
    let session = inner.connect_device(&peer).await?;
    let result = exchange(inner, &session, bundle).await;
    session.conn.close(close::DONE, "");
    result
}

async fn exchange(inner: &Arc<Inner>, session: &Session, bundle: GroupBundle) -> Result<()> {
    let mut stream = session.conn.open_stream().await?;
    proto::send(&mut stream.send, &GroupSync { group: bundle }).await?;
    let reply: GroupSyncReply = proto::recv(&mut stream.recv).await?;
    let changed = {
        let mut st = inner.lock();
        let Some(group) = st.group.as_mut() else {
            return Ok(());
        };
        let changed = group.merge(&reply.group, &inner.me, Some(&session.peer_id))?;
        inner.mark_synced(&mut st, &session.peer_id);
        changed
    };
    debug!(
        "synced group with {} (changed: {changed}, peer sees us as member: {})",
        session.peer_id.short(),
        reply.member
    );
    if changed {
        inner.group_changed();
    }
    Ok(())
}

/// Answer a sync request.
pub(crate) async fn respond(
    inner: Arc<Inner>,
    session: Arc<Session>,
    mut stream: BiStream,
    request: GroupSync,
) {
    let reply = {
        let mut st = inner.lock();
        match st.group.as_mut() {
            Some(group) if group.id() == request.group.founder.group_id() => {
                match group.merge(&request.group, &inner.me, Some(&session.peer_id)) {
                    Ok(changed) => {
                        let member = group.is_member(&session.peer_id);
                        // Devices that never belonged to the group learn nothing.
                        let reply =
                            group
                                .was_ever_member(&session.peer_id)
                                .then(|| GroupSyncReply {
                                    member,
                                    group: group.bundle(member),
                                });
                        if member {
                            inner.mark_synced(&mut st, &session.peer_id);
                        }
                        Ok((reply, changed))
                    }
                    Err(err) => Err(err),
                }
            }
            _ => Ok((None, false)),
        }
    };
    let changed = match reply {
        Ok((Some(reply), changed)) => {
            let _ = proto::send(&mut stream.send, &reply).await;
            changed
        }
        Ok((None, changed)) => {
            let _ = proto::send(
                &mut stream.send,
                &ErrorMsg::new(errcode::UNKNOWN_GROUP, "not a member of that group"),
            )
            .await;
            changed
        }
        Err(err) => {
            debug!(
                "rejecting group sync from {}: {err}",
                session.peer_id.short()
            );
            let _ = proto::send(
                &mut stream.send,
                &ErrorMsg::new(errcode::BAD_REQUEST, "invalid group state"),
            )
            .await;
            false
        }
    };
    let _ = stream.send.shutdown().await;
    if changed {
        inner.group_changed();
    }
    linger(session.conn.as_ref()).await;
}

/// Deliver public group statements to a device without expecting it to be a
/// member afterwards (used to tell a device that it was removed, and to tell
/// former fellow members that this device left).
pub(crate) async fn push_public(inner: &Arc<Inner>, routes: Vec<Route>, bundle: GroupBundle) {
    for route in routes {
        let attempt = async {
            let session = inner.connect_route(&route).await?;
            let mut stream = session.conn.open_stream().await?;
            proto::send(
                &mut stream.send,
                &GroupSync {
                    group: bundle.clone(),
                },
            )
            .await?;
            // The answer carries nothing we need; reading it makes sure the
            // peer processed the request before we close.
            let _ = proto::read_frame(&mut stream.recv).await;
            session.conn.close(close::DONE, "");
            Ok::<(), Error>(())
        };
        match attempt.await {
            Ok(()) => return,
            Err(err) => debug!("could not deliver group update: {err}"),
        }
    }
}

/// Remove a device from the group; removing the local device leaves it.
pub(crate) async fn remove_device(inner: &Arc<Inner>, device: DeviceId) -> Result<()> {
    let leaving = device == inner.me;
    let (notify, bundle) = {
        let mut st = inner.lock();
        let Some(group) = st.group.as_ref() else {
            return Err(Error::InvalidState(
                "this device has no paired devices".into(),
            ));
        };
        if !group.is_member(&device) {
            return Err(Error::DeviceNotFound(device.to_string()));
        }
        // Collect routes before the change: afterwards a removed device's
        // private announcements no longer resolve.
        let targets: Vec<DeviceId> = if leaving {
            group.members().filter(|id| *id != inner.me).collect()
        } else {
            vec![device]
        };
        let notify: Vec<Vec<Route>> = targets
            .iter()
            .map(|id| inner.routes_to(&st, id))
            .filter(|routes| !routes.is_empty())
            .collect();
        let group = st.group.as_mut().expect("checked above");
        group.remove(&inner.identity, &device, now_unix_ms())?;
        let bundle = group.bundle(false);
        if leaving {
            st.group = None;
            st.sync_marks.clear();
        }
        (notify, bundle)
    };
    inner.group_changed();
    for routes in notify {
        let inner = inner.clone();
        let bundle = bundle.clone();
        tokio::spawn(async move { push_public(&inner, routes, bundle).await });
    }
    Ok(())
}
