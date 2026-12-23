//! The receiving side: an HTTPS server with LocalSend's upload API.
//!
//! An accepted offer becomes one session holding the host's
//! [`IncomingSink`]; every upload streams into a file the sink opens. Any
//! failed upload fails the whole session, so the host removes the partial
//! files (LocalSend senders retry nothing on their own anyway).

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::header::CONTENT_TYPE;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;

use super::model::{DeviceInfo, FileDto, PrepareUploadRequest, PrepareUploadResponse};
use super::{Shared, external_peer, tls};
use crate::known::Contact;
use crate::{
    ExternalIncoming, IncomingSink, PeerAuth, ProtocolId, components, is_web_link, random_hex,
    summarize, text_item,
};

const API: &str = "/api/localsend/v2/";
/// Largest JSON body accepted (prepare-upload carries previews).
const MAX_JSON: usize = 4 << 20;
/// Most files in one offer.
const MAX_FILES: usize = 10_000;
/// An accepted session with no upload activity for this long is dropped.
const SESSION_IDLE: Duration = Duration::from_secs(300);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

type Sink = Box<dyn IncomingSink>;

/// One accepted incoming session.
pub(crate) struct Inbound {
    pub session_id: String,
    pub sender_ip: IpAddr,
    files: Mutex<BTreeMap<String, InFile>>,
    /// Taken by whoever ends the session.
    sink: tokio::sync::Mutex<Option<Sink>>,
    last_activity: Mutex<Instant>,
    /// Ends running uploads: the session is over.
    ended: CancellationToken,
}

struct InFile {
    token: String,
    dto: FileDto,
    state: FileState,
}

#[derive(Clone, Copy, PartialEq)]
enum FileState {
    Waiting,
    Receiving,
    Done,
}

pub(crate) async fn serve(shared: Arc<Shared>, listener: tokio::net::TcpListener) {
    let config = match shared.identity.server_config() {
        Ok(c) => c,
        Err(err) => {
            tracing::error!("LocalSend: cannot build the TLS configuration: {err}");
            return;
        }
    };
    let acceptor = TlsAcceptor::from(config);
    loop {
        let accepted = tokio::select! {
            _ = shared.stop.cancelled() => return,
            a = listener.accept() => a,
        };
        let (tcp, remote) = match accepted {
            Ok(a) => a,
            Err(err) => {
                tracing::debug!("LocalSend: accept failed: {err}");
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let shared = shared.clone();
        tokio::spawn(async move {
            let tls = match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await {
                Ok(Ok(tls)) => tls,
                Ok(Err(err)) => {
                    tracing::debug!("LocalSend: TLS handshake with {remote} failed: {err}");
                    return;
                }
                Err(_) => return,
            };
            let client_fp = tls
                .get_ref()
                .1
                .peer_certificates()
                .and_then(|c| c.first())
                .map(|c| tls::fingerprint(c.as_ref()));
            let stop = shared.stop.clone();
            let service = hyper::service::service_fn(move |req| {
                let shared = shared.clone();
                let client_fp = client_fp.clone();
                async move { Ok::<_, Infallible>(handle(&shared, remote, client_fp, req).await) }
            });
            let conn = hyper::server::conn::http1::Builder::new()
                .serve_connection(TokioIo::new(tls), service);
            tokio::select! {
                _ = stop.cancelled() => {}
                r = conn => if let Err(err) = r {
                    tracing::debug!("LocalSend: connection from {remote}: {err}");
                }
            }
        });
    }
}

fn reply(status: StatusCode) -> Response<Full<Bytes>> {
    let mut r = Response::new(Full::new(Bytes::new()));
    *r.status_mut() = status;
    r
}

fn reply_json<T: serde::Serialize>(value: &T) -> Response<Full<Bytes>> {
    let body = serde_json::to_vec(value).unwrap_or_default();
    let mut r = Response::new(Full::new(Bytes::from(body)));
    r.headers_mut()
        .insert(CONTENT_TYPE, "application/json".parse().unwrap());
    r
}

/// Query parameters, percent-decoded.
fn query(req: &Request<Incoming>) -> BTreeMap<String, String> {
    req.uri()
        .query()
        .unwrap_or("")
        .split('&')
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            Some((percent_decode(k)?, percent_decode(v)?))
        })
        .collect()
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

async fn read_json<T: serde::de::DeserializeOwned>(req: Request<Incoming>) -> Option<T> {
    let body = Limited::new(req.into_body(), MAX_JSON)
        .collect()
        .await
        .ok()?;
    serde_json::from_slice(&body.to_bytes()).ok()
}

async fn handle(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    client_fp: Option<String>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let Some(route) = req.uri().path().strip_prefix(API).map(str::to_owned) else {
        return reply(StatusCode::NOT_FOUND);
    };
    match (req.method().clone(), route.as_str()) {
        (Method::POST, "register") => register(shared, remote, client_fp, req).await,
        (Method::GET, "info") if shared.discoverable() => reply_json(&shared.self_info(None)),
        (Method::POST, "prepare-upload") => prepare_upload(shared, remote, client_fp, req).await,
        (Method::POST, "upload") => upload(shared, remote, req).await,
        (Method::POST, "cancel") => cancel(shared, remote, req).await,
        // The download API is plain HTTP by design; FreeDrop does not offer it.
        (_, "prepare-download") | (_, "download") => reply(StatusCode::FORBIDDEN),
        _ => reply(StatusCode::NOT_FOUND),
    }
}

/// Who is talking to us: the client certificate if there is one, else the
/// device that announced itself from this address, else what the body says.
fn identify(
    shared: &Shared,
    remote: SocketAddr,
    client_fp: &Option<String>,
    info: &DeviceInfo,
) -> (String, PeerAuth) {
    match client_fp {
        Some(fp) => (Shared::key_of(fp), PeerAuth::Pinned),
        None => {
            let key = shared
                .key_for_ip(remote.ip())
                .unwrap_or_else(|| Shared::key_of(&info.fingerprint));
            (key, PeerAuth::None)
        }
    }
}

async fn register(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    client_fp: Option<String>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let Some(info) = read_json::<DeviceInfo>(req).await else {
        return reply(StatusCode::BAD_REQUEST);
    };
    // Only a certificate-proven fingerprint is a reliable key here; without
    // one we use what the device claims (it is "ignored in HTTPS mode" by
    // the specification, but implementations send their fingerprint).
    let key = Shared::key_of(client_fp.as_deref().unwrap_or(&info.fingerprint));
    if let Some(port) = info.port {
        shared.remember_peer(key, info, SocketAddr::new(remote.ip(), port));
    }
    if !shared.discoverable() {
        // We still learn about the device, but tell it nothing about us.
        return reply(StatusCode::FORBIDDEN);
    }
    reply_json(&shared.self_info(None))
}

async fn prepare_upload(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    client_fp: Option<String>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    if !shared.discoverable() {
        return reply(StatusCode::FORBIDDEN);
    }
    expire_idle_inbound(shared);
    if shared.inbound.lock().unwrap().is_some() {
        return reply(StatusCode::CONFLICT);
    }
    let Some(request) = read_json::<PrepareUploadRequest>(req).await else {
        return reply(StatusCode::BAD_REQUEST);
    };
    if request.files.is_empty() || request.files.len() > MAX_FILES {
        return reply(StatusCode::BAD_REQUEST);
    }
    let (key, auth) = identify(shared, remote, &client_fp, &request.info);
    if request.info.freedrop.is_some() {
        // FreeDrop devices use FreeDrop's own protocol with each other.
        return reply(StatusCode::FORBIDDEN);
    }
    shared.host.peer_found(external_peer(&key, &request.info));
    let contact = shared.known.check(&key, &request.info.alias);
    let text = request.as_text().map(str::to_owned);
    let (items, text_preview) = match &text {
        Some(text) => (vec![text_item(text)], Some(text.clone())),
        None => (
            summarize(
                request
                    .files
                    .values()
                    .map(|f| (f.file_name.as_str(), f.size)),
            ),
            None,
        ),
    };
    let incoming = ExternalIncoming {
        protocol: ProtocolId::LocalSend,
        key: key.clone(),
        items,
        text_preview,
        thumbnail: None,
        auth,
        verification_code: None,
        identity_changed: contact == Contact::KeyChanged,
    };
    let sink = tokio::select! {
        _ = shared.stop.cancelled() => None,
        s = shared.host.incoming(incoming) => s,
    };
    let Some(mut sink) = sink else {
        return reply(StatusCode::FORBIDDEN);
    };
    shared.known.remember(&key, &request.info.alias);
    if let Some(text) = text {
        let stored = if is_web_link(&text) {
            sink.link(text.trim().to_owned()).await
        } else {
            sink.text(text).await
        };
        return match stored {
            Ok(()) => match sink.finish().await {
                Ok(()) => reply(StatusCode::NO_CONTENT),
                Err(_) => reply(StatusCode::INTERNAL_SERVER_ERROR),
            },
            Err(err) => {
                sink.fail(&err.to_string()).await;
                reply(StatusCode::INTERNAL_SERVER_ERROR)
            }
        };
    }
    let mut files = BTreeMap::new();
    let mut tokens = BTreeMap::new();
    for (id, dto) in request.files {
        let token = random_hex(16);
        tokens.insert(id.clone(), token.clone());
        files.insert(
            id,
            InFile {
                token,
                dto,
                state: FileState::Waiting,
            },
        );
    }
    let user_cancel = sink.cancelled();
    let inbound = Arc::new(Inbound {
        session_id: random_hex(16),
        sender_ip: remote.ip(),
        files: Mutex::new(files),
        sink: tokio::sync::Mutex::new(Some(sink)),
        last_activity: Mutex::new(Instant::now()),
        ended: CancellationToken::new(),
    });
    {
        let mut slot = shared.inbound.lock().unwrap();
        if slot.is_some() {
            // Another offer was accepted while the user decided on this one.
            drop(slot);
            let inbound = inbound.clone();
            tokio::spawn(async move { fail(&inbound, "the sender is busy").await });
            return reply(StatusCode::CONFLICT);
        }
        *slot = Some(inbound.clone());
    }
    // The local user cancelling ends the session.
    {
        let shared = shared.clone();
        let inbound = inbound.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = user_cancel.cancelled() => {
                    end_inbound(&shared, &inbound, "cancelled on this device").await;
                }
                _ = inbound.ended.cancelled() => {}
            }
        });
    }
    reply_json(&PrepareUploadResponse {
        session_id: inbound.session_id.clone(),
        files: tokens,
    })
}

/// The session a request belongs to, checked against session ID and sender.
fn session_for(shared: &Shared, remote: SocketAddr, session_id: &str) -> Option<Arc<Inbound>> {
    let slot = shared.inbound.lock().unwrap();
    let inbound = slot.as_ref()?;
    (inbound.session_id == session_id && inbound.sender_ip == remote.ip()).then(|| inbound.clone())
}

async fn upload(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let q = query(&req);
    let (Some(session_id), Some(file_id), Some(token)) =
        (q.get("sessionId"), q.get("fileId"), q.get("token"))
    else {
        return reply(StatusCode::BAD_REQUEST);
    };
    let Some(inbound) = session_for(shared, remote, session_id) else {
        return reply(StatusCode::FORBIDDEN);
    };
    let dto = {
        let mut files = inbound.files.lock().unwrap();
        let Some(file) = files.get_mut(file_id) else {
            return reply(StatusCode::FORBIDDEN);
        };
        if !constant_time_eq(file.token.as_bytes(), token.as_bytes()) {
            return reply(StatusCode::FORBIDDEN);
        }
        if file.state != FileState::Waiting {
            return reply(StatusCode::CONFLICT);
        }
        file.state = FileState::Receiving;
        file.dto.clone()
    };
    *inbound.last_activity.lock().unwrap() = Instant::now();
    let received = tokio::select! {
        _ = inbound.ended.cancelled() => Err((StatusCode::CONFLICT, "the session ended".to_owned())),
        r = receive_file(&inbound, &dto, req.into_body()) => r,
    };
    match received {
        Ok(()) => {
            let all_done = {
                let mut files = inbound.files.lock().unwrap();
                if let Some(f) = files.get_mut(file_id) {
                    f.state = FileState::Done;
                }
                files.values().all(|f| f.state == FileState::Done)
            };
            if all_done {
                finish_inbound(shared, &inbound).await;
            }
            reply(StatusCode::OK)
        }
        Err((status, reason)) => {
            tracing::debug!("LocalSend: upload of {:?} failed: {reason}", dto.file_name);
            end_inbound(shared, &inbound, &reason).await;
            reply(status)
        }
    }
}

/// Stream one file into the sink, checking size and hash.
async fn receive_file(
    inbound: &Inbound,
    dto: &FileDto,
    mut body: Incoming,
) -> std::result::Result<(), (StatusCode, String)> {
    let internal = |e: &dyn std::fmt::Display| (StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    let mut writer = {
        let mut sink = inbound.sink.lock().await;
        let Some(sink) = sink.as_mut() else {
            return Err((StatusCode::CONFLICT, "the session ended".into()));
        };
        sink.file(&components(&dto.file_name), Some(dto.size))
            .await
            .map_err(|e| internal(&e))?
    };
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| (StatusCode::BAD_REQUEST, e.to_string()))?;
        let Ok(data) = frame.into_data() else {
            continue;
        };
        received += data.len() as u64;
        if received > dto.size {
            return Err((StatusCode::BAD_REQUEST, "file larger than announced".into()));
        }
        hasher.update(&data);
        writer.write_all(&data).await.map_err(|e| internal(&e))?;
        *inbound.last_activity.lock().unwrap() = Instant::now();
    }
    if received != dto.size {
        return Err((
            StatusCode::BAD_REQUEST,
            "file shorter than announced".into(),
        ));
    }
    writer.flush().await.map_err(|e| internal(&e))?;
    writer.shutdown().await.map_err(|e| internal(&e))?;
    if let Some(expected) = dto.sha256.as_deref().filter(|s| !s.is_empty()) {
        let actual = data_encoding::HEXLOWER.encode(&hasher.finalize());
        if !actual.eq_ignore_ascii_case(expected) {
            return Err((StatusCode::UNPROCESSABLE_ENTITY, "checksum mismatch".into()));
        }
    }
    Ok(())
}

/// Detach `inbound` from the slot if it is still the current session.
fn detach(shared: &Shared, inbound: &Arc<Inbound>) -> bool {
    let mut slot = shared.inbound.lock().unwrap();
    match slot.as_ref() {
        Some(current) if Arc::ptr_eq(current, inbound) => {
            *slot = None;
            true
        }
        _ => false,
    }
}

async fn finish_inbound(shared: &Shared, inbound: &Arc<Inbound>) {
    if !detach(shared, inbound) {
        return;
    }
    inbound.ended.cancel();
    if let Some(sink) = inbound.sink.lock().await.take()
        && let Err(err) = sink.finish().await
    {
        tracing::warn!("LocalSend: finishing a transfer failed: {err}");
    }
}

async fn fail(inbound: &Inbound, reason: &str) {
    inbound.ended.cancel();
    if let Some(sink) = inbound.sink.lock().await.take() {
        sink.fail(reason).await;
    }
}

/// End a session that did not complete: the host removes partial files.
async fn end_inbound(shared: &Shared, inbound: &Arc<Inbound>, reason: &str) {
    if detach(shared, inbound) {
        fail(inbound, reason).await;
    }
}

async fn cancel(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let q = query(&req);
    let Some(session_id) = q.get("sessionId") else {
        return reply(StatusCode::BAD_REQUEST);
    };
    if let Some(inbound) = session_for(shared, remote, session_id) {
        end_inbound(shared, &inbound, "cancelled by the sender").await;
    }
    reply(StatusCode::OK)
}

/// End the current session, if any.
pub(crate) async fn cancel_inbound(shared: &Shared, reason: &str) {
    let current = shared.inbound.lock().unwrap().clone();
    if let Some(inbound) = current {
        end_inbound(shared, &inbound, reason).await;
    }
}

pub(crate) fn expire_idle_inbound(shared: &Arc<Shared>) {
    let idle = shared
        .inbound
        .lock()
        .unwrap()
        .as_ref()
        .filter(|i| i.last_activity.lock().unwrap().elapsed() > SESSION_IDLE)
        .cloned();
    if let Some(inbound) = idle {
        let shared = shared.clone();
        tokio::spawn(async move {
            end_inbound(&shared, &inbound, "the sender stopped sending").await;
        });
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%20b+c").as_deref(), Some("a b c"));
        assert_eq!(percent_decode("%E4%BD%A0").as_deref(), Some("你"));
        assert_eq!(percent_decode("%"), Some("%".into()));
        assert_eq!(percent_decode("%zz"), None);
    }
}
