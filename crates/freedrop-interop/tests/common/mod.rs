//! Helpers shared by the adapter tests.

#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use freedrop_interop::host::{HostEvent, Received, SimpleCtl};
use freedrop_interop::{ExternalIncoming, ExternalPeer, OutgoingItem, OutgoingOffer};
use tokio::sync::mpsc;

pub fn offer(items: Vec<OutgoingItem>) -> OutgoingOffer {
    OutgoingOffer {
        items,
        thumbnail: None,
    }
}

pub fn file(path: &std::path::Path) -> OutgoingItem {
    OutgoingItem::File {
        path: path.to_path_buf(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
        size: std::fs::metadata(path).unwrap().len(),
        mime: None,
    }
}

pub fn folder(path: &std::path::Path) -> OutgoingItem {
    OutgoingItem::Folder {
        path: path.to_path_buf(),
        name: path.file_name().unwrap().to_string_lossy().into_owned(),
    }
}

pub fn ctl() -> Arc<SimpleCtl> {
    Arc::new(SimpleCtl::default())
}

async fn next(events: &mut mpsc::UnboundedReceiver<HostEvent>) -> HostEvent {
    tokio::time::timeout(Duration::from_secs(20), events.recv())
        .await
        .expect("event in time")
        .expect("channel open")
}

/// The next incoming request, answered with `accept`. Discovery events on
/// the way are collected into `found`.
pub async fn answer(
    events: &mut mpsc::UnboundedReceiver<HostEvent>,
    accept: bool,
    found: &mut Vec<ExternalPeer>,
) -> ExternalIncoming {
    loop {
        match next(events).await {
            HostEvent::Incoming { request, reply } => {
                let _ = reply.send(accept);
                return request;
            }
            HostEvent::PeerFound(peer) => found.push(peer),
            _ => {}
        }
    }
}

/// How the next accepted transfer ended.
pub async fn outcome(events: &mut mpsc::UnboundedReceiver<HostEvent>) -> Result<Received, String> {
    loop {
        match next(events).await {
            HostEvent::Received(received) => return Ok(received),
            HostEvent::Failed { reason } => return Err(reason),
            HostEvent::Incoming { .. } => panic!("unexpected second offer"),
            _ => {}
        }
    }
}

/// Nothing but discovery and state events arrive for a while.
pub async fn quiet(events: &mut mpsc::UnboundedReceiver<HostEvent>) {
    let deadline = tokio::time::Instant::now() + Duration::from_millis(300);
    while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.recv()).await {
        assert!(
            matches!(
                event,
                HostEvent::PeerFound(_) | HostEvent::PeerLost { .. } | HostEvent::State { .. }
            ),
            "unexpected {event:?}"
        );
    }
}
