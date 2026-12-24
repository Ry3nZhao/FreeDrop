//! One Quick Share connection, as receiver or as sender.
//!
//! The flow follows adityatelange/quickshare-cli-py (MIT, `server.py`,
//! `receive.py`, `send.py`):
//!
//! 1. plaintext `ConnectionRequest` (sender → receiver), UKEY2, plaintext
//!    `ConnectionResponse` both ways;
//! 2. encrypted from here: both send `PairedKeyEncryption` (random data:
//!    FreeDrop has no Google certificates) and `PairedKeyResult` "unable";
//! 3. sender `Introduction` (file and text metadata), receiver `Response`;
//! 4. payloads: texts as `BYTES`, files as `FILE` chunks; the receiver
//!    acknowledges each completed payload.
//!
//! Stricter than upstream: file chunks must arrive in order and never past
//! the announced size, every name is cleaned by the host's sink, and texts and
//! control payloads have size limits.

use std::collections::HashMap;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::crypto::{ClientHandshake, SecureChannel, ServerHandshake};
use super::{Shared, advert, pb};
use crate::{
    DeviceKind, Error, ExternalIncoming, ExternalPeer, IncomingSink, OutFile, OutgoingOffer,
    PeerAuth, ProtocolId, Result, SendOutcome, TransferCtl, components, expand, is_web_link,
    summarize, text_item,
};

/// Largest frame accepted (as quickshare-cli-py and NearDrop).
const MAX_FRAME: usize = 5 * 1024 * 1024;
/// Largest `BYTES` payload (control frames and texts).
const MAX_BYTES_PAYLOAD: usize = 1 << 20;
const CHUNK: usize = 64 * 1024;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
/// Nothing at all from the peer for this long ends the connection.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// How long the receiver's user may take to accept.
const DECISION_TIMEOUT: Duration = Duration::from_secs(300);
/// Most files in one transfer.
const MAX_FILES: usize = 10_000;

async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let len = r.read_u32().await? as usize;
    if len > MAX_FRAME {
        return Err(Error::Protocol(format!("Quick Share frame of {len} bytes")));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, data: &[u8]) -> Result<()> {
    w.write_u32(data.len() as u32).await?;
    w.write_all(data).await?;
    w.flush().await?;
    Ok(())
}

fn offline(v1: pb::OfflineV1Frame) -> Vec<u8> {
    pb::OfflineFrame {
        version: Some(1),
        v1: Some(v1),
    }
    .encode_to_vec()
}

fn connection_response() -> Vec<u8> {
    let os = if cfg!(windows) {
        pb::OS_TYPE_WINDOWS
    } else {
        pb::OS_TYPE_LINUX
    };
    offline(pb::OfflineV1Frame {
        r#type: Some(pb::offline_type::CONNECTION_RESPONSE),
        connection_response: Some(pb::OfflineConnectionResponseFrame {
            response: Some(pb::RESPONSE_ACCEPT),
            os_info: Some(pb::OsInfo { r#type: Some(os) }),
            ..Default::default()
        }),
        ..Default::default()
    })
}

fn payload_frame(header: pb::PayloadHeader, chunk: pb::PayloadChunk) -> Vec<u8> {
    offline(pb::OfflineV1Frame {
        r#type: Some(pb::offline_type::PAYLOAD_TRANSFER),
        payload_transfer: Some(pb::PayloadTransferFrame {
            packet_type: Some(pb::packet_type::DATA),
            payload_header: Some(header),
            payload_chunk: Some(chunk),
            control_message: None,
        }),
        ..Default::default()
    })
}

fn control_frame(payload_id: i64, event: i32, offset: i64) -> Vec<u8> {
    offline(pb::OfflineV1Frame {
        r#type: Some(pb::offline_type::PAYLOAD_TRANSFER),
        payload_transfer: Some(pb::PayloadTransferFrame {
            packet_type: Some(pb::packet_type::CONTROL),
            payload_header: Some(pb::PayloadHeader {
                id: Some(payload_id),
                ..Default::default()
            }),
            payload_chunk: None,
            control_message: Some(pb::ControlMessage {
                event: Some(event),
                offset: Some(offset),
            }),
        }),
        ..Default::default()
    })
}

fn keep_alive_ack() -> Vec<u8> {
    offline(pb::OfflineV1Frame {
        r#type: Some(pb::offline_type::KEEP_ALIVE),
        keep_alive: Some(pb::KeepAliveFrame {
            ack: Some(true),
            seq_num: None,
        }),
        ..Default::default()
    })
}

fn disconnection() -> Vec<u8> {
    offline(pb::OfflineV1Frame {
        r#type: Some(pb::offline_type::DISCONNECTION),
        disconnection: Some(pb::DisconnectionFrame::default()),
        ..Default::default()
    })
}

fn random_payload_id() -> i64 {
    ((u64::from_le_bytes(crate::random_bytes()) >> 1) as i64).max(1)
}

/// A `BYTES` payload: the data, then an empty last chunk.
fn bytes_payload(id: i64, data: &[u8]) -> [Vec<u8>; 2] {
    let header = pb::PayloadHeader {
        id: Some(id),
        r#type: Some(pb::payload_type::BYTES),
        total_size: Some(data.len() as i64),
        ..Default::default()
    };
    [
        payload_frame(
            header.clone(),
            pb::PayloadChunk {
                flags: Some(0),
                offset: Some(0),
                body: Some(data.to_vec()),
            },
        ),
        payload_frame(
            header,
            pb::PayloadChunk {
                flags: Some(pb::LAST_CHUNK),
                offset: Some(data.len() as i64),
                body: Some(Vec::new()),
            },
        ),
    ]
}

fn sharing(v1: pb::SharingV1Frame) -> Vec<u8> {
    pb::SharingFrame {
        version: Some(1),
        v1: Some(v1),
    }
    .encode_to_vec()
}

fn paired_key_encryption() -> Vec<u8> {
    sharing(pb::SharingV1Frame {
        r#type: Some(pb::sharing_type::PAIRED_KEY_ENCRYPTION),
        paired_key_encryption: Some(pb::PairedKeyEncryptionFrame {
            signed_data: Some(crate::random_bytes::<72>().to_vec()),
            secret_id_hash: Some(crate::random_bytes::<6>().to_vec()),
        }),
        ..Default::default()
    })
}

fn paired_key_result() -> Vec<u8> {
    sharing(pb::SharingV1Frame {
        r#type: Some(pb::sharing_type::PAIRED_KEY_RESULT),
        paired_key_result: Some(pb::PairedKeyResultFrame {
            status: Some(pb::PAIRED_KEY_RESULT_UNABLE),
        }),
        ..Default::default()
    })
}

fn sharing_response(accept: bool) -> Vec<u8> {
    sharing(pb::SharingV1Frame {
        r#type: Some(pb::sharing_type::RESPONSE),
        connection_response: Some(pb::SharingConnectionResponseFrame {
            status: Some(if accept {
                pb::sharing_status::ACCEPT
            } else {
                pb::sharing_status::REJECT
            }),
        }),
        ..Default::default()
    })
}

/// The encrypting half of a connection.
struct Writer<W> {
    io: W,
    channel: SecureChannel,
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    async fn send(&mut self, frame: &[u8]) -> Result<()> {
        let sealed = self.channel.seal(frame);
        write_frame(&mut self.io, &sealed).await
    }

    async fn send_bytes_payload(&mut self, data: &[u8]) -> Result<()> {
        self.send_bytes_payload_with_id(random_payload_id(), data)
            .await
    }

    async fn send_bytes_payload_with_id(&mut self, id: i64, data: &[u8]) -> Result<()> {
        for frame in bytes_payload(id, data) {
            self.send(&frame).await?;
        }
        Ok(())
    }
}

/// Decrypted frames from the peer, read by a background task so that the
/// main flow can wait for the user without missing keep-alives.
fn spawn_reader<R: AsyncRead + Unpin + Send + 'static>(
    mut io: R,
    mut channel: SecureChannel,
) -> mpsc::Receiver<Result<pb::OfflineV1Frame>> {
    let (tx, rx) = mpsc::channel(64);
    tokio::spawn(async move {
        loop {
            let result = async {
                let sealed = tokio::time::timeout(IDLE_TIMEOUT, read_frame(&mut io))
                    .await
                    .map_err(|_| Error::Protocol("the peer went quiet".into()))??;
                let plain = channel.open(&sealed)?;
                let frame = pb::OfflineFrame::decode(plain.as_slice())
                    .map_err(|e| Error::Protocol(e.to_string()))?;
                frame
                    .v1
                    .ok_or_else(|| Error::Protocol("frame without content".into()))
            }
            .await;
            let failed = result.is_err();
            if tx.send(result).await.is_err() || failed {
                return;
            }
        }
    });
    rx
}

/// Reassembles `BYTES` payloads.
#[derive(Default)]
struct BytesPayloads(HashMap<i64, Vec<u8>>);

impl BytesPayloads {
    /// Feed one data chunk; returns the payload once its last chunk arrived.
    fn feed(
        &mut self,
        header: &pb::PayloadHeader,
        chunk: &pb::PayloadChunk,
    ) -> Result<Option<(i64, Vec<u8>)>> {
        let id = header.id.unwrap_or(0);
        let buf = self.0.entry(id).or_default();
        if let Some(body) = &chunk.body {
            if buf.len() + body.len() > MAX_BYTES_PAYLOAD {
                return Err(Error::Protocol("oversized Quick Share payload".into()));
            }
            buf.extend_from_slice(body);
        }
        if chunk.flags.unwrap_or(0) & pb::LAST_CHUNK != 0 {
            Ok(self.0.remove(&id).map(|b| (id, b)))
        } else {
            Ok(None)
        }
    }
}

/// A Quick Share device as the host sees it. The key agreement is anonymous:
/// the only check is the four-digit code both screens show.
pub(crate) fn peer_from(endpoint_id: &str, endpoint_info: &[u8]) -> ExternalPeer {
    let (kind, name) =
        advert::parse_endpoint_info(endpoint_info).unwrap_or((DeviceKind::Unknown, None));
    ExternalPeer {
        protocol: ProtocolId::QuickShare,
        key: endpoint_id.to_owned(),
        name: name.unwrap_or_else(|| format!("Quick Share {endpoint_id}")),
        kind,
        model: None,
        caps: super::CAPS,
        auth: PeerAuth::CompareCode,
    }
}

// ------------------------------------------------------------------ receive

struct IncomingFile {
    name: String,
    size: u64,
    writer: Option<Box<dyn AsyncWrite + Send + Unpin>>,
    written: u64,
    done: bool,
}

struct IncomingText {
    url: bool,
    done: bool,
}

type Decision = Pin<Box<dyn Future<Output = Option<Box<dyn IncomingSink>>> + Send>>;

/// Handle one incoming connection (we are the receiver).
pub(crate) async fn receive(
    shared: Arc<Shared>,
    tcp: TcpStream,
    _remote: SocketAddr,
) -> Result<()> {
    let _ = tcp.set_nodelay(true);
    let (mut rd, mut wr) = tcp.into_split();

    let handshake = async {
        let first = match read_frame(&mut rd).await {
            Ok(f) => f,
            // Windows probes reachability by connecting and closing at once.
            Err(Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        };
        let request = pb::OfflineFrame::decode(first.as_slice())
            .ok()
            .and_then(|f| f.v1)
            .filter(|v1| v1.r#type == Some(pb::offline_type::CONNECTION_REQUEST))
            .and_then(|v1| v1.connection_request)
            .ok_or_else(|| Error::Protocol("expected a ConnectionRequest".into()))?;
        let client_init = read_frame(&mut rd).await?;
        let server = ServerHandshake::new(client_init)?;
        write_frame(&mut wr, server.server_init()).await?;
        let client_finished = read_frame(&mut rd).await?;
        let keys = server.finish(&client_finished)?;
        write_frame(&mut wr, &connection_response()).await?;
        let response = read_frame(&mut rd).await?;
        let ok = pb::OfflineFrame::decode(response.as_slice())
            .ok()
            .and_then(|f| f.v1)
            .is_some_and(|v1| v1.r#type == Some(pb::offline_type::CONNECTION_RESPONSE));
        if !ok {
            return Err(Error::Protocol(
                "expected the peer's ConnectionResponse".into(),
            ));
        }
        Ok(Some((request, keys)))
    };
    let Some((request, keys)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
        .await
        .map_err(|_| Error::Protocol("handshake timed out".into()))??
    else {
        return Ok(());
    };

    let endpoint_id = request.endpoint_id.clone().unwrap_or_default();
    let peer = peer_from(
        &endpoint_id,
        request.endpoint_info.as_deref().unwrap_or_default(),
    );
    let pin = keys.pin();
    let mut writer = Writer {
        io: wr,
        channel: keys.channel(),
    };
    let mut frames = spawn_reader(rd, keys.channel());
    writer.send_bytes_payload(&paired_key_encryption()).await?;

    let mut sink: Option<Box<dyn IncomingSink>> = None;
    let result = receive_loop(&shared, &mut writer, &mut frames, peer, pin, &mut sink).await;
    let _ = writer.send(&disconnection()).await;
    match (result, sink) {
        (Ok(true), Some(sink)) => Ok(sink.finish().await?),
        (Ok(_), Some(sink)) => {
            sink.fail("cancelled").await;
            Ok(())
        }
        (Ok(_), None) => Ok(()),
        (Err(err), Some(sink)) => {
            sink.fail(&err.to_string()).await;
            Err(err)
        }
        (Err(err), None) => Err(err),
    }
}

/// Returns whether everything arrived. `false` means the transfer was
/// declined, cancelled, or the sender went away before introducing it.
async fn receive_loop<W: AsyncWrite + Unpin>(
    shared: &Arc<Shared>,
    writer: &mut Writer<W>,
    frames: &mut mpsc::Receiver<Result<pb::OfflineV1Frame>>,
    peer: ExternalPeer,
    pin: String,
    sink: &mut Option<Box<dyn IncomingSink>>,
) -> Result<bool> {
    let mut bytes = BytesPayloads::default();
    let mut files: HashMap<i64, IncomingFile> = HashMap::new();
    let mut texts: HashMap<i64, IncomingText> = HashMap::new();
    let mut introduced = false;
    let mut pending: Option<Decision> = None;
    let mut deadline = None;
    // Cancelled by the local user once a sink exists.
    let mut user_cancel = CancellationToken::new();

    loop {
        let frame = tokio::select! {
            _ = shared.stop.cancelled() => {
                cancel_payloads(writer, unfinished(&files)).await;
                return Ok(false);
            }
            _ = user_cancel.cancelled() => {
                cancel_payloads(writer, unfinished(&files)).await;
                return Ok(false);
            }
            decision = async { pending.as_mut().expect("guarded").await }, if pending.is_some() => {
                pending = None;
                deadline = None;
                let accepted = decision.is_some();
                writer.send_bytes_payload(&sharing_response(accepted)).await?;
                let Some(mut accepted_sink) = decision else {
                    return Ok(false);
                };
                user_cancel = accepted_sink.cancelled();
                shared.known.remember(&peer.key, &peer.name);
                for f in files.values_mut() {
                    f.writer = Some(accepted_sink.file(&components(&f.name), Some(f.size)).await?);
                }
                *sink = Some(accepted_sink);
                if files.is_empty() && texts.is_empty() {
                    return Ok(true);
                }
                continue;
            }
            _ = async { tokio::time::sleep_until(deadline.expect("guarded")).await }, if deadline.is_some() => {
                writer.send_bytes_payload(&sharing_response(false)).await?;
                return Ok(false);
            }
            frame = frames.recv() => frame,
        };
        let frame = match frame {
            Some(Ok(f)) => f,
            Some(Err(err)) => {
                if !introduced {
                    return Ok(false);
                }
                return Err(err);
            }
            None => {
                return if introduced {
                    Err(Error::Protocol("connection closed".into()))
                } else {
                    Ok(false)
                };
            }
        };
        match frame.r#type {
            Some(pb::offline_type::KEEP_ALIVE) => {
                if !frame.keep_alive.and_then(|k| k.ack).unwrap_or(false) {
                    writer.send(&keep_alive_ack()).await?;
                }
                continue;
            }
            Some(pb::offline_type::DISCONNECTION) => {
                if !introduced || sink.is_none() {
                    return Ok(false);
                }
                return Err(Error::Protocol("the sender disconnected".into()));
            }
            Some(pb::offline_type::PAYLOAD_TRANSFER) => {}
            _ => continue,
        }
        let Some(pt) = frame.payload_transfer else {
            continue;
        };
        let header = pt.payload_header.unwrap_or_default();
        let payload_id = header.id.unwrap_or(0);

        if pt.packet_type == Some(pb::packet_type::CONTROL) {
            let event = pt.control_message.and_then(|c| c.event);
            if matches!(
                event,
                Some(pb::control_event::PAYLOAD_CANCELED) | Some(pb::control_event::PAYLOAD_ERROR)
            ) {
                return if sink.is_some() {
                    Err(Error::Protocol("cancelled by the sender".into()))
                } else {
                    Ok(false)
                };
            }
            continue;
        }
        let chunk = pt.payload_chunk.unwrap_or_default();
        match header.r#type {
            Some(pb::payload_type::BYTES) => {
                let Some((id, data)) = bytes.feed(&header, &chunk)? else {
                    continue;
                };
                if let Some(slot) = texts.get_mut(&id) {
                    let Some(sink) = sink.as_mut() else {
                        return Err(Error::Protocol("text before acceptance".into()));
                    };
                    if slot.done {
                        continue;
                    }
                    slot.done = true;
                    let text = String::from_utf8_lossy(&data).into_owned();
                    if slot.url && is_web_link(&text) {
                        sink.link(text.trim().to_owned()).await?;
                    } else {
                        sink.text(text).await?;
                    }
                    writer
                        .send(&control_frame(
                            id,
                            pb::control_event::PAYLOAD_RECEIVED_ACK,
                            data.len() as i64,
                        ))
                        .await?;
                } else if let Ok(frame) = pb::SharingFrame::decode(data.as_slice()) {
                    let Some(v1) = frame.v1 else { continue };
                    match v1.r#type {
                        Some(pb::sharing_type::PAIRED_KEY_ENCRYPTION) => {
                            writer.send_bytes_payload(&paired_key_result()).await?;
                        }
                        Some(pb::sharing_type::INTRODUCTION) if !introduced => {
                            introduced = true;
                            if !shared.discoverable() {
                                writer.send_bytes_payload(&sharing_response(false)).await?;
                                return Ok(false);
                            }
                            let intro = v1.introduction.unwrap_or_default();
                            for meta in &intro.file_metadata {
                                let mut name = meta.name.clone().unwrap_or_else(|| "file".into());
                                if let Some(parent) =
                                    meta.parent_folder.as_deref().filter(|p| !p.is_empty())
                                {
                                    name = format!("{parent}/{name}");
                                }
                                let size = meta.size.unwrap_or(0).max(0) as u64;
                                let duplicate = files
                                    .insert(
                                        meta.payload_id.unwrap_or(0),
                                        IncomingFile {
                                            name,
                                            size,
                                            writer: None,
                                            written: 0,
                                            done: false,
                                        },
                                    )
                                    .is_some();
                                if duplicate {
                                    return Err(Error::Protocol(
                                        "two files with one payload ID".into(),
                                    ));
                                }
                            }
                            for meta in &intro.text_metadata {
                                let id = meta.payload_id.unwrap_or(0);
                                if files.contains_key(&id) || texts.contains_key(&id) {
                                    return Err(Error::Protocol(
                                        "two items with one payload ID".into(),
                                    ));
                                }
                                texts.insert(
                                    id,
                                    IncomingText {
                                        url: meta.r#type == Some(pb::TEXT_TYPE_URL),
                                        done: false,
                                    },
                                );
                            }
                            if files.is_empty() && texts.is_empty() {
                                writer.send_bytes_payload(&sharing_response(false)).await?;
                                return Ok(false);
                            }
                            let mut items: Vec<_> = {
                                let mut sorted: Vec<_> = intro
                                    .file_metadata
                                    .iter()
                                    .filter_map(|m| files.get(&m.payload_id.unwrap_or(0)))
                                    .map(|f| (f.name.as_str(), f.size))
                                    .collect();
                                sorted.dedup();
                                summarize(sorted)
                            };
                            let titles: Vec<String> = intro
                                .text_metadata
                                .iter()
                                .map(|t| t.text_title.clone().unwrap_or_default())
                                .collect();
                            items.extend(titles.iter().map(|t| text_item(t)));
                            let request = ExternalIncoming {
                                protocol: ProtocolId::QuickShare,
                                key: peer.key.clone(),
                                items,
                                text_preview: titles.first().cloned(),
                                thumbnail: None,
                                auth: PeerAuth::CompareCode,
                                verification_code: Some(pin.clone()),
                                identity_changed: false,
                            };
                            shared.host.peer_found(peer.clone());
                            let host = shared.host.clone();
                            pending = Some(Box::pin(async move { host.incoming(request).await }));
                            deadline =
                                Some(tokio::time::Instant::now() + shared.config.offer_timeout);
                        }
                        _ => {}
                    }
                }
            }
            Some(pb::payload_type::FILE) => {
                if sink.is_none() {
                    return Err(Error::Protocol("file data before acceptance".into()));
                }
                let Some(f) = files.get_mut(&payload_id) else {
                    return Err(Error::Protocol("data for an unknown file".into()));
                };
                if f.done {
                    continue;
                }
                let out = f.writer.as_mut().expect("opened on accept");
                if let Some(body) = chunk.body.as_deref().filter(|b| !b.is_empty()) {
                    if chunk.offset.unwrap_or(-1) != f.written as i64 {
                        return Err(Error::Protocol("file chunk out of order".into()));
                    }
                    if f.written + body.len() as u64 > f.size {
                        return Err(Error::Protocol(format!(
                            "{} is larger than announced",
                            f.name
                        )));
                    }
                    out.write_all(body).await?;
                    f.written += body.len() as u64;
                }
                let last = chunk.flags.unwrap_or(0) & pb::LAST_CHUNK != 0;
                if last || f.written == f.size {
                    if f.written != f.size {
                        return Err(Error::Protocol(format!("{} ended early", f.name)));
                    }
                    if let Some(mut out) = f.writer.take() {
                        out.flush().await?;
                        out.shutdown().await?;
                    }
                    f.done = true;
                    writer
                        .send(&control_frame(
                            payload_id,
                            pb::control_event::PAYLOAD_RECEIVED_ACK,
                            f.written as i64,
                        ))
                        .await?;
                }
            }
            _ => {}
        }
        if sink.is_some() && files.values().all(|f| f.done) && texts.values().all(|t| t.done) {
            return Ok(true);
        }
    }
}

/// Payload IDs of the files still in flight.
fn unfinished(files: &HashMap<i64, IncomingFile>) -> Vec<i64> {
    files
        .iter()
        .filter(|(_, f)| !f.done)
        .map(|(id, _)| *id)
        .collect()
}

/// Tell the sender we cancel these payloads.
async fn cancel_payloads<W: AsyncWrite + Unpin>(writer: &mut Writer<W>, ids: Vec<i64>) {
    for id in ids {
        let _ = writer
            .send(&control_frame(id, pb::control_event::PAYLOAD_CANCELED, 0))
            .await;
    }
}

// --------------------------------------------------------------------- send

fn file_type_for(name: &str) -> i32 {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("jpg" | "jpeg" | "png" | "gif" | "webp" | "heic") => pb::file_type::IMAGE,
        Some("mp4" | "mov" | "mkv") => pb::file_type::VIDEO,
        Some("mp3" | "wav" | "flac" | "m4a") => pb::file_type::AUDIO,
        Some("apk") => pb::file_type::ANDROID_APP,
        Some("pdf" | "doc" | "docx" | "txt") => pb::file_type::DOCUMENT,
        _ => pb::file_type::UNKNOWN,
    }
}

/// Wait for a sharing-layer frame of type `want`, answering keep-alives.
async fn wait_sharing<W: AsyncWrite + Unpin>(
    writer: &mut Writer<W>,
    frames: &mut mpsc::Receiver<Result<pb::OfflineV1Frame>>,
    bytes: &mut BytesPayloads,
    want: i32,
) -> Result<pb::SharingV1Frame> {
    loop {
        let frame = frames
            .recv()
            .await
            .ok_or_else(|| Error::Protocol("connection closed".into()))??;
        match frame.r#type {
            Some(pb::offline_type::KEEP_ALIVE) => {
                if !frame.keep_alive.and_then(|k| k.ack).unwrap_or(false) {
                    writer.send(&keep_alive_ack()).await?;
                }
            }
            Some(pb::offline_type::DISCONNECTION) => {
                return Err(Error::Protocol("the receiver disconnected".into()));
            }
            Some(pb::offline_type::PAYLOAD_TRANSFER) => {
                let Some(pt) = frame.payload_transfer else {
                    continue;
                };
                if pt.packet_type != Some(pb::packet_type::DATA) {
                    continue;
                }
                let header = pt.payload_header.unwrap_or_default();
                let chunk = pt.payload_chunk.unwrap_or_default();
                if let Some((_, data)) = bytes.feed(&header, &chunk)?
                    && let Some(v1) = pb::SharingFrame::decode(data.as_slice())
                        .ok()
                        .and_then(|f| f.v1)
                    && v1.r#type == Some(want)
                {
                    return Ok(v1);
                }
            }
            _ => {}
        }
    }
}

/// Send `offer` to the device at `addr`.
pub(crate) async fn send(
    shared: Arc<Shared>,
    addr: SocketAddr,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let (files, texts) = expand(&offer, MAX_FILES)?;
    let files: Vec<(i64, OutFile)> = files
        .into_iter()
        .map(|f| (random_payload_id(), f))
        .collect();
    let cancel = ctl.cancelled();
    let flow = send_flow(&shared, addr, &files, &texts, &*ctl);
    let result = tokio::select! {
        _ = cancel.cancelled() => Err(Error::Cancelled),
        _ = shared.stop.cancelled() => Err(Error::Cancelled),
        r = flow => r,
    };
    match result {
        Ok(()) => Ok(SendOutcome::Done),
        Err(Error::Declined) => Ok(SendOutcome::Declined),
        Err(Error::Cancelled) => Ok(SendOutcome::Cancelled),
        Err(err) => Err(err),
    }
}

async fn send_flow(
    shared: &Shared,
    addr: SocketAddr,
    files: &[(i64, OutFile)],
    texts: &[String],
    ctl: &dyn TransferCtl,
) -> Result<()> {
    let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect(addr))
        .await
        .map_err(|_| Error::Protocol(format!("connecting to {addr} timed out")))??;
    let _ = tcp.set_nodelay(true);
    let (mut rd, mut wr) = tcp.into_split();
    let (name, endpoint_info) = shared.announced();

    let handshake = async {
        let request = offline(pb::OfflineV1Frame {
            r#type: Some(pb::offline_type::CONNECTION_REQUEST),
            connection_request: Some(pb::ConnectionRequestFrame {
                endpoint_id: Some(shared.endpoint_id.clone()),
                endpoint_name: Some(name),
                endpoint_info: Some(endpoint_info),
                mediums: vec![pb::MEDIUM_WIFI_LAN],
                ..Default::default()
            }),
            ..Default::default()
        });
        write_frame(&mut wr, &request).await?;
        let client = ClientHandshake::new()?;
        write_frame(&mut wr, client.client_init()).await?;
        let server_init = read_frame(&mut rd).await?;
        let (finished, keys) = client.finish(&server_init)?;
        write_frame(&mut wr, &finished).await?;
        write_frame(&mut wr, &connection_response()).await?;
        let response = read_frame(&mut rd).await?;
        let ok = pb::OfflineFrame::decode(response.as_slice())
            .ok()
            .and_then(|f| f.v1)
            .is_some_and(|v1| v1.r#type == Some(pb::offline_type::CONNECTION_RESPONSE));
        if !ok {
            return Err(Error::Protocol(
                "expected the receiver's ConnectionResponse".into(),
            ));
        }
        Ok(keys)
    };
    let keys = tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake)
        .await
        .map_err(|_| Error::Protocol("handshake timed out".into()))??;
    ctl.verification_code(&keys.pin());

    let mut writer = Writer {
        io: wr,
        channel: keys.channel(),
    };
    let mut frames = spawn_reader(rd, keys.channel());
    let mut bytes = BytesPayloads::default();

    writer.send_bytes_payload(&paired_key_encryption()).await?;
    wait_sharing(
        &mut writer,
        &mut frames,
        &mut bytes,
        pb::sharing_type::PAIRED_KEY_ENCRYPTION,
    )
    .await?;
    writer.send_bytes_payload(&paired_key_result()).await?;
    wait_sharing(
        &mut writer,
        &mut frames,
        &mut bytes,
        pb::sharing_type::PAIRED_KEY_RESULT,
    )
    .await?;

    let text_ids: Vec<i64> = texts.iter().map(|_| random_payload_id()).collect();
    let intro = pb::IntroductionFrame {
        file_metadata: files
            .iter()
            .enumerate()
            .map(|(i, (id, f))| pb::FileMetadata {
                name: Some(f.base_name().to_owned()),
                r#type: Some(file_type_for(&f.name)),
                payload_id: Some(*id),
                size: Some(f.size as i64),
                mime_type: Some(crate::mime_for(&f.name).into()),
                id: Some(i as i64 + 1),
                parent_folder: f.parent().map(str::to_owned),
            })
            .collect(),
        text_metadata: texts
            .iter()
            .zip(&text_ids)
            .enumerate()
            .map(|(i, (t, id))| pb::TextMetadata {
                text_title: Some(t.chars().take(64).collect()),
                r#type: Some(if is_web_link(t) {
                    pb::TEXT_TYPE_URL
                } else {
                    pb::TEXT_TYPE_TEXT
                }),
                payload_id: Some(*id),
                size: Some(t.len() as i64),
                id: Some((files.len() + i) as i64 + 1),
            })
            .collect(),
        start_transfer: Some(true),
    };
    writer
        .send_bytes_payload(&sharing(pb::SharingV1Frame {
            r#type: Some(pb::sharing_type::INTRODUCTION),
            introduction: Some(intro),
            ..Default::default()
        }))
        .await?;
    ctl.waiting();
    // The receiver's user decides; keep-alives continue meanwhile.
    let response = tokio::time::timeout(
        DECISION_TIMEOUT,
        wait_sharing(
            &mut writer,
            &mut frames,
            &mut bytes,
            pb::sharing_type::RESPONSE,
        ),
    )
    .await
    .map_err(|_| Error::Protocol("the receiver did not answer".into()))??;
    if response.connection_response.and_then(|r| r.status) != Some(pb::sharing_status::ACCEPT) {
        return Err(Error::Declined);
    }

    let mut sent = 0u64;
    for (text, id) in texts.iter().zip(&text_ids) {
        writer
            .send_bytes_payload_with_id(*id, text.as_bytes())
            .await?;
        sent += text.len() as u64;
        ctl.progress(sent);
    }
    let mut buf = vec![0u8; CHUNK];
    for (id, f) in files {
        let mut file = tokio::fs::File::open(&f.path).await?;
        let header = pb::PayloadHeader {
            id: Some(*id),
            r#type: Some(pb::payload_type::FILE),
            total_size: Some(f.size as i64),
            file_name: Some(f.base_name().to_owned()),
            parent_folder: f.parent().map(str::to_owned),
            ..Default::default()
        };
        let mut offset = 0u64;
        loop {
            // Did the receiver cancel?
            while let Ok(frame) = frames.try_recv() {
                let frame = frame?;
                if let Some(pt) = frame.payload_transfer {
                    let event = pt.control_message.and_then(|c| c.event);
                    if matches!(
                        event,
                        Some(pb::control_event::PAYLOAD_CANCELED)
                            | Some(pb::control_event::PAYLOAD_ERROR)
                    ) {
                        return Err(Error::Protocol("the receiver cancelled".into()));
                    }
                }
                if frame.r#type == Some(pb::offline_type::DISCONNECTION) {
                    return Err(Error::Protocol("the receiver disconnected".into()));
                }
                if frame.r#type == Some(pb::offline_type::KEEP_ALIVE)
                    && !frame.keep_alive.and_then(|k| k.ack).unwrap_or(false)
                {
                    writer.send(&keep_alive_ack()).await?;
                }
            }
            let n = file.read(&mut buf).await?;
            let last = n == 0;
            if offset + n as u64 > f.size {
                return Err(Error::Protocol(format!("{} grew while sending", f.name)));
            }
            writer
                .send(&payload_frame(
                    header.clone(),
                    pb::PayloadChunk {
                        flags: Some(if last { pb::LAST_CHUNK } else { 0 }),
                        offset: Some(offset as i64),
                        body: Some(buf[..n].to_vec()),
                    },
                ))
                .await?;
            offset += n as u64;
            sent += n as u64;
            if n > 0 {
                ctl.progress(sent);
            }
            if last {
                break;
            }
        }
    }
    // Wait for the acknowledgement of the last payload, then say goodbye.
    let last_id = files
        .last()
        .map(|(id, _)| *id)
        .or_else(|| text_ids.last().copied());
    if let Some(last_id) = last_id {
        let wait_ack = async {
            while let Some(frame) = frames.recv().await {
                let frame = frame?;
                if let Some(pt) = frame.payload_transfer {
                    let acked = pt.packet_type == Some(pb::packet_type::CONTROL)
                        && pt.payload_header.and_then(|h| h.id) == Some(last_id)
                        && pt.control_message.and_then(|c| c.event)
                            == Some(pb::control_event::PAYLOAD_RECEIVED_ACK);
                    if acked {
                        break;
                    }
                }
            }
            Ok::<_, Error>(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(30), wait_ack).await;
    }
    let _ = writer.send(&disconnection()).await;
    Ok(())
}
