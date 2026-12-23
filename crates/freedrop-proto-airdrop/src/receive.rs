//! Receiving: TLS connections from AirDrop senders, each running owly's
//! sans-IO [`Connection`], with the `/Ask` put to the node and the upload
//! written through its [`IncomingSink`].

use std::collections::HashMap;
use std::future::Future;
use std::io;
use std::net::{Ipv6Addr, SocketAddrV6};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freedrop_core::external::{
    ExternalIncoming, ExternalPeer, IncomingSink, PeerAuth, PeerCaps, ProtocolId,
};
use freedrop_core::{ItemKind, Thumbnail, TransferItem};
use owly_airdrop::driver::tls::{self, Identity};
use owly_airdrop::proto::http;
use owly_airdrop::proto::messages::{AskRequest, Offer};
use owly_airdrop::proto::receiver::{Answer, Config, Connection, Event};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::{Shared, clean_name, kind_of};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// A connection with no traffic and no prompt up for this long is closed.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Connections served at once, and from one address.
const MAX_CONNECTIONS: usize = 16;
const MAX_PER_PEER: usize = 4;

type Asking = Pin<Box<dyn Future<Output = Option<Box<dyn IncomingSink>>> + Send>>;

/// Listen on `addr` until `stop`; returns the bound address.
pub(crate) async fn start(
    shared: Arc<Shared>,
    addr: SocketAddrV6,
    identity: &Identity,
    name: String,
    stop: CancellationToken,
) -> io::Result<SocketAddrV6> {
    let listener = TcpListener::bind(addr).await?;
    let bound = match listener.local_addr()? {
        std::net::SocketAddr::V6(bound) => bound,
        std::net::SocketAddr::V4(_) => return Err(io::Error::other("not IPv6")),
    };
    let acceptor = TlsAcceptor::from(tls::server_config(identity)?);
    let mut config = Config::new(name);
    config.model_name = model_name().into();
    let config = Arc::new(config);
    let counts: Arc<Mutex<HashMap<Ipv6Addr, usize>>> = Arc::default();
    tokio::spawn(async move {
        loop {
            let (stream, peer) = tokio::select! {
                _ = stop.cancelled() => break,
                accepted = listener.accept() => match accepted {
                    Ok(accepted) => accepted,
                    Err(_) => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    }
                },
            };
            let std::net::SocketAddr::V6(peer) = peer else {
                continue;
            };
            let Some(slot) = Slot::take(&counts, *peer.ip()) else {
                debug!(%peer, "too many AirDrop connections, refused");
                continue;
            };
            let task = Task {
                shared: shared.clone(),
                acceptor: acceptor.clone(),
                config: config.clone(),
                peer,
                stop: stop.clone(),
            };
            tokio::spawn(async move {
                let _slot = slot;
                if let Err(err) = task.run(stream).await {
                    debug!(%peer, "AirDrop connection ended: {err}");
                }
            });
        }
    });
    Ok(bound)
}

/// The model name shown to Apple devices.
fn model_name() -> &'static str {
    if cfg!(windows) { "Windows" } else { "Linux" }
}

/// A connection's place in the limits, given back on drop.
struct Slot {
    counts: Arc<Mutex<HashMap<Ipv6Addr, usize>>>,
    peer: Ipv6Addr,
}

impl Slot {
    fn take(counts: &Arc<Mutex<HashMap<Ipv6Addr, usize>>>, peer: Ipv6Addr) -> Option<Slot> {
        let mut map = counts.lock().unwrap();
        let total: usize = map.values().sum();
        let mine = map.get(&peer).copied().unwrap_or(0);
        if total >= MAX_CONNECTIONS || mine >= MAX_PER_PEER {
            return None;
        }
        *map.entry(peer).or_default() += 1;
        Some(Slot {
            counts: counts.clone(),
            peer,
        })
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut map = self.counts.lock().unwrap();
        if let Some(n) = map.get_mut(&self.peer) {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.peer);
            }
        }
    }
}

struct Task {
    shared: Arc<Shared>,
    acceptor: TlsAcceptor,
    config: Arc<Config>,
    peer: SocketAddrV6,
    stop: CancellationToken,
}

/// What one connection is doing with the node.
#[derive(Default)]
struct Transfer {
    /// The sender as reported to the node, removed again at the end.
    key: Option<String>,
    asking: Option<Asking>,
    sink: Option<Box<dyn IncomingSink>>,
    cancel: Option<CancellationToken>,
    writer: Option<Box<dyn AsyncWrite + Send + Unpin>>,
}

impl Task {
    async fn run(self, stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let tls = timeout(HANDSHAKE_TIMEOUT, self.acceptor.accept(stream))
            .await
            .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
        let mut transfer = Transfer::default();
        let result = self.serve(tls, &mut transfer).await;
        transfer.writer = None;
        transfer.asking = None;
        if let Some(sink) = transfer.sink.take() {
            let reason = match &result {
                Err(err) => format!("the connection failed: {err}"),
                Ok(()) => "the sender closed the connection".into(),
            };
            sink.fail(&reason).await;
        }
        if let (Some(key), Some(host)) = (transfer.key, self.shared.host()) {
            host.peer_lost(ProtocolId::AirDrop, &key);
        }
        result
    }

    async fn serve(&self, mut tls: TlsStream<TcpStream>, t: &mut Transfer) -> io::Result<()> {
        let mut conn = Connection::new(self.config.clone());
        let mut buf = vec![0; 64 << 10];
        let mut timer: Option<Instant> = None;
        let mut idle = Instant::now() + IDLE_TIMEOUT;
        let mut eof = false;
        loop {
            while let Some(event) = conn.poll() {
                match event {
                    Event::Transmit(bytes) => {
                        tls.write_all(&bytes).await?;
                        tls.flush().await?;
                    }
                    Event::SetTimer(after) => timer = after.map(|d| Instant::now() + d),
                    Event::Discovered(_) => {}
                    Event::Ask(ask) => t.asking = self.ask(ask, t),
                    Event::AskWithdrawn => t.asking = None,
                    Event::Urls(urls) => {
                        if let Some(mut sink) = t.sink.take() {
                            let mut result = Ok(());
                            for url in urls {
                                if result.is_ok() {
                                    result = sink.link(url).await;
                                }
                            }
                            match result {
                                Ok(()) => sink.finish().await.map_err(other)?,
                                Err(err) => sink.fail(&err.to_string()).await,
                            }
                        }
                    }
                    // Folders come with their files; empty ones are skipped.
                    Event::UploadStarted | Event::CreateDir(_) => {}
                    Event::CreateFile(path) => {
                        let sink = t
                            .sink
                            .as_mut()
                            .ok_or_else(|| other("upload without a request"))?;
                        match sink.file(path.components(), None).await {
                            Ok(writer) => t.writer = Some(writer),
                            Err(err) => return refuse(&mut tls, err.to_string()).await,
                        }
                    }
                    Event::Data(data) => {
                        let writer = t
                            .writer
                            .as_mut()
                            .ok_or_else(|| other("data outside a file"))?;
                        if let Err(err) = writer.write_all(&data).await {
                            return refuse(&mut tls, err.to_string()).await;
                        }
                    }
                    Event::EndFile => {
                        if let Some(mut writer) = t.writer.take()
                            && let Err(err) = writer.shutdown().await
                        {
                            return refuse(&mut tls, err.to_string()).await;
                        }
                    }
                    Event::UploadComplete => {
                        let result = match t.sink.take() {
                            Some(sink) => sink.finish().await.map_err(|e| e.to_string()),
                            None => Err("upload without a request".into()),
                        };
                        conn.finish_upload(result);
                    }
                    Event::UploadFailed(reason) => {
                        t.writer = None;
                        if let Some(sink) = t.sink.take() {
                            sink.fail(&reason).await;
                        }
                    }
                    Event::Close => {
                        let _ = tls.shutdown().await;
                        return Ok(());
                    }
                }
            }
            let cancel = t.cancel.clone().unwrap_or_default();
            tokio::select! {
                read = tls.read(&mut buf), if !eof => match read? {
                    0 => {
                        eof = true;
                        conn.receive_eof();
                    }
                    n => {
                        idle = Instant::now() + IDLE_TIMEOUT;
                        conn.receive(&buf[..n]);
                    }
                },
                () = sleep_until(timer.unwrap_or(idle)), if timer.is_some() => {
                    timer = None;
                    t.asking = None;
                    conn.timeout();
                }
                () = sleep_until(idle), if t.asking.is_none() && timer.is_none() => {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                sink = async { t.asking.as_mut().unwrap().await }, if t.asking.is_some() => {
                    t.asking = None;
                    match sink {
                        Some(sink) => {
                            t.cancel = Some(sink.cancelled());
                            t.sink = Some(sink);
                            conn.answer(Answer::Accept);
                        }
                        None => conn.answer(Answer::Decline),
                    }
                    idle = Instant::now() + IDLE_TIMEOUT;
                }
                () = cancel.cancelled(), if t.cancel.is_some() => {
                    return refuse(&mut tls, "cancelled by the user".into()).await;
                }
                () = self.stop.cancelled() => {
                    return refuse(&mut tls, "no longer receiving".into()).await;
                }
            }
        }
    }

    /// Report the sender and put its `/Ask` to the node.
    fn ask(&self, ask: AskRequest, t: &mut Transfer) -> Option<Asking> {
        let host = self.shared.host()?.clone();
        // Self-reported, as everything in "Everyone" mode: the ID is only
        // good for telling two prompts apart.
        let key = if ask.sender_id.is_empty() {
            format!("sender:{}", self.peer.ip())
        } else {
            format!("sender:{}", ask.sender_id)
        };
        let peer = ExternalPeer {
            protocol: ProtocolId::AirDrop,
            key: key.clone(),
            name: clean_name(&ask.sender_computer_name),
            kind: kind_of(&ask.sender_model_name),
            model: (!ask.sender_model_name.is_empty()).then(|| clean_name(&ask.sender_model_name)),
            caps: PeerCaps::default(),
            auth: PeerAuth::None,
        };
        host.peer_found(peer);
        t.key = Some(key.clone());
        let request = incoming(key, &ask);
        Some(Box::pin(async move { host.incoming(request).await }))
    }
}

/// The node's view of an `/Ask`.
fn incoming(key: String, ask: &AskRequest) -> ExternalIncoming {
    let (items, text_preview) = match &ask.offer {
        Offer::Files(files) => {
            // Without every size the total is unknown; 0 means "unknown".
            let sized = files.iter().all(|f| f.size.is_some());
            let items = files
                .iter()
                .map(|f| TransferItem {
                    name: f.name.clone(),
                    size: if sized { f.size.unwrap_or(0) } else { 0 },
                    kind: if f.is_directory {
                        ItemKind::Folder
                    } else {
                        ItemKind::File
                    },
                    file_count: 1,
                })
                .collect();
            (items, None)
        }
        Offer::Urls(urls) => {
            let items = urls
                .iter()
                .map(|url| TransferItem {
                    name: url.chars().take(200).collect(),
                    size: url.len() as u64,
                    kind: ItemKind::Text,
                    file_count: 1,
                })
                .collect();
            (items, Some(urls.join("\n")))
        }
    };
    ExternalIncoming {
        protocol: ProtocolId::AirDrop,
        key,
        items,
        text_preview,
        thumbnail: ask.file_icon.as_deref().and_then(thumbnail),
        auth: PeerAuth::None,
        verification_code: None,
        identity_changed: false,
    }
}

/// The file icon, if it is a format the node shows.
fn thumbnail(data: &[u8]) -> Option<Thumbnail> {
    let mime = if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else {
        return None;
    };
    Some(Thumbnail {
        mime: mime.into(),
        data: data.to_vec(),
    })
}

/// Answer 500 and close: the sender learns the transfer failed.
async fn refuse(tls: &mut TlsStream<TcpStream>, reason: String) -> io::Result<()> {
    let _ = tls
        .write_all(&http::response(500, &[("Connection", "close")], b""))
        .await;
    let _ = tls.flush().await;
    let _ = tls.shutdown().await;
    Err(io::Error::other(reason))
}

fn other(err: impl ToString) -> io::Error {
    io::Error::other(err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_jpeg_and_png_icons() {
        assert_eq!(
            thumbnail(&[0xFF, 0xD8, 0xFF, 0xE0]).unwrap().mime,
            "image/jpeg"
        );
        assert_eq!(
            thumbnail(b"\x89PNG\r\n\x1a\nrest").unwrap().mime,
            "image/png"
        );
        assert!(thumbnail(b"\0\0\0\x0cjP  ").is_none());
    }
}
