//! One MTA transfer in either direction, after the Bluetooth exchange.
//!
//! * Sending: we own the Wi-Fi Direct group and run the HTTPS server
//!   (`/websocket` and `/download`), as CatShare's `P2pSenderService` does.
//! * Receiving: we join the sender's group, connect to its WebSocket, ask the
//!   user, then download the ZIP, as CatShare's `P2pReceiverService` does.
//!
//! The sender's certificate cannot be checked (it is made up for every
//! transfer); the receiver pins the one it saw on the WebSocket for the
//! download, so both come from the same server.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::{SinkExt, StreamExt, TryStreamExt};
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, BodyStream, Empty, Full, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_rustls::{TlsAcceptor, TlsConnector};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;
use tokio_util::io::{ReaderStream, StreamReader};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::wire::{self, P2pInfo, SendRequest, WsMessage};
use super::zip::{ZipReader, ZipWriter};
use super::{Group, PeerEntry, Shared};
use crate::localsend::tls::{Identity, PinResult};
use crate::{
    Error, ExternalIncoming, ExternalPeer, IncomingSink, ItemKind, OutgoingOffer, PeerAuth,
    ProtocolId, Result, SendOutcome, TransferCtl, TransferItem, components, expand, is_web_link,
    mime_for, text_item,
};
use freedrop_core::model::Thumbnail;

/// Waiting for the receiver to join the group and open the WebSocket.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// Each step of the WebSocket handshake.
const STEP_TIMEOUT: Duration = Duration::from_secs(10);
/// Waiting for the final status after the last byte.
const STATUS_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_FILES: usize = 10_000;
const MAX_THUMBNAIL: usize = 64 * 1024;
/// The status messages CatShare sends use this id.
const STATUS_ID: i64 = 99;

type Body = BoxBody<Bytes, std::io::Error>;

fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never: Infallible| match never {})
        .boxed()
}

fn reply(status: StatusCode, text: &'static str) -> Response<Body> {
    let mut response = Response::new(full(text));
    *response.status_mut() = status;
    response
}

fn ws_error(err: impl std::fmt::Display) -> Error {
    Error::Protocol(format!("WebSocket: {err}"))
}

async fn send_ws<S>(ws: &mut WebSocketStream<S>, message: &WsMessage) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    ws.send(Message::text(message.text()))
        .await
        .map_err(ws_error)
}

/// The next protocol message; `None` when the peer closed.
async fn next_ws<S>(ws: &mut WebSocketStream<S>) -> Result<Option<WsMessage>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    loop {
        match ws.next().await {
            None | Some(Ok(Message::Close(_))) => return Ok(None),
            Some(Ok(Message::Text(text))) => {
                return WsMessage::parse(text.as_str())
                    .map(Some)
                    .ok_or_else(|| Error::Protocol("unreadable WebSocket message".into()));
            }
            Some(Ok(Message::Binary(_))) => {
                return Err(Error::Protocol("binary WebSocket message".into()));
            }
            Some(Ok(_)) => {}
            Some(Err(err)) => return Err(ws_error(err)),
        }
    }
}

// ================================================================= sending

/// What the server tells the sending side.
#[derive(Debug)]
enum Served {
    Connected,
    Requested,
    DownloadStarted,
    DownloadDone,
    DownloadFailed(String),
    Status(i64, String),
    Closed,
}

/// One file or text going into the ZIP.
enum Part {
    File {
        name: String,
        path: std::path::PathBuf,
        size: u64,
    },
    Bytes {
        name: String,
        data: Vec<u8>,
    },
}

impl Part {
    fn size(&self) -> u64 {
        match self {
            Part::File { size, .. } => *size,
            Part::Bytes { data, .. } => data.len() as u64,
        }
    }
}

struct Outgoing {
    task_id: String,
    request: SendRequest,
    parts: Vec<Part>,
    events: mpsc::UnboundedSender<Served>,
    sent: Arc<AtomicU64>,
    done: CancellationToken,
}

/// Send `offer` to the phone behind `peer`.
pub(crate) async fn send(
    shared: &Arc<Shared>,
    peer: &PeerEntry,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let (files, texts) = expand(&offer, MAX_FILES)?;
    let mut parts: Vec<Part> = files
        .into_iter()
        .map(|f| Part::File {
            // Phones keep only the file name.
            name: f.base_name().to_owned(),
            path: f.path,
            size: f.size,
        })
        .collect();
    let text_only = parts.is_empty() && texts.len() == 1;
    let shared_text = text_only.then(|| texts[0].clone());
    if text_only {
        // CatShare's convention: the text itself, and as a file for phones
        // that only take files.
        parts.push(Part::Bytes {
            name: "sharedText.txt".into(),
            data: texts[0].clone().into_bytes(),
        });
    } else {
        for (i, text) in texts.iter().enumerate() {
            parts.push(Part::Bytes {
                name: if texts.len() == 1 {
                    "Text.txt".into()
                } else {
                    format!("Text {}.txt", i + 1)
                },
                data: text.clone().into_bytes(),
            });
        }
    }
    let total: u64 = parts.iter().map(Part::size).sum();
    let first = match &parts[0] {
        Part::File { name, .. } | Part::Bytes { name, .. } => name.clone(),
    };
    let task_id = (100_000 + u32::from_be_bytes(crate::random_bytes::<4>()) % 900_000).to_string();
    let request = SendRequest {
        task_id: task_id.clone(),
        sender_id: shared.sender_id.clone(),
        sender_name: shared.visibility.lock().unwrap().name.clone(),
        mime_type: if parts.len() == 1 {
            mime_for(&first).to_owned()
        } else {
            "*/*".into()
        },
        file_name: first,
        file_count: parts.len() as u64,
        total_size: total,
        text: shared_text,
        thumbnail: None,
    };

    let cancel = ctl.cancelled();
    let group = tokio::select! {
        g = shared.radio.open_group(peer.advert.supports_5ghz) => g?,
        _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
    };
    let listener = tokio::net::TcpListener::bind(SocketAddr::new(group.owner, 0)).await?;
    let port = listener.local_addr()?.port();
    let identity = Identity::generate()?;
    let (events, mut served) = mpsc::unbounded_channel();
    let sent = Arc::new(AtomicU64::new(0));
    let done = CancellationToken::new();
    let outgoing = Arc::new(Outgoing {
        task_id: task_id.clone(),
        request,
        parts,
        events,
        sent: sent.clone(),
        done: done.clone(),
    });
    let server = tokio::spawn(serve(listener, identity, outgoing));
    let result = run_send(shared, peer, &group, port, &mut served, &sent, total, ctl).await;
    done.cancel();
    server.abort();
    drop(group);
    result
}

#[allow(clippy::too_many_arguments)]
async fn run_send(
    shared: &Arc<Shared>,
    peer: &PeerEntry,
    group: &Group,
    port: u16,
    served: &mut mpsc::UnboundedReceiver<Served>,
    sent: &AtomicU64,
    total: u64,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let cancel = ctl.cancelled();
    // Tell the phone where to find us, over Bluetooth.
    let (ssid, psk, mac) = (group.ssid.clone(), group.psk.clone(), group.mac.clone());
    let sender_id = shared.sender_id.clone();
    let write = Box::new(move |status: &[u8]| -> Result<Vec<u8>> {
        let info: wire::DeviceInfo = serde_json::from_slice(status)
            .map_err(|_| Error::Protocol("unreadable device info".into()))?;
        let p2p = match info.key {
            Some(key) => {
                let ours = wire::EphemeralKey::generate()?;
                let public = ours.public().to_owned();
                let cipher = ours.agree(&key)?;
                P2pInfo {
                    id: Some(sender_id),
                    ssid: cipher.encrypt(&ssid),
                    psk: cipher.encrypt(&psk),
                    mac: cipher.encrypt(&mac),
                    port,
                    key: Some(public),
                    cat_share: None,
                }
            }
            None => P2pInfo {
                id: Some(sender_id),
                ssid,
                psk,
                mac,
                port,
                key: None,
                cat_share: None,
            },
        };
        Ok(serde_json::to_vec(&p2p).expect("serializable"))
    });
    tokio::select! {
        r = shared.radio.exchange(&peer.handle, write) => r?,
        _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
    }
    ctl.waiting();

    let mut downloading = false;
    let mut downloaded = false;
    let mut deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    let mut ticker = tokio::time::interval(Duration::from_millis(250));
    loop {
        let event = tokio::select! {
            e = served.recv() => e,
            _ = tokio::time::sleep_until(deadline) => {
                return Err(Error::Protocol(if downloaded {
                    "the receiver did not confirm".into()
                } else {
                    "the receiver did not answer in time".into()
                }));
            }
            _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
            _ = ticker.tick(), if downloading => {
                ctl.progress(sent.load(Ordering::Relaxed));
                continue;
            }
        };
        let Some(event) = event else {
            return Err(Error::Protocol("the server stopped".into()));
        };
        debug!("MTA send: {event:?}");
        match event {
            Served::Connected => deadline = tokio::time::Instant::now() + STEP_TIMEOUT,
            // The phone now asks its user.
            Served::Requested => {
                deadline = tokio::time::Instant::now() + shared.config.offer_timeout
            }
            Served::DownloadStarted => {
                downloading = true;
                deadline = tokio::time::Instant::now() + Duration::from_secs(24 * 3600);
            }
            Served::DownloadDone => {
                downloading = false;
                downloaded = true;
                ctl.progress(total);
                deadline = tokio::time::Instant::now() + STATUS_TIMEOUT;
            }
            Served::DownloadFailed(reason) => return Err(Error::Protocol(reason)),
            Served::Status(wire::STATUS_OK, _) => {
                ctl.progress(total);
                return Ok(SendOutcome::Done);
            }
            Served::Status(wire::STATUS_REFUSED, _) if !downloaded => {
                return Ok(SendOutcome::Declined);
            }
            Served::Status(kind, reason) => {
                return Err(Error::Protocol(format!(
                    "the receiver stopped the transfer ({kind}: {reason})"
                )));
            }
            Served::Closed if downloaded => {
                // Everything arrived; some phones close without a status.
                warn!("MTA send: no final status from the receiver");
                return Ok(SendOutcome::Done);
            }
            Served::Closed => return Err(Error::Protocol("the receiver went away".into())),
        }
    }
}

async fn serve(listener: tokio::net::TcpListener, identity: Identity, outgoing: Arc<Outgoing>) {
    let config = match identity.server_config() {
        Ok(config) => config,
        Err(err) => {
            let _ = outgoing
                .events
                .send(Served::DownloadFailed(err.to_string()));
            return;
        }
    };
    let acceptor = TlsAcceptor::from(config);
    loop {
        let (tcp, remote) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(a) => a,
                Err(_) => continue,
            },
            _ = outgoing.done.cancelled() => return,
        };
        let acceptor = acceptor.clone();
        let outgoing = outgoing.clone();
        tokio::spawn(async move {
            let Ok(tls) = acceptor.accept(tcp).await else {
                debug!("MTA: TLS handshake with {remote} failed");
                return;
            };
            let service = hyper::service::service_fn(move |req| {
                let outgoing = outgoing.clone();
                async move { Ok::<_, Infallible>(route(req, outgoing).await) }
            });
            let _ = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(tls), service)
                .with_upgrades()
                .await;
        });
    }
}

async fn route(req: Request<Incoming>, outgoing: Arc<Outgoing>) -> Response<Body> {
    match req.uri().path() {
        "/websocket" => upgrade(req, outgoing),
        "/download" => {
            let wanted = req
                .uri()
                .query()
                .unwrap_or_default()
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .any(|(k, v)| k == "taskId" && v == outgoing.task_id);
            if !wanted {
                return reply(StatusCode::NOT_FOUND, "Task ID not found");
            }
            download(outgoing)
        }
        _ => reply(StatusCode::NOT_FOUND, "not found"),
    }
}

fn upgrade(req: Request<Incoming>, outgoing: Arc<Outgoing>) -> Response<Body> {
    let Some(key) = req.headers().get("sec-websocket-key").cloned() else {
        return reply(StatusCode::BAD_REQUEST, "not a WebSocket request");
    };
    let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
    tokio::spawn(async move {
        let Ok(upgraded) = hyper::upgrade::on(req).await else {
            return;
        };
        let ws = WebSocketStream::from_raw_socket(TokioIo::new(upgraded), Role::Server, None).await;
        let _ = outgoing.events.send(Served::Connected);
        if let Err(err) = talk(ws, &outgoing).await {
            debug!("MTA send: WebSocket ended: {err}");
        }
        let _ = outgoing.events.send(Served::Closed);
    });
    let mut response = Response::new(Empty::new().map_err(|never| match never {}).boxed());
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert("upgrade", "websocket".parse().unwrap());
    headers.insert("connection", "Upgrade".parse().unwrap());
    headers.insert("sec-websocket-accept", accept.parse().unwrap());
    response
}

/// The sender's side of the WebSocket conversation.
async fn talk<S>(mut ws: WebSocketStream<S>, outgoing: &Outgoing) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    send_ws(&mut ws, &wire::version_negotiation(0)).await?;
    let mut requested = false;
    loop {
        let message = tokio::select! {
            m = next_ws(&mut ws) => m?,
            _ = outgoing.done.cancelled() => {
                let _ = ws.close(None).await;
                return Ok(());
            }
        };
        let Some(message) = message else {
            return Ok(());
        };
        if message.is_ack("versionNegotiation") && !requested {
            requested = true;
            send_ws(&mut ws, &outgoing.request.message(1)).await?;
            let _ = outgoing.events.send(Served::Requested);
        } else if message.is_action("status") {
            send_ws(&mut ws, &message.ack(None)).await?;
            let _ = outgoing.events.send(Served::Status(
                message.number("type").unwrap_or(0),
                message.field("reason").unwrap_or_default(),
            ));
        } else if message.kind == "action" {
            send_ws(&mut ws, &message.ack(None)).await?;
        }
    }
}

fn download(outgoing: Arc<Outgoing>) -> Response<Body> {
    let _ = outgoing.events.send(Served::DownloadStarted);
    let (writer, reader) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let mut zip = ZipWriter::new(writer);
        let sent = outgoing.sent.clone();
        let mut before = 0u64;
        for (i, part) in outgoing.parts.iter().enumerate() {
            let base = before;
            let mut progress = |n: u64| sent.store(base + n, Ordering::Relaxed);
            let result = match part {
                Part::File { name, path, size } => match tokio::fs::File::open(path).await {
                    Ok(mut file) => {
                        zip.entry(&format!("{i}/{name}"), *size, &mut file, &mut progress)
                            .await
                    }
                    Err(err) => Err(err.into()),
                },
                Part::Bytes { name, data } => {
                    let mut src = &data[..];
                    zip.entry(
                        &format!("{i}/{name}"),
                        data.len() as u64,
                        &mut src,
                        &mut progress,
                    )
                    .await
                }
            };
            if let Err(err) = result {
                let _ = outgoing
                    .events
                    .send(Served::DownloadFailed(err.to_string()));
                return;
            }
            before += part.size();
        }
        match zip.finish().await {
            Ok(_) => {
                let _ = outgoing.events.send(Served::DownloadDone);
            }
            Err(err) => {
                let _ = outgoing
                    .events
                    .send(Served::DownloadFailed(err.to_string()));
            }
        }
    });
    let body = StreamBody::new(ReaderStream::new(reader).map_ok(Frame::data));
    let mut response = Response::new(BodyExt::boxed(body));
    response
        .headers_mut()
        .insert("content-type", "application/zip".parse().unwrap());
    response
}

// =============================================================== receiving

/// Fetch from the sender over a fresh connection pinned to `fingerprint`.
async fn get(addr: SocketAddr, fingerprint: &str, path: &str) -> Result<Response<Incoming>> {
    let identity = Identity::generate()?;
    let (config, pin) = identity.client_config(Some(fingerprint))?;
    let tls = connect_tls(addr, config, &pin).await?;
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .map_err(|e| Error::Protocol(e.to_string()))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let request = Request::get(path)
        .header("host", addr.to_string())
        .body(Empty::<Bytes>::new())
        .map_err(|e| Error::Protocol(e.to_string()))?;
    let response = sender
        .send_request(request)
        .await
        .map_err(|e| Error::Protocol(e.to_string()))?;
    if !response.status().is_success() {
        return Err(Error::Protocol(format!(
            "{path}: HTTP {}",
            response.status()
        )));
    }
    Ok(response)
}

async fn connect_tls(
    addr: SocketAddr,
    config: Arc<rustls::ClientConfig>,
    pin: &PinResult,
) -> Result<tokio_rustls::client::TlsStream<tokio::net::TcpStream>> {
    let tcp = tokio::time::timeout(STEP_TIMEOUT, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| Error::Protocol(format!("connecting to {addr} timed out")))??;
    let _ = tcp.set_nodelay(true);
    TlsConnector::from(config)
        .connect(ServerName::from(addr.ip()), tcp)
        .await
        .map_err(|err| {
            if pin.mismatched() {
                Error::FingerprintMismatch(addr.to_string())
            } else {
                Error::Tls(err.to_string())
            }
        })
}

/// A sender wrote its group to our characteristic: join it and take what
/// it offers, if the user wants it.
pub(crate) async fn receive(shared: Arc<Shared>, info: P2pInfo) -> Result<()> {
    let group = shared.radio.join_group(&info.ssid, &info.psk).await?;
    let addr = SocketAddr::new(group.owner, info.port);
    let identity = Identity::generate()?;
    let (config, pin) = identity.client_config(None)?;
    let tls = connect_tls(addr, config, &pin).await?;
    let fingerprint = pin
        .seen()
        .ok_or_else(|| Error::Tls("no certificate from the sender".into()))?;
    let (mut ws, _) = tokio_tungstenite::client_async(format!("wss://{addr}/websocket"), tls)
        .await
        .map_err(ws_error)?;

    // Version negotiation, then the offer.
    let request = loop {
        let message = tokio::time::timeout(STEP_TIMEOUT, next_ws(&mut ws))
            .await
            .map_err(|_| Error::Protocol("no offer from the sender".into()))??
            .ok_or_else(|| Error::Protocol("the sender closed the connection".into()))?;
        if message.is_action("versionNegotiation") {
            let version = message
                .number("version")
                .unwrap_or(1)
                .min(wire::PROTOCOL_VERSION);
            let payload = wire::object([("version", version.into()), ("threadLimit", 5.into())]);
            send_ws(&mut ws, &message.ack(Some(payload))).await?;
        } else if message.is_action("sendRequest") {
            send_ws(&mut ws, &message.ack(None)).await?;
            break SendRequest::from_message(&message)
                .ok_or_else(|| Error::Protocol("unreadable offer".into()))?;
        } else if message.is_action("status") {
            return Err(Error::Protocol("the sender gave up".into()));
        } else if message.kind == "action" {
            send_ws(&mut ws, &message.ack(None)).await?;
        }
    };

    let thumbnail = match &request.thumbnail {
        Some(path) => fetch_thumbnail(addr, &fingerprint, path).await,
        None => None,
    };
    let key = if request.sender_id.is_empty() {
        format!("rx-{}", crate::random_hex(4))
    } else {
        request.sender_id.clone()
    };
    let known = shared.peers.lock().unwrap().contains_key(&key);
    let peer = ExternalPeer {
        protocol: ProtocolId::Oppo,
        key: key.clone(),
        name: request.sender_name.clone(),
        kind: crate::DeviceKind::Android,
        model: None,
        caps: super::CAPS,
        auth: PeerAuth::None,
    };
    if !known {
        shared.host.peer_found(peer);
    }
    let result = take(
        &shared,
        &mut ws,
        addr,
        &fingerprint,
        &key,
        &request,
        thumbnail,
    )
    .await;
    if let Err(err) = &result {
        let _ = send_ws(
            &mut ws,
            &wire::status(
                STATUS_ID,
                &request.task_id,
                wire::STATUS_ERROR,
                &err.to_string(),
            ),
        )
        .await;
    }
    let _ = ws.close(None).await;
    if !known {
        shared.host.peer_lost(ProtocolId::Oppo, &key);
    }
    drop(group);
    result
}

/// The sender's preview picture, if it is a small JPEG or PNG.
async fn fetch_thumbnail(addr: SocketAddr, fingerprint: &str, path: &str) -> Option<Thumbnail> {
    let response = tokio::time::timeout(STEP_TIMEOUT, get(addr, fingerprint, path))
        .await
        .ok()?
        .ok()?;
    let body = http_body_util::Limited::new(response.into_body(), MAX_THUMBNAIL);
    let data = tokio::time::timeout(STEP_TIMEOUT, body.collect())
        .await
        .ok()?
        .ok()?
        .to_bytes()
        .to_vec();
    let mime = if data.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if data.starts_with(b"\x89PNG") {
        "image/png"
    } else {
        return None;
    };
    Some(Thumbnail {
        mime: mime.into(),
        data,
    })
}

/// Ask the user and, if they agree, download.
async fn take<S>(
    shared: &Arc<Shared>,
    ws: &mut WebSocketStream<S>,
    addr: SocketAddr,
    fingerprint: &str,
    key: &str,
    request: &SendRequest,
    thumbnail: Option<Thumbnail>,
) -> Result<()>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let items = match &request.text {
        Some(text) => vec![text_item(text)],
        None => vec![TransferItem {
            name: request.file_name.clone(),
            size: request.total_size,
            kind: ItemKind::File,
            file_count: request.file_count,
        }],
    };
    let incoming = ExternalIncoming {
        protocol: ProtocolId::Oppo,
        key: key.to_owned(),
        items,
        text_preview: request.text.as_ref().map(|t| t.chars().take(200).collect()),
        thumbnail,
        auth: PeerAuth::None,
        verification_code: None,
        identity_changed: false,
    };
    // While the user decides, the sender may give up.
    let decision = {
        let ask = shared.host.incoming(incoming);
        tokio::pin!(ask);
        loop {
            tokio::select! {
                sink = &mut ask => break sink,
                message = next_ws(ws) => match message? {
                    Some(m) if m.is_action("status") => {
                        send_ws(ws, &m.ack(None)).await?;
                        return Err(Error::Protocol("the sender gave up".into()));
                    }
                    Some(m) if m.kind == "action" => send_ws(ws, &m.ack(None)).await?,
                    Some(_) => {}
                    None => return Err(Error::Protocol("the sender went away".into())),
                },
            }
        }
    };
    let Some(mut sink) = decision else {
        send_ws(
            ws,
            &wire::status(
                STATUS_ID,
                &request.task_id,
                wire::STATUS_REFUSED,
                wire::REASON_REFUSED,
            ),
        )
        .await?;
        return Ok(());
    };

    if let Some(text) = &request.text {
        let result = if is_web_link(text) {
            sink.link(text.clone()).await
        } else {
            sink.text(text.clone()).await
        };
        if let Err(err) = result {
            sink.fail(&err.to_string()).await;
            return Err(err.into());
        }
        send_ws(
            ws,
            &wire::status(STATUS_ID, &request.task_id, wire::STATUS_OK, "ok"),
        )
        .await?;
        sink.finish().await?;
        return Ok(());
    }

    let cancelled = sink.cancelled();
    let outcome = {
        let download = download_into(addr, fingerprint, &request.task_id, sink.as_mut());
        tokio::pin!(download);
        loop {
            tokio::select! {
                r = &mut download => break r,
                _ = cancelled.cancelled() => break Err(Error::Cancelled),
                message = next_ws(ws) => match message {
                    Ok(Some(m)) if m.is_action("status") => {
                        let _ = send_ws(ws, &m.ack(None)).await;
                        break Err(Error::Protocol("the sender stopped the transfer".into()));
                    }
                    Ok(Some(m)) if m.kind == "action" => { let _ = send_ws(ws, &m.ack(None)).await; }
                    Ok(Some(_)) => {}
                    // The sender may close the WebSocket while the download runs.
                    Ok(None) | Err(_) => break download.as_mut().await,
                },
            }
        }
    };
    match outcome {
        Ok(count) if count > 0 => {
            send_ws(
                ws,
                &wire::status(STATUS_ID, &request.task_id, wire::STATUS_OK, "ok"),
            )
            .await
            .ok();
            sink.finish().await?;
            Ok(())
        }
        Ok(_) => {
            sink.fail("nothing arrived").await;
            Err(Error::Protocol("the archive held no files".into()))
        }
        Err(err) => {
            if matches!(err, Error::Cancelled) {
                let _ = send_ws(
                    ws,
                    &wire::status(
                        STATUS_ID,
                        &request.task_id,
                        wire::STATUS_REFUSED,
                        wire::REASON_REFUSED,
                    ),
                )
                .await;
            }
            sink.fail(&err.to_string()).await;
            Err(err)
        }
    }
}

/// Download the ZIP and write its files to `sink`; returns how many.
async fn download_into(
    addr: SocketAddr,
    fingerprint: &str,
    task_id: &str,
    sink: &mut dyn IncomingSink,
) -> Result<u64> {
    let response = get(addr, fingerprint, &format!("/download?taskId={task_id}")).await?;
    let stream = BodyStream::new(response.into_body())
        .try_filter_map(|frame| async move { Ok(frame.into_data().ok()) })
        .map_err(std::io::Error::other);
    let mut zip = ZipReader::new(StreamReader::new(Box::pin(stream)));
    let mut count = 0u64;
    while let Some(entry) = zip.next_entry().await? {
        let mut path = components(&entry.name);
        // `<index>/<name>`: the index only keeps names apart in the archive.
        if path.len() > 1 && path[0].chars().all(|c| c.is_ascii_digit()) {
            path.remove(0);
        }
        if entry.is_dir || path.is_empty() {
            zip.skip_entry().await?;
            continue;
        }
        let mut writer = sink.file(&path, None).await?;
        zip.read_entry(&mut *writer, u64::MAX, &mut |_| {}).await?;
        writer.shutdown().await?;
        count += 1;
    }
    Ok(count)
}
