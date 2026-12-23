//! The receiving side: an HTTPS server with LocalSend's upload API.

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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
use tokio::sync::oneshot;
use tokio_rustls::TlsAcceptor;

use super::model::{DeviceInfo, FileDto, PrepareUploadRequest, PrepareUploadResponse};
use super::{Shared, tls};
use crate::known::Contact;
use crate::paths::Placer;
use crate::{
    Decision, ExternalTransferId, IncomingOffer, InteropEvent, OfferItem, Outcome, SecurityLevel,
    random_hex,
};

const API: &str = "/api/localsend/v2/";
/// Largest JSON body accepted (prepare-upload carries previews).
const MAX_JSON: usize = 4 << 20;
/// Most files in one offer.
const MAX_FILES: usize = 10_000;
/// An accepted session with no upload activity for this long is dropped.
const SESSION_IDLE: Duration = Duration::from_secs(300);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Progress events at most this often per transfer.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// One accepted incoming session.
pub(crate) struct Inbound {
    pub session_id: String,
    pub transfer: ExternalTransferId,
    pub sender_ip: IpAddr,
    files: Mutex<BTreeMap<String, InFile>>,
    placer: Mutex<Placer>,
    /// Top-level paths created (files at the top, and folders).
    saved: Mutex<Vec<PathBuf>>,
    bytes_done: AtomicU64,
    bytes_total: u64,
    last_activity: Mutex<Instant>,
    last_progress: Mutex<Instant>,
    cancelled: AtomicBool,
}

struct InFile {
    token: String,
    dto: FileDto,
    state: FileState,
}

#[derive(Clone, PartialEq)]
enum FileState {
    Waiting,
    Receiving,
    Done(PathBuf),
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
        (Method::GET, "info") => reply_json(&shared.self_info(None)),
        (Method::POST, "prepare-upload") => prepare_upload(shared, remote, client_fp, req).await,
        (Method::POST, "upload") => upload(shared, remote, req).await,
        (Method::POST, "cancel") => cancel(shared, remote, req),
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
) -> (String, SecurityLevel) {
    match client_fp {
        Some(fp) => (Shared::key_of(fp), SecurityLevel::B),
        None => {
            let key = shared
                .key_for_ip(remote.ip())
                .unwrap_or_else(|| Shared::key_of(&info.fingerprint));
            (key, SecurityLevel::D)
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
    reply_json(&shared.self_info(None))
}

async fn prepare_upload(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    client_fp: Option<String>,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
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
    let (key, security) = identify(shared, remote, &client_fp, &request.info);
    let mut peer = shared.external_peer(&key, &request.info, remote);
    peer.security = security;
    peer.fingerprint = client_fp.as_ref().map(|fp| Shared::key_of(fp));
    if let Some(port) = request.info.port {
        peer.addrs = vec![SocketAddr::new(remote.ip(), port)];
    }
    let contact = shared.known.check(&key, &request.info.alias);
    let text = request.as_text().map(str::to_owned);
    let items = if text.is_some() {
        Vec::new()
    } else {
        request
            .files
            .values()
            .map(|f| OfferItem {
                name: f.file_name.clone(),
                size: f.size,
                mime: (!f.file_type.is_empty()).then(|| f.file_type.clone()),
            })
            .collect()
    };
    let transfer = ExternalTransferId::random();
    let (tx, rx) = oneshot::channel();
    let offer = IncomingOffer {
        peer,
        items,
        text: text.clone(),
        verification_code: None,
        first_contact: !matches!(contact, Contact::Known { .. }),
        fingerprint_changed: contact == Contact::KeyChanged,
        auto_accept: contact == Contact::Known { auto_accept: true },
    };
    if shared
        .events
        .send(InteropEvent::Offer {
            transfer,
            offer,
            reply: tx,
        })
        .await
        .is_err()
    {
        return reply(StatusCode::INTERNAL_SERVER_ERROR);
    }
    let decision = tokio::select! {
        _ = shared.stop.cancelled() => Decision::Decline,
        d = tokio::time::timeout(shared.config.offer_timeout, rx) => match d {
            Ok(Ok(d)) => d,
            _ => Decision::Decline,
        },
    };
    if decision == Decision::Decline {
        shared.emit(InteropEvent::Finished {
            transfer,
            outcome: Outcome::Declined,
        });
        return reply(StatusCode::FORBIDDEN);
    }
    shared.known.remember(&key, &request.info.alias);
    if let Some(text) = text {
        shared.emit(InteropEvent::Finished {
            transfer,
            outcome: Outcome::Text { text },
        });
        return reply(StatusCode::NO_CONTENT);
    }
    let mut files = BTreeMap::new();
    let mut tokens = BTreeMap::new();
    let mut total = 0u64;
    for (id, dto) in request.files {
        let token = random_hex(16);
        total = total.saturating_add(dto.size);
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
    let inbound = Arc::new(Inbound {
        session_id: random_hex(16),
        transfer,
        sender_ip: remote.ip(),
        files: Mutex::new(files),
        placer: Mutex::new(Placer::new(&shared.ctx.download_dir)),
        saved: Mutex::new(Vec::new()),
        bytes_done: AtomicU64::new(0),
        bytes_total: total,
        last_activity: Mutex::new(Instant::now()),
        last_progress: Mutex::new(Instant::now()),
        cancelled: AtomicBool::new(false),
    });
    {
        let mut slot = shared.inbound.lock().unwrap();
        if slot.is_some() {
            // Another offer was accepted while the user decided on this one.
            return reply(StatusCode::CONFLICT);
        }
        *slot = Some(inbound.clone());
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
    match receive_file(shared, &inbound, &dto, req.into_body()).await {
        Ok(path) => {
            let all_done = {
                let mut files = inbound.files.lock().unwrap();
                if let Some(f) = files.get_mut(file_id) {
                    f.state = FileState::Done(path.clone());
                }
                files
                    .values()
                    .all(|f| matches!(f.state, FileState::Done(_)))
            };
            if !dto.file_name.contains(['/', '\\']) {
                inbound.saved.lock().unwrap().push(path);
            }
            if all_done {
                finish_inbound(shared, &inbound);
            }
            reply(StatusCode::OK)
        }
        Err(status) => {
            if let Some(f) = inbound.files.lock().unwrap().get_mut(file_id) {
                f.state = FileState::Waiting;
            }
            reply(status)
        }
    }
}

/// Stream one file to disk. On any failure the partial file is removed.
async fn receive_file(
    shared: &Arc<Shared>,
    inbound: &Inbound,
    dto: &FileDto,
    mut body: Incoming,
) -> std::result::Result<PathBuf, StatusCode> {
    let path = inbound
        .placer
        .lock()
        .unwrap()
        .place(&dto.file_name)
        .map_err(|err| {
            tracing::warn!("LocalSend: cannot place {:?}: {err}", dto.file_name);
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
    let result = async {
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&path)
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        while let Some(frame) = body.frame().await {
            if inbound.cancelled.load(Ordering::Acquire) || shared.stop.is_cancelled() {
                return Err(StatusCode::CONFLICT);
            }
            let frame = frame.map_err(|_| StatusCode::BAD_REQUEST)?;
            let Ok(data) = frame.into_data() else {
                continue;
            };
            received += data.len() as u64;
            if received > dto.size {
                return Err(StatusCode::BAD_REQUEST);
            }
            hasher.update(&data);
            file.write_all(&data)
                .await
                .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
            progress(shared, inbound, data.len() as u64);
        }
        if received != dto.size {
            return Err(StatusCode::BAD_REQUEST);
        }
        file.flush()
            .await
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some(expected) = dto.sha256.as_deref().filter(|s| !s.is_empty()) {
            let actual = data_encoding::HEXLOWER.encode(&hasher.finalize());
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(StatusCode::UNPROCESSABLE_ENTITY);
            }
        }
        Ok(())
    }
    .await;
    match result {
        Ok(()) => Ok(path),
        Err(status) => {
            let _ = tokio::fs::remove_file(&path).await;
            Err(status)
        }
    }
}

fn progress(shared: &Shared, inbound: &Inbound, add: u64) {
    let done = inbound.bytes_done.fetch_add(add, Ordering::AcqRel) + add;
    *inbound.last_activity.lock().unwrap() = Instant::now();
    let mut last = inbound.last_progress.lock().unwrap();
    if last.elapsed() >= PROGRESS_EVERY || done == inbound.bytes_total {
        *last = Instant::now();
        let _ = shared.events.try_send(InteropEvent::Progress {
            transfer: inbound.transfer,
            bytes_done: done,
            bytes_total: inbound.bytes_total,
        });
    }
}

fn finish_inbound(shared: &Shared, inbound: &Arc<Inbound>) {
    {
        let mut slot = shared.inbound.lock().unwrap();
        match slot.as_ref() {
            Some(current) if Arc::ptr_eq(current, inbound) => *slot = None,
            _ => return,
        }
    }
    let mut paths = inbound.saved.lock().unwrap().clone();
    paths.extend(inbound.placer.lock().unwrap().folders());
    shared.emit(InteropEvent::Finished {
        transfer: inbound.transfer,
        outcome: Outcome::Done { paths },
    });
}

fn cancel(
    shared: &Arc<Shared>,
    remote: SocketAddr,
    req: Request<Incoming>,
) -> Response<Full<Bytes>> {
    let q = query(&req);
    let Some(session_id) = q.get("sessionId") else {
        return reply(StatusCode::BAD_REQUEST);
    };
    if session_for(shared, remote, session_id).is_some() {
        end_inbound(shared, Outcome::Cancelled);
    }
    reply(StatusCode::OK)
}

/// Drop the current session: incomplete files are deleted, completed ones kept.
fn end_inbound(shared: &Shared, outcome: Outcome) {
    let Some(inbound) = shared.inbound.lock().unwrap().take() else {
        return;
    };
    inbound.cancelled.store(true, Ordering::Release);
    shared.emit(InteropEvent::Finished {
        transfer: inbound.transfer,
        outcome,
    });
}

pub(crate) fn cancel_inbound(shared: &Shared, reason: &str) {
    end_inbound(
        shared,
        Outcome::Failed {
            reason: reason.to_owned(),
        },
    );
}

/// The user cancelled an incoming transfer.
pub(crate) fn cancel_inbound_transfer(shared: &Shared, transfer: ExternalTransferId) {
    let matches = shared
        .inbound
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|i| i.transfer == transfer);
    if matches {
        end_inbound(shared, Outcome::Cancelled);
    }
}

pub(crate) fn expire_idle_inbound(shared: &Shared) {
    let idle = shared
        .inbound
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|i| i.last_activity.lock().unwrap().elapsed() > SESSION_IDLE);
    if idle {
        cancel_inbound(shared, "the sender stopped sending");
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
