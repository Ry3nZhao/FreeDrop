//! The sending side: an HTTPS client of LocalSend's upload API.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1::SendRequest;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;
use tokio_util::io::ReaderStream;
use tokio_util::sync::CancellationToken;

use super::model::{DeviceInfo, FileDto, PrepareUploadRequest, PrepareUploadResponse};
use super::{Shared, tls};
use crate::{
    Error, ExternalPeer, OutFile, OutgoingOffer, Result, SendOutcome, TransferCtl, expand,
    random_hex,
};

type Body = BoxBody<Bytes, std::io::Error>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the receiver's user may take to accept.
const DECISION_TIMEOUT: Duration = Duration::from_secs(300);
/// Most entries sent in one transfer.
const MAX_FILES: usize = 10_000;

/// An HTTP/1.1 connection over TLS to one device.
struct Conn {
    sender: SendRequest<Body>,
    host: String,
}

async fn connect(
    shared: &Shared,
    addr: SocketAddr,
    fingerprint: Option<&str>,
) -> Result<(Conn, tls::PinResult)> {
    let (config, pin) = shared.identity.client_config(fingerprint)?;
    let tcp = tokio::time::timeout(CONNECT_TIMEOUT, tokio::net::TcpStream::connect(addr))
        .await
        .map_err(|_| Error::Protocol(format!("connecting to {addr} timed out")))??;
    let _ = tcp.set_nodelay(true);
    let tls = match TlsConnector::from(config)
        .connect(ServerName::from(addr.ip()), tcp)
        .await
    {
        Ok(tls) => tls,
        Err(err) => {
            return Err(if pin.mismatched() {
                Error::FingerprintMismatch(addr.to_string())
            } else {
                Error::Tls(err.to_string())
            });
        }
    };
    let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(tls))
        .await
        .map_err(|e| Error::Protocol(e.to_string()))?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    Ok((
        Conn {
            sender,
            host: addr.to_string(),
        },
        pin,
    ))
}

fn full(bytes: impl Into<Bytes>) -> Body {
    Full::new(bytes.into())
        .map_err(|never| match never {})
        .boxed()
}

impl Conn {
    async fn post(
        &mut self,
        path_and_query: &str,
        body: Body,
        json: bool,
    ) -> Result<(StatusCode, Bytes)> {
        self.sender
            .ready()
            .await
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let mut builder = Request::post(path_and_query).header(HOST, &self.host);
        if json {
            builder = builder.header(CONTENT_TYPE, "application/json");
        }
        let req = builder
            .body(body)
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let resp = self
            .sender
            .send_request(req)
            .await
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let status = resp.status();
        let body = Limited::new(resp.into_body(), 1 << 20)
            .collect()
            .await
            .map_err(|e| Error::Protocol(e.to_string()))?
            .to_bytes();
        Ok((status, body))
    }
}

/// `POST /register` to `addr`. With `fingerprint` the server must present
/// that certificate; without, the certificate it presents is trusted on
/// first use and becomes the device's key.
pub(crate) async fn register(
    shared: &Arc<Shared>,
    addr: SocketAddr,
    fingerprint: Option<&str>,
) -> Result<ExternalPeer> {
    let (mut conn, pin) = connect(shared, addr, fingerprint).await?;
    let body = serde_json::to_vec(&shared.self_info(None)).expect("serialisable");
    let (status, body) = conn
        .post("/api/localsend/v2/register", full(body), true)
        .await?;
    if !status.is_success() {
        return Err(Error::Protocol(format!("register answered {status}")));
    }
    let mut info: DeviceInfo =
        serde_json::from_slice(&body).map_err(|e| Error::Protocol(e.to_string()))?;
    let seen = pin
        .seen()
        .ok_or_else(|| Error::Tls("no server certificate".into()))?;
    let key = Shared::key_of(&seen);
    if shared.is_self(&key) {
        return Err(Error::Protocol("that is this device".into()));
    }
    // We reached it over HTTPS on this port, whatever the body says.
    info.protocol = Some("https".into());
    info.port = Some(addr.port());
    if info.freedrop.is_some() {
        return Err(Error::Unsupported(
            "that is a FreeDrop device; it is listed with FreeDrop's own protocol".into(),
        ));
    }
    shared.remember_peer(key.clone(), info.clone(), addr);
    Ok(super::external_peer(&key, &info))
}

/// One entry to upload.
struct Upload {
    dto: FileDto,
    source: Source,
}

enum Source {
    File(std::path::PathBuf),
    Text(String),
}

/// Files keep their relative names (`folder/sub/file`, as LocalSend itself
/// sends folders); each text becomes a `text/plain` entry whose preview is
/// the text, which LocalSend receivers show as a message.
fn uploads(files: Vec<OutFile>, texts: Vec<String>) -> Vec<Upload> {
    let mut out: Vec<Upload> = files
        .into_iter()
        .map(|f| Upload {
            dto: FileDto {
                id: random_hex(8),
                file_type: crate::mime_for(&f.name).into(),
                file_name: f.name,
                size: f.size,
                sha256: None,
                preview: None,
                metadata: None,
            },
            source: Source::File(f.path),
        })
        .collect();
    for text in texts {
        let id = random_hex(8);
        out.push(Upload {
            dto: FileDto {
                file_name: format!("{id}.txt"),
                size: text.len() as u64,
                file_type: "text/plain".into(),
                sha256: None,
                preview: Some(text.clone()),
                metadata: None,
                id,
            },
            source: Source::Text(text),
        });
    }
    out
}

pub(crate) async fn send(
    shared: Arc<Shared>,
    peer: &str,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let fingerprint = Shared::key_of(peer);
    let entry = shared
        .peers
        .lock()
        .unwrap()
        .get(&fingerprint)
        .cloned()
        .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
    if !entry.info.is_https() {
        return Err(Error::Unsupported(
            "the device uses unencrypted HTTP".into(),
        ));
    }
    let (files, texts) = expand(&offer, MAX_FILES)?;
    let uploads = uploads(files, texts);
    let cancel = ctl.cancelled();
    let stop = shared.stop.clone();
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(Error::Cancelled),
        _ = stop.cancelled() => Err(Error::Cancelled),
        r = run_send(&shared, entry.addr, &fingerprint, uploads, &ctl, &cancel) => r,
    };
    match result {
        Ok(()) => Ok(SendOutcome::Done),
        Err(Error::Declined) => Ok(SendOutcome::Declined),
        Err(Error::Cancelled) => Ok(SendOutcome::Cancelled),
        Err(err) => Err(err),
    }
}

/// What a session needs to be cancelled remotely.
struct Session {
    addr: SocketAddr,
    fingerprint: String,
    id: String,
}

async fn run_send(
    shared: &Arc<Shared>,
    addr: SocketAddr,
    fingerprint: &str,
    files: Vec<Upload>,
    ctl: &Arc<dyn TransferCtl>,
    cancel: &CancellationToken,
) -> Result<()> {
    let (mut conn, _) = connect(shared, addr, Some(fingerprint)).await?;
    let request = PrepareUploadRequest {
        info: shared.self_info(None),
        files: files
            .iter()
            .map(|f| (f.dto.id.clone(), f.dto.clone()))
            .collect(),
    };
    let body = serde_json::to_vec(&request).expect("serialisable");
    ctl.waiting();
    let (status, body) = tokio::time::timeout(
        DECISION_TIMEOUT,
        conn.post("/api/localsend/v2/prepare-upload", full(body), true),
    )
    .await
    .map_err(|_| Error::Protocol("the receiver did not answer".into()))??;
    match status {
        StatusCode::OK => {}
        StatusCode::NO_CONTENT => {
            let total: u64 = files.iter().map(|f| f.dto.size).sum();
            ctl.progress(total);
            return Ok(());
        }
        StatusCode::FORBIDDEN => return Err(Error::Declined),
        StatusCode::UNAUTHORIZED => return Err(Error::PinRequired),
        StatusCode::CONFLICT => {
            return Err(Error::Protocol(
                "the receiver is busy with another transfer".into(),
            ));
        }
        other => return Err(Error::Protocol(format!("the receiver answered {other}"))),
    }
    let response: PrepareUploadResponse =
        serde_json::from_slice(&body).map_err(|e| Error::Protocol(e.to_string()))?;
    let session = Session {
        addr,
        fingerprint: fingerprint.to_owned(),
        id: response.session_id.clone(),
    };
    let accepted: Vec<(&Upload, &String)> = files
        .iter()
        .filter_map(|f| response.files.get(&f.dto.id).map(|t| (f, t)))
        .collect();
    let done = Arc::new(AtomicU64::new(0));
    let result = async {
        for (file, file_token) in &accepted {
            let query = encode_query(&[
                ("sessionId", &response.session_id),
                ("fileId", &file.dto.id),
                ("token", file_token),
            ]);
            let body = upload_body(file, done.clone(), ctl.clone()).await?;
            let path = format!("/api/localsend/v2/upload?{query}");
            let (status, _) = conn.post(&path, body, false).await?;
            if !status.is_success() {
                return Err(Error::Protocol(format!(
                    "uploading {} failed: {status}",
                    file.dto.file_name
                )));
            }
            ctl.progress(done.load(Ordering::Acquire));
        }
        Ok(())
    };
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(Error::Cancelled),
        r = result => r,
    };
    if result.is_err() {
        cancel_remote(shared, &session).await;
    }
    result
}

/// Tell the receiver to drop the session (best effort, fresh connection).
async fn cancel_remote(shared: &Shared, session: &Session) {
    let attempt = async {
        let (mut conn, _) = connect(shared, session.addr, Some(&session.fingerprint)).await?;
        let path = format!(
            "/api/localsend/v2/cancel?{}",
            encode_query(&[("sessionId", &session.id)])
        );
        conn.post(&path, full(Bytes::new()), false).await
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), attempt).await;
}

async fn upload_body(
    file: &Upload,
    done: Arc<AtomicU64>,
    ctl: Arc<dyn TransferCtl>,
) -> Result<Body> {
    match &file.source {
        Source::Text(text) => {
            done.fetch_add(text.len() as u64, Ordering::AcqRel);
            Ok(full(text.clone().into_bytes()))
        }
        Source::File(path) => {
            let f = tokio::fs::File::open(path).await?;
            let stream = ReaderStream::with_capacity(f, 256 * 1024);
            // Progress per chunk; the host throttles what it shows.
            let counted = stream.map(move |item| {
                item.map(|chunk| {
                    let n = chunk.len() as u64;
                    ctl.progress(done.fetch_add(n, Ordering::AcqRel) + n);
                    Frame::data(chunk)
                })
            });
            Ok(BodyExt::boxed(StreamBody::new(counted)))
        }
    }
}

/// `k=v&k=v` with RFC 3986 unreserved characters kept and the rest
/// percent-encoded.
fn encode_query(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        out.push_str(k);
        out.push('=');
        for b in v.bytes() {
            if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_encoding() {
        assert_eq!(
            encode_query(&[("a", "x y"), ("b", "你")]),
            "a=x%20y&b=%E4%BD%A0"
        );
    }
}
