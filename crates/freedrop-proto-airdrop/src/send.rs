//! Sending, with owly's sender driver.

use std::io;
use std::net::SocketAddrV6;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use freedrop_core::external::{OutgoingItem, OutgoingOffer, SendOutcome, TransferCtl};
use freedrop_core::{Error, Result};
use owly_airdrop::driver::sender::{Event, Payload, Sender};
use owly_airdrop::proto::sender::{Config, Outcome};
use tokio::sync::mpsc;

use crate::Shared;

/// A sender under the current name.
pub(crate) fn sender(shared: &Shared) -> io::Result<Sender> {
    let mut config = Config::new(shared.sender_name(), shared.service_id.clone());
    config.model_name = if cfg!(windows) { "Windows" } else { "Linux" }.into();
    Sender::new(config)
}

pub(crate) async fn send(
    shared: &Shared,
    addr: SocketAddrV6,
    flags: u32,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let (payload, paths) = payload(offer.items)?;
    // Progress comes in compressed bytes; the node counts plain ones.
    let total = tokio::task::spawn_blocking(move || paths.iter().map(|p| size_of(p)).sum::<u64>())
        .await
        .map_err(|e| Error::InvalidState(e.to_string()))?;
    let sender = sender(shared).map_err(|e| Error::Transport(e.to_string()))?;
    let (events, mut rx) = mpsc::unbounded_channel();
    let cancel = ctl.cancelled();
    ctl.waiting();
    let progress = {
        let ctl = ctl.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    Event::Accepted => ctl.progress(0),
                    Event::Progress(p) if p.total > 0 => {
                        let done = if total == 0 {
                            p.sent
                        } else {
                            (u128::from(p.sent) * u128::from(total) / u128::from(p.total)) as u64
                        };
                        ctl.progress(done);
                    }
                    Event::Progress(_) => {}
                }
            }
        })
    };
    let outcome = tokio::select! {
        outcome = sender.send(addr, &payload, flags, Some(events)) => Some(outcome),
        _ = cancel.cancelled() => None,
    };
    let _ = progress.await;
    match outcome {
        None => Ok(SendOutcome::Cancelled),
        Some(Ok(Outcome::Delivered)) => {
            ctl.progress(total);
            Ok(SendOutcome::Done)
        }
        Some(Ok(Outcome::Declined)) => Ok(SendOutcome::Declined),
        Some(Ok(Outcome::Failed(reason))) => Err(Error::Transport(reason)),
        Some(Err(err)) => Err(Error::Transport(err.to_string())),
    }
}

/// Files and folders go as one archive; links as a URL share. AirDrop
/// takes no plain text and no mix of the two.
fn payload(items: Vec<OutgoingItem>) -> Result<(Payload, Vec<PathBuf>)> {
    let mut paths = Vec::new();
    let mut urls = Vec::new();
    for item in items {
        match item {
            OutgoingItem::File { path, .. } | OutgoingItem::Folder { path, .. } => paths.push(path),
            OutgoingItem::Link(url) => urls.push(url),
            OutgoingItem::Text(_) => {
                return Err(Error::InvalidInput("AirDrop takes no plain text".into()));
            }
        }
    }
    match (paths.is_empty(), urls.is_empty()) {
        (false, true) => Ok((Payload::Files(paths.clone()), paths)),
        (true, false) => Ok((Payload::Urls(urls), Vec::new())),
        (true, true) => Err(Error::InvalidInput("nothing to send".into())),
        (false, false) => Err(Error::InvalidInput(
            "AirDrop sends files and links separately".into(),
        )),
    }
}

/// Bytes under `path`, links not followed.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| size_of(&e.path())).sum())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_shapes() {
        let file = OutgoingItem::File {
            path: "a.txt".into(),
            name: "a.txt".into(),
            size: 1,
            mime: None,
        };
        assert!(matches!(
            payload(vec![file.clone()]),
            Ok((Payload::Files(_), _))
        ));
        assert!(matches!(
            payload(vec![OutgoingItem::Link("https://x".into())]),
            Ok((Payload::Urls(_), _))
        ));
        assert!(payload(vec![OutgoingItem::Text("hi".into())]).is_err());
        assert!(payload(vec![file, OutgoingItem::Link("https://x".into())]).is_err());
        assert!(payload(Vec::new()).is_err());
    }
}
