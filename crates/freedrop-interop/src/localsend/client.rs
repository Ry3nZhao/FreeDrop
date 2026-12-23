//! The sending side: an HTTPS client of LocalSend's upload API.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use bytes::Bytes;
use http_body_util::combinators::BoxBody;
use http_body_util::{BodyExt, Full, Limited, StreamBody};
use hyper::body::Frame;
use hyper::client::conn::http1::SendRequest;
use futures_util::StreamExt;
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
    Error, ExternalPeer, ExternalTransferId, InteropEvent, OutgoingItem, Outcome, Result,
    random_hex,
};

type Body = BoxBody<Bytes, std::io::Error>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long the receiver's user may take to accept.
const DECISION_TIMEOUT: Duration = Duration::from_secs(300);
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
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
    async fn post(&mut self, path_and_query: &str, body: Body, json: bool) -> Result<(StatusCode, Bytes)> {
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
    let (status, body) = conn.post("/api/localsend/v2/register", full(body), true).await?;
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
    shared.remember_peer(key.clone(), info.clone(), addr);
    Ok(shared.external_peer(&key, &info, addr))
}

/// One entry to upload.
struct OutFile {
    dto: FileDto,
    source: Source,
}

enum Source {
    File(PathBuf),
    Text(String),
}

/// Expand files, folders and texts into LocalSend file entries. Folders
/// become `folder/sub/file` names, as LocalSend itself sends them.
fn expand(items: Vec<OutgoingItem>) -> Result<Vec<OutFile>> {
    let mut out = Vec::new();
    for item in items {
        match item {
            OutgoingItem::Text(text) => {
                let id = random_hex(8);
                out.push(OutFile {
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
            OutgoingItem::Path(path) => {
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| Error::Protocol(format!("unusable name {}", path.display())))?
                    .to_owned();
                walk(&path, &name, &mut out)?;
            }
        }
        if out.len() > MAX_FILES {
            return Err(Error::Protocol("too many files".into()));
        }
    }
    Ok(out)
}

fn walk(path: &Path, name: &str, out: &mut Vec<OutFile>) -> Result<()> {
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        let mut entries: Vec<_> = std::fs::read_dir(path)?.collect::<std::io::Result<_>>()?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let Some(child) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            walk(&entry.path(), &format!("{name}/{child}"), out)?;
            if out.len() > MAX_FILES {
                return Err(Error::Protocol("too many files".into()));
            }
        }
    } else if meta.is_file() {
        out.push(OutFile {
            dto: FileDto {
                id: random_hex(8),
                file_name: name.to_owned(),
                size: meta.len(),
                file_type: mime_for(name).into(),
                sha256: None,
                preview: None,
                metadata: None,
            },
            source: Source::File(path.to_path_buf()),
        });
    }
    Ok(())
}

/// A MIME type from the extension, for the receiver's icons.
fn mime_for(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("heic") => "image/heic",
        Some("mp4") => "video/mp4",
        Some("mov") => "video/quicktime",
        Some("mp3") => "audio/mpeg",
        Some("pdf") => "application/pdf",
        Some("zip") => "application/zip",
        Some("apk") => "application/vnd.android.package-archive",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}

pub(crate) async fn send(
    shared: Arc<Shared>,
    peer: &str,
    items: Vec<OutgoingItem>,
) -> Result<ExternalTransferId> {
    let entry = shared
        .peers
        .lock()
        .unwrap()
        .get(&Shared::key_of(peer))
        .cloned()
        .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
    if !entry.info.is_https() {
        return Err(Error::Unsupported("the device uses unencrypted HTTP".into()));
    }
    let files = expand(items)?;
    if files.is_empty() {
        return Err(Error::Protocol("nothing to send".into()));
    }
    let transfer = ExternalTransferId::random();
    let token = shared.stop.child_token();
    shared.outbound.lock().unwrap().insert(transfer, token.clone());
    let fingerprint = Shared::key_of(peer);
    tokio::spawn(async move {
        let result = tokio::select! {
            _ = token.cancelled() => Err(Error::Cancelled),
            r = run_send(&shared, transfer, entry.addr, &fingerprint, files, &token) => r,
        };
        shared.outbound.lock().unwrap().remove(&transfer);
        let outcome = match result {
            Ok(()) => Outcome::Done { paths: Vec::new() },
            Err(Error::Declined) => Outcome::Declined,
            Err(Error::Cancelled) => Outcome::Cancelled,
            Err(err) => Outcome::Failed {
                reason: err.to_string(),
            },
        };
        shared.emit(InteropEvent::Finished { transfer, outcome });
    });
    Ok(transfer)
}

/// What a session needs to be cancelled remotely.
struct Session {
    addr: SocketAddr,
    fingerprint: String,
    id: String,
}

async fn run_send(
    shared: &Arc<Shared>,
    transfer: ExternalTransferId,
    addr: SocketAddr,
    fingerprint: &str,
    files: Vec<OutFile>,
    token: &CancellationToken,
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
    let (status, body) = tokio::time::timeout(
        DECISION_TIMEOUT,
        conn.post("/api/localsend/v2/prepare-upload", full(body), true),
    )
    .await
    .map_err(|_| Error::Protocol("the receiver did not answer".into()))??;
    match status {
        StatusCode::OK => {}
        StatusCode::NO_CONTENT => return Ok(()),
        StatusCode::FORBIDDEN => return Err(Error::Declined),
        StatusCode::UNAUTHORIZED => return Err(Error::PinRequired),
        StatusCode::CONFLICT => {
            return Err(Error::Protocol("the receiver is busy with another transfer".into()));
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
    let accepted: Vec<(&OutFile, &String)> = files
        .iter()
        .filter_map(|f| response.files.get(&f.dto.id).map(|t| (f, t)))
        .collect();
    let total: u64 = accepted.iter().map(|(f, _)| f.dto.size).sum();
    let done = Arc::new(AtomicU64::new(0));
    let result = async {
        for (file, file_token) in &accepted {
            let query = encode_query(&[
                ("sessionId", &response.session_id),
                ("fileId", &file.dto.id),
                ("token", file_token),
            ]);
            let body = upload_body(shared, transfer, file, done.clone(), total).await?;
            let path = format!("/api/localsend/v2/upload?{query}");
            let (status, _) = conn.post(&path, body, false).await?;
            if !status.is_success() {
                return Err(Error::Protocol(format!(
                    "uploading {} failed: {status}",
                    file.dto.file_name
                )));
            }
        }
        Ok(())
    };
    let result = tokio::select! {
        _ = token.cancelled() => Err(Error::Cancelled),
        r = result => r,
    };
    if matches!(result, Err(Error::Cancelled)) || result.is_err() {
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
    shared: &Arc<Shared>,
    transfer: ExternalTransferId,
    file: &OutFile,
    done: Arc<AtomicU64>,
    total: u64,
) -> Result<Body> {
    match &file.source {
        Source::Text(text) => {
            let n = text.len() as u64;
            let d = done.fetch_add(n, Ordering::AcqRel) + n;
            let _ = shared.events.try_send(InteropEvent::Progress {
                transfer,
                bytes_done: d,
                bytes_total: total,
            });
            Ok(full(text.clone().into_bytes()))
        }
        Source::File(path) => {
            let f = tokio::fs::File::open(path).await?;
            let events = shared.events.clone();
            let mut last = Instant::now();
            let stream = ReaderStream::with_capacity(f, 256 * 1024);
            let counted = stream.map(move |item| {
                item.map(|chunk| {
                    let n = chunk.len() as u64;
                    let d = done.fetch_add(n, Ordering::AcqRel) + n;
                    if last.elapsed() >= PROGRESS_EVERY || d == total {
                        last = Instant::now();
                        let _ = events.try_send(InteropEvent::Progress {
                            transfer,
                            bytes_done: d,
                            bytes_total: total,
                        });
                    }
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
        assert_eq!(encode_query(&[("a", "x y"), ("b", "你")]), "a=x%20y&b=%E4%BD%A0");
    }

    #[test]
    fn folders_expand_with_slashes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("pics");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.jpg"), b"a").unwrap();
        std::fs::write(root.join("sub").join("b.txt"), b"bb").unwrap();
        let files = expand(vec![
            OutgoingItem::Path(root),
            OutgoingItem::Text("hello".into()),
        ])
        .unwrap();
        let names: Vec<_> = files.iter().map(|f| f.dto.file_name.clone()).collect();
        assert_eq!(names[0], "pics/a.jpg");
        assert_eq!(names[1], "pics/sub/b.txt");
        assert_eq!(files[0].dto.file_type, "image/jpeg");
        assert_eq!(files[2].dto.preview.as_deref(), Some("hello"));
    }
}
