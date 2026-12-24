// SPDX-License-Identifier: GPL-3.0-only
// Portions Copyright (c) 2026 anDrop contributors (TakeruF/androp 5c808fc).
//! Xiaomi's "Express" file transfer inside a Lyra session, after anDrop's
//! `lyra_express.py`, `lyra_lane.py` and `lyra_receiver.py`
//! (TakeruF/androp, GPL-3.0-only), rewritten in Rust.
//!
//! The two sides talk in *events* (Express choices). When we send, events
//! travel as proxy frames inside the session; when the phone sends, it opens
//! a second KCP link (the *lane*) with a key of its own. The receiver picks
//! a fresh AES-128-GCM key and a TCP port; file data goes over TCP in
//! sealed blocks of up to 256 KiB.
//!
//! 1. receiver → hello (TCP port, data key, lane count)
//! 2. sender → invitation (file list), in business parts; receiver → answer
//! 3. per file: sender → stream header; receiver → mode; blocks; receiver → done
//! 4. sender → finish; receiver → answer

use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use freedrop_core::external::{IncomingSink, SendOutcome, TransferCtl};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use zeroize::Zeroizing;

use super::link::{CONV, KcpLink};
use super::session::{Control, LOCAL, MEDIUM_LAN, Session};
use super::wire::{self, Fields, Msg, Row, choice, data, fail, flag, number, offset, require};
use crate::{Error, Result, random_bytes};

pub const MAX_FILES: usize = 256;
const BLOCK: usize = 262_144;
const BUSINESS_PART: usize = 992;
const MAX_BUSINESS: usize = 1 << 20;
const EVENT_TIMEOUT: Duration = Duration::from_secs(8);
/// How long the phone's user has to answer.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(90);
const SEND_ACTION: &[u8] = b"android.intent.action.SEND";

/// One way of exchanging events.
#[async_trait]
pub trait Events: Send + Sync {
    async fn post(&self, event: Vec<u8>) -> Result<()>;
    async fn event(&self, expected: u16, timeout: Duration) -> Result<Row>;
    /// Wait until what was posted got through (before hanging up).
    async fn drain(&self);
}

/// Events as proxy frames inside the session (when we send).
pub struct Proxy<'a> {
    pub session: &'a Session,
    pub channel: u32,
}

#[async_trait]
impl Events for Proxy<'_> {
    async fn post(&self, event: Vec<u8>) -> Result<()> {
        let mut body = self.channel.to_be_bytes().to_vec();
        body.extend_from_slice(&[0x82, 0x38]);
        body.extend_from_slice(&((event.len() + 8) as u16).to_be_bytes());
        body.extend_from_slice(&[0, 0, 0, 1]);
        body.extend_from_slice(&event);
        self.session.proxy_write(1, &body)
    }

    async fn event(&self, expected: u16, timeout: Duration) -> Result<Row> {
        let body = self.session.proxy_read(1, timeout).await?;
        let u16_at = |i: usize| u16::from_be_bytes([body[i], body[i + 1]]);
        require(
            body.len() >= 12
                && body[4] == 0x82
                && (u16_at(6), u16_at(8), u16_at(10)) == ((body.len() - 4) as u16, 0, 1),
            "rtm_header",
        )?;
        Row::parse(&body[12..], expected)
    }

    async fn drain(&self) {
        self.session.control.drain().await;
    }
}

/// Events on a lane of their own (when the phone sends).
pub struct Lane {
    pub control: Control,
    key: Zeroizing<Vec<u8>>,
}

#[async_trait]
impl Events for Lane {
    async fn post(&self, event: Vec<u8>) -> Result<()> {
        let sealed = wire::seal(&self.key, &choice(1, &[data(0, &event)]));
        let mut frame = vec![0x82, 0x58];
        frame.extend_from_slice(&((sealed.len() + 8) as u16).to_be_bytes());
        frame.extend_from_slice(&1u32.to_be_bytes());
        frame.extend_from_slice(&sealed);
        self.control.write(frame)
    }

    async fn event(&self, expected: u16, timeout: Duration) -> Result<Row> {
        let mut assembled = Vec::new();
        let (mut index, mut total) = (0u16, 1u16);
        let deadline = tokio::time::Instant::now() + timeout;
        while index < total {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let packet = self.control.read(left).await?;
            require(packet.len() >= 36 && packet[0] == 0x82, "lane_header")?;
            let at = (packet[1] & 15) as usize;
            require(at == 4 || at == 8, "lane_offset")?;
            let (position, count) = if at == 8 {
                (
                    u16::from_be_bytes([packet[4], packet[5]]),
                    u16::from_be_bytes([packet[6], packet[7]]),
                )
            } else {
                (0, 1)
            };
            if index == 0 {
                total = count;
            }
            require(
                position == index && count == total && (1..=128).contains(&count),
                "lane_fragment",
            )?;
            let plain = wire::open(&self.key, &packet[at..])?;
            require(
                !plain.is_empty() && assembled.len() + plain.len() <= MAX_BUSINESS,
                "lane_size",
            )?;
            assembled.extend_from_slice(&plain);
            index += 1;
        }
        Row::parse(Row::parse(&assembled, 1)?.value(0, 5)?, expected)
    }

    async fn drain(&self) {
        self.control.drain().await;
    }
}

fn kcp_push_header(packet: &[u8]) -> Option<(u32, u8, u8, u32, u32, usize)> {
    if packet.len() < 24 {
        return None;
    }
    let le = |i: usize| u32::from_le_bytes(packet[i..i + 4].try_into().unwrap());
    Some((le(0), packet[4], packet[5], le(12), le(16), le(20) as usize))
}

/// Our side of the lane the phone asks for when it sends to us.
pub async fn accept_lane(session: &Session) -> Result<Lane> {
    let packet = session.control.read(EVENT_TIMEOUT).await?;
    require(
        packet.len() >= 50 && packet[..2] == [wire::PORT, 4] && packet[4..6] == [1, 1],
        "port_packet",
    )?;
    let request = wire::open(session.key()?, &packet[6..])?;
    require(
        request.len() >= 16
            && request[..4] == [0x10, 0, 2, 0x10]
            && u16::from_be_bytes([request[4], request[5]]) as usize == request.len(),
        "port_request",
    )?;
    let info = Fields::parse(&request[16..])?;
    let key = info
        .bytes(4)
        .filter(|k| k.len() == 32)
        .ok_or_else(|| fail("port_key_length"))?;
    let id = info
        .int(1)
        .filter(|r| *r != 0)
        .ok_or_else(|| fail("port_request_id"))?;
    require(info.int(2).unwrap_or(1) == 1, "port_version")?;
    if let Some(other) = info.int(3).filter(|c| *c != session.connection()) {
        // The sender may announce a second connection number; it must match
        // what it put in its (separately encrypted) service request.
        let inline = session
            .inline_port
            .as_deref()
            .filter(|i| !i.is_empty() && i.len() <= 96)
            .ok_or_else(|| fail("port_session"))?;
        let announced = Fields::parse(inline)?;
        require(
            announced.int(2).unwrap_or(1) == 1
                && announced.int(3) == Some(other)
                && announced.int(1) == Some(id)
                && announced.bytes(4) == Some(key),
            "port_conflict",
        )?;
    }
    let key = Zeroizing::new(key.to_vec());
    let udp = UdpSocket::bind(SocketAddr::new(session.control.local().ip(), 0)).await?;
    let token = (u32::from_be_bytes(random_bytes::<4>()) % 0x3fff_ffff) + 1;
    let reply = Msg::new()
        .int(1, id)
        .int(2, token as u64)
        .int(3, udp.local_addr()?.port() as u64)
        .int(5, 1)
        .build();
    let mut frame = vec![16, 0, 3, 16];
    frame.extend_from_slice(&((reply.len() + 16) as u16).to_be_bytes());
    frame.extend_from_slice(&[0; 10]);
    frame.extend_from_slice(&reply);
    let sealed = wire::seal(session.key()?, &frame);
    let mut out = vec![wire::PORT, 4];
    out.extend_from_slice(&((sealed.len() + 6) as u16).to_be_bytes());
    out.extend_from_slice(&[session.remote() as u8, 1]);
    out.extend_from_slice(&sealed);
    session.control.write(out)?;

    let phone = session.control.peer().ip();
    let mut buf = vec![0u8; 65_536];
    let (first, from) = tokio::time::timeout(Duration::from_secs(6), async {
        loop {
            let (n, from) = udp.recv_from(&mut buf).await?;
            if from.ip() != phone || from.port() < 1024 {
                continue;
            }
            let Some((conv, cmd, frg, sn, una, len)) = kcp_push_header(&buf[..n]) else {
                continue;
            };
            if (conv, cmd, frg, sn, una) != (CONV, 81, 0, 0, 0) || len > 256 || 24 + len > n {
                continue;
            }
            let ok = Row::parse(&buf[24..24 + len], 0)
                .and_then(|r| r.number(0))
                .is_ok_and(|t| t == token);
            if ok {
                return Ok::<_, Error>((buf[..n].to_vec(), from));
            }
        }
    })
    .await
    .map_err(|_| fail("lane_timeout"))??;
    let link = KcpLink::with_first(udp, from, Some(first));
    link.recv().await?; // the token, already checked
    link.send(choice(4, &[number(0, token), number(1, 0xff00)]))?;
    Ok(Lane {
        control: Control::new(link),
        key,
    })
}

/// Start the transfer we send (after [`Session::acknowledge`]): open the proxy.
pub async fn open_proxy(session: &Session) -> Result<Proxy<'_>> {
    session.proxy_write(
        5,
        &Msg::new()
            .int(1, 1)
            .int(2, LOCAL)
            .int(3, MEDIUM_LAN)
            .build(),
    )?;
    let reply = Fields::parse(&session.proxy_read(6, EVENT_TIMEOUT).await?)?;
    let channel = reply.int(2).filter(|c| *c > 0 && *c <= 0xffff_ffff);
    require(reply.int(3).unwrap_or(0) == 0, "proxy_rejected")?;
    Ok(Proxy {
        session,
        channel: channel.ok_or_else(|| fail("proxy_rejected"))? as u32,
    })
}

fn business_part(serial: u32, payload: &[u8], more: bool) -> Vec<u8> {
    choice(2, &[number(0, serial), data(1, payload), flag(2, more)])
}

fn business(serial: u32, kind: u64, body: &[u8]) -> Vec<u8> {
    business_part(
        serial,
        &Msg::new().int(1, kind).bytes(2, body).build(),
        false,
    )
}

fn task_id() -> Vec<u8> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next.to_string().into_bytes(),
            Err(seen) => last = seen,
        }
    }
}

/// A file we send.
#[derive(Clone, Debug)]
pub struct OutgoingFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub mime: String,
}

/// Why a receipt is not a yes.
enum Answer {
    Yes,
    No,
}

async fn receipt(
    events: &dyn Events,
    kind: u64,
    serial: u64,
    task: &[u8],
    timeout: Duration,
) -> Result<Answer> {
    let event = events.event(2, timeout).await?;
    require(event.value(2, 1)? == [0], "multipart")?;
    let response = Fields::parse(event.value(1, 5)?)?;
    require(response.int(1) == Some(kind), "business_phase")?;
    let result = response.sub(2)?;
    require(result.bytes(2).is_none_or(|t| t == task), "task_id")?;
    require(result.int(1) == Some(serial), "serial")?;
    Ok(if result.int(3).unwrap_or(0) == 0 {
        Answer::Yes
    } else {
        Answer::No
    })
}

/// Read up to a whole block (short only at the end of the file).
async fn read_block(file: &mut tokio::fs::File, want: usize) -> Result<Vec<u8>> {
    let mut block = vec![0u8; want];
    let mut filled = 0;
    while filled < want {
        let n = file.read(&mut block[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
    }
    block.truncate(filled);
    Ok(block)
}

/// Send `files` over `events`, starting from the receiver's hello.
/// `phone` is where the TCP data lanes go.
pub async fn send_on(
    events: &dyn Events,
    phone: IpAddr,
    sender_name: &str,
    app_id: &str,
    files: &[OutgoingFile],
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    require((1..=MAX_FILES).contains(&files.len()), "file_limit")?;
    let cancel = ctl.cancelled();
    let hello = events.event(1, EVENT_TIMEOUT).await?;
    let key = hello.value(4, 5)?.to_vec();
    let count = hello.value(5, 1)?;
    let port = hello.number(3)?;
    require(
        key.len() == 16
            && count.len() == 1
            && (1..=8).contains(&count[0])
            && (1024..=65535).contains(&port),
        "invalid_stream",
    )?;
    let mut lanes = Vec::new();
    for _ in 0..count[0] {
        let stream = tokio::time::timeout(
            Duration::from_secs(5),
            TcpStream::connect((phone, port as u16)),
        )
        .await
        .map_err(|_| fail("lane_timeout"))??;
        stream.set_nodelay(true)?;
        lanes.push(stream);
    }

    let task = task_id();
    let mut invitation = Msg::new()
        .int(1, 1)
        .bytes(2, sender_name.as_bytes())
        .bytes(3, &task);
    for (i, file) in files.iter().enumerate() {
        let info = Msg::new()
            .bytes(1, file.name.as_bytes())
            .int(2, file.size)
            .bytes(3, (i + 1).to_string().as_bytes())
            .bytes(5, file.mime.as_bytes())
            .build();
        invitation = invitation.bytes(5, &info);
    }
    let invitation = invitation
        .bytes(7, SEND_ACTION)
        .bytes(10, app_id.as_bytes())
        .build();
    let payload = Msg::new().int(1, 1).bytes(2, &invitation).build();
    let parts: Vec<&[u8]> = payload.chunks(BUSINESS_PART).collect();
    require(parts.len() <= 128, "file_limit")?;
    for (i, part) in parts.iter().enumerate() {
        events
            .post(business_part(1, part, i + 1 < parts.len()))
            .await?;
    }
    ctl.waiting();
    let answer = tokio::select! {
        answer = receipt(events, 2, 1, &task, ANSWER_TIMEOUT) => answer?,
        _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
    };
    if let Answer::No = answer {
        return Ok(SendOutcome::Declined);
    }

    let mut done = 0u64;
    let mut turn = 0usize;
    ctl.progress(0);
    for (i, file) in files.iter().enumerate() {
        let stream = (i + 1) as u32;
        let identity = stream.to_string();
        let mut source = tokio::fs::File::open(&file.path).await?;
        events
            .post(choice(
                3,
                &[
                    number(0, 0),
                    number(1, stream),
                    offset(2, file.size),
                    data(3, b""),
                    data(4, file.name.as_bytes()),
                    data(5, identity.as_bytes()),
                ],
            ))
            .await?;
        let mode = events.event(4, EVENT_TIMEOUT).await?;
        let parallel = mode.number(2)?;
        require(
            mode.number(1)? == stream && matches!(parallel, 1 | 2),
            "stream_mode",
        )?;
        let mut position = 0u64;
        loop {
            let want = BLOCK.min((file.size - position) as usize);
            let block = read_block(&mut source, want).await?;
            require(block.len() == want, "changed")?;
            let lane = if parallel == 2 { turn % lanes.len() } else { 0 };
            turn += 1;
            let packet = wire::chunk(&key, position, &block, stream);
            tokio::select! {
                written = tokio::time::timeout(Duration::from_secs(10), lanes[lane].write_all(&packet)) => {
                    written.map_err(|_| fail("lane_timeout"))??;
                }
                _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
            }
            if block.is_empty() {
                break;
            }
            position += block.len() as u64;
            ctl.progress(done + position);
        }
        let result = events.event(5, Duration::from_secs(30)).await?;
        require(
            result.number(1)? == stream && result.number(2)? == 1,
            "stream_failed",
        )?;
        done += file.size;
    }
    events
        .post(business(
            2,
            7,
            &Msg::new().int(1, 2).bytes(2, &task).build(),
        ))
        .await?;
    let wait = Duration::from_secs(60 + done / (16 << 20)).min(Duration::from_secs(300));
    match receipt(events, 8, 2, &task, wait).await? {
        Answer::Yes => Ok(SendOutcome::Done),
        Answer::No => Err(fail("not_saved")),
    }
}

/// What the phone offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IncomingFile {
    pub name: String,
    pub size: u64,
    pub id: Vec<u8>,
    pub digest: Option<String>,
    pub mime: Option<String>,
}

fn manifest(offer: &Fields) -> Result<Vec<IncomingFile>> {
    let entries = offer.all(5);
    require((1..=MAX_FILES).contains(&entries.len()), "file_count")?;
    let mut files: Vec<IncomingFile> = Vec::new();
    for raw in entries {
        let entry = Fields::parse_with(raw, MAX_BUSINESS, &[])?;
        let name = entry
            .bytes(1)
            .filter(|n| !n.is_empty() && n.len() <= 240)
            .and_then(|n| std::str::from_utf8(n).ok())
            .ok_or_else(|| fail("file_name"))?
            .to_string();
        let size = entry.int(2).unwrap_or(0);
        require(size <= i64::MAX as u64, "invalid_size")?;
        let id = entry
            .bytes(3)
            .filter(|i| !i.is_empty() && i.len() <= 256)
            .ok_or_else(|| fail("file_id"))?
            .to_vec();
        require(files.iter().all(|f| f.id != id), "duplicate_file_id")?;
        let digest = match entry.bytes(4) {
            None | Some([]) => None,
            Some(d) if d.len() == 64 && d.iter().all(u8::is_ascii_hexdigit) => {
                Some(String::from_utf8_lossy(d).to_ascii_lowercase())
            }
            Some(_) => return Err(fail("digest")),
        };
        let mime = entry
            .bytes(5)
            .map(|m| String::from_utf8_lossy(m).into_owned());
        files.push(IncomingFile {
            name,
            size,
            id,
            digest,
            mime,
        });
    }
    Ok(files)
}

struct Inbox<'a> {
    events: &'a dyn Events,
    serial: u32,
}

impl Inbox<'_> {
    async fn request(&self, kind: u64, timeout: Duration) -> Result<Fields> {
        let mut parts = Vec::new();
        let mut serial = None;
        for _ in 0..128 {
            let event = self.events.event(2, timeout).await?;
            let sequence = event.number(0)?;
            let more = event.value(2, 1)?;
            let piece = event.value(1, 5)?;
            require(
                serial.is_none_or(|s| s == sequence)
                    && (more == [0] || more == [1])
                    && !piece.is_empty()
                    && parts.len() + piece.len() <= MAX_BUSINESS,
                "multipart",
            )?;
            serial = Some(sequence);
            parts.extend_from_slice(piece);
            if more == [0] {
                let envelope = Fields::parse_with(&parts, MAX_BUSINESS, &[])?;
                require(envelope.int(1) == Some(kind), "business_request")?;
                let body = envelope.bytes(2).unwrap_or_default();
                return Fields::parse_with(body, MAX_BUSINESS, if kind == 1 { &[5] } else { &[] });
            }
        }
        Err(fail("too_many_parts"))
    }

    async fn respond(&mut self, kind: u64, request: &Fields, result: u64) -> Result<()> {
        let body = Msg::new()
            .int(1, request.int(1).unwrap_or(0))
            .int(3, result)
            .build();
        let payload = Msg::new().int(1, kind).bytes(2, &body).int(3, 1).build();
        self.events
            .post(choice(
                2,
                &[number(0, self.serial), data(1, &payload), flag(2, false)],
            ))
            .await?;
        self.serial += 1;
        Ok(())
    }

    async fn post_stream(&mut self, branch: u16, stream: u32) -> Result<()> {
        self.events
            .post(choice(
                branch,
                &[number(0, self.serial), number(1, stream), number(2, 1)],
            ))
            .await?;
        self.serial += 1;
        Ok(())
    }
}

async fn read_chunk(
    reader: &mut TcpStream,
    key: &[u8],
    stream: u32,
    position: u64,
    remaining: u64,
) -> Result<Vec<u8>> {
    let mut header = [0u8; 10];
    reader.read_exact(&mut header).await?;
    let length = u32::from_be_bytes(header[6..].try_into().unwrap()) as u64;
    require(
        (48..=remaining.min(4 << 20) + 1024).contains(&length),
        "block_length",
    )?;
    let mut packet = vec![0u8; length as usize];
    reader.read_exact(&mut packet).await?;
    wire::open_chunk(key, &packet, stream, position, remaining)
}

/// Receive over `events`: post the hello, take the offer, ask `approve`,
/// then write what arrives into the sink it returns. `local` is the address
/// to listen on for the data lane; `phone` the only address let in.
/// `Ok(false)` means declined.
pub async fn receive_on<F, Fut>(
    events: &dyn Events,
    local: IpAddr,
    phone: IpAddr,
    approve: F,
) -> Result<bool>
where
    F: FnOnce(Vec<IncomingFile>) -> Fut,
    Fut: std::future::Future<Output = Option<Box<dyn IncomingSink>>>,
{
    let listener = TcpListener::bind((local, 0)).await?;
    let port = listener.local_addr()?.port();
    let key = Zeroizing::new(random_bytes::<16>().to_vec());
    events
        .post(choice(
            1,
            &[
                number(0, 0),
                number(1, 1),
                number(2, 0),
                number(3, port as u32),
                data(4, &key),
                flag(5, true),
                flag(6, false),
            ],
        ))
        .await?;
    let mut inbox = Inbox { events, serial: 1 };
    let offer = inbox.request(1, Duration::from_secs(20)).await?;
    let task = offer
        .bytes(3)
        .filter(|t| !t.is_empty() && t.len() <= 256)
        .ok_or_else(|| fail("task_id"))?
        .to_vec();
    let files = manifest(&offer)?;
    let Some(mut sink) = approve(files.clone()).await else {
        inbox.respond(2, &offer, 1).await?;
        events.drain().await;
        return Ok(false);
    };
    let cancel = sink.cancelled();
    let result = async {
        inbox.respond(2, &offer, 0).await?;
        let (mut lane, from) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
            .await
            .map_err(|_| fail("lane_timeout"))??;
        require(from.ip() == phone, "lane_address")?;
        let mut remaining: Vec<&IncomingFile> = files.iter().collect();
        let mut streams = Vec::new();
        while !remaining.is_empty() {
            let row = inbox.events.event(3, EVENT_TIMEOUT).await?;
            let stream = row.number(1)?;
            let id = row.value(5, 5)?;
            let at = remaining.iter().position(|f| f.id == id);
            require(
                !streams.contains(&stream) && at.is_some(),
                "stream_manifest",
            )?;
            let file = remaining.remove(at.unwrap());
            let size = row.value(2, 4)?;
            require(
                size == file.size.to_be_bytes() || size == [0xff; 8],
                "stream_manifest",
            )?;
            if row.has(4) {
                let name = row.value(4, 5)?;
                require(
                    name.is_empty() || name == file.name.as_bytes(),
                    "stream_manifest",
                )?;
            }
            streams.push(stream);
            inbox.post_stream(4, stream).await?;
            let mut out = sink
                .file(std::slice::from_ref(&file.name), Some(file.size))
                .await?;
            let mut hasher = Sha256::new();
            let mut position = 0u64;
            loop {
                let block = tokio::time::timeout(
                    Duration::from_secs(15),
                    read_chunk(&mut lane, &key, stream, position, file.size - position),
                )
                .await
                .map_err(|_| fail("lane_timeout"))??;
                if block.is_empty() {
                    break;
                }
                hasher.update(&block);
                out.write_all(&block).await?;
                position += block.len() as u64;
            }
            out.shutdown().await?;
            drop(out);
            require(position == file.size, "short_file")?;
            if let Some(digest) = &file.digest {
                let got: String = hasher
                    .finalize()
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect();
                require(&got == digest, "digest")?;
            }
            inbox.post_stream(5, stream).await?;
        }
        let end = inbox.request(7, Duration::from_secs(20)).await?;
        require(end.bytes(2).is_none_or(|t| t == task), "task_id")?;
        Ok::<_, Error>(end)
    };
    let end = tokio::select! {
        end = result => end,
        _ = cancel.cancelled() => Err(fail("cancelled")),
    };
    match end {
        Ok(end) => {
            sink.finish().await?;
            inbox.respond(8, &end, 0).await?;
            events.drain().await;
            Ok(true)
        }
        Err(err) => {
            sink.fail(&err.to_string()).await;
            Err(err)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::xiaomi::session::tests::sessions;
    use std::sync::Mutex as StdMutex;
    use tokio_util::sync::CancellationToken;

    #[derive(Default)]
    pub(crate) struct Ctl {
        bytes: StdMutex<u64>,
        cancel: CancellationToken,
    }

    impl TransferCtl for Ctl {
        fn waiting(&self) {}
        fn progress(&self, bytes_done: u64) {
            *self.bytes.lock().unwrap() = bytes_done;
        }
        fn cancelled(&self) -> CancellationToken {
            self.cancel.clone()
        }
    }

    pub(crate) type Files = Arc<StdMutex<Vec<(String, Vec<u8>)>>>;

    #[derive(Clone, Default)]
    pub(crate) struct Received(pub Files, pub Arc<StdMutex<Option<bool>>>);

    pub(crate) struct Sink {
        pub got: Received,
        pub cancel: CancellationToken,
    }

    struct Writer(Received, String, Vec<u8>);

    impl tokio::io::AsyncWrite for Writer {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.2.extend_from_slice(buf);
            std::task::Poll::Ready(Ok(buf.len()))
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            let this = self.get_mut();
            this.0
                .0
                .lock()
                .unwrap()
                .push((this.1.clone(), std::mem::take(&mut this.2)));
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[async_trait]
    impl IncomingSink for Sink {
        async fn file(
            &mut self,
            path: &[String],
            _: Option<u64>,
        ) -> freedrop_core::Result<Box<dyn tokio::io::AsyncWrite + Send + Unpin>> {
            Ok(Box::new(Writer(
                self.got.clone(),
                path.join("/"),
                Vec::new(),
            )))
        }
        async fn text(&mut self, _: String) -> freedrop_core::Result<()> {
            Ok(())
        }
        async fn link(&mut self, _: String) -> freedrop_core::Result<()> {
            Ok(())
        }
        async fn finish(self: Box<Self>) -> freedrop_core::Result<()> {
            *self.got.1.lock().unwrap() = Some(true);
            Ok(())
        }
        async fn fail(self: Box<Self>, _: &str) {
            *self.got.1.lock().unwrap() = Some(false);
        }
        fn cancelled(&self) -> CancellationToken {
            self.cancel.clone()
        }
    }

    pub(crate) fn files(dir: &std::path::Path) -> Vec<(OutgoingFile, Vec<u8>)> {
        [("a.txt", 5usize), ("big.bin", 700_000), ("empty", 0)]
            .iter()
            .map(|(name, size)| {
                let content: Vec<u8> = (0..*size).map(|i| (i % 253) as u8).collect();
                let path = dir.join(name);
                std::fs::write(&path, &content).unwrap();
                (
                    OutgoingFile {
                        path,
                        name: name.to_string(),
                        size: *size as u64,
                        mime: "application/octet-stream".into(),
                    },
                    content,
                )
            })
            .collect()
    }

    /// The phone's half of the proxy opening, as a receiver.
    pub(crate) async fn phone_proxy(session: &Session) -> Proxy<'_> {
        let open = Fields::parse(&session.proxy_read(5, EVENT_TIMEOUT).await.unwrap()).unwrap();
        assert_eq!(open.int(2), Some(LOCAL));
        session
            .proxy_write(6, &Msg::new().int(2, 4242).int(3, 0).build())
            .unwrap();
        Proxy {
            session,
            channel: 4242,
        }
    }

    #[tokio::test]
    async fn we_send_files_to_a_phone() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let outgoing: Vec<OutgoingFile> = files.iter().map(|f| f.0.clone()).collect();
        let (pc, phone) = sessions().await;
        let got = Received::default();
        let ctl = Arc::new(Ctl::default());
        let send = async {
            let proxy = open_proxy(&pc).await.unwrap();
            send_on(
                &proxy,
                "127.0.0.1".parse().unwrap(),
                "FreeDrop PC",
                "io.github.freedrop",
                &outgoing,
                ctl.clone(),
            )
            .await
            .unwrap()
        };
        let receive = async {
            let proxy = phone_proxy(&phone).await;
            let local = "127.0.0.1".parse().unwrap();
            let sink = got.clone();
            receive_on(&proxy, local, local, |offer| async move {
                assert_eq!(offer.len(), 3);
                assert_eq!(offer[1].size, 700_000);
                Some(Box::new(Sink {
                    got: sink,
                    cancel: CancellationToken::new(),
                }) as Box<dyn IncomingSink>)
            })
            .await
            .unwrap()
        };
        let (outcome, accepted) = tokio::join!(send, receive);
        assert_eq!(outcome, SendOutcome::Done);
        assert!(accepted);
        assert_eq!(*got.1.lock().unwrap(), Some(true));
        let received = got.0.lock().unwrap().clone();
        for ((file, content), (name, bytes)) in files.iter().zip(received) {
            assert_eq!((&file.name, content), (&name, &bytes));
        }
        assert_eq!(*ctl.bytes.lock().unwrap(), 700_005);
    }

    #[tokio::test]
    async fn a_declined_offer() {
        let dir = tempfile::tempdir().unwrap();
        let outgoing: Vec<OutgoingFile> =
            files(dir.path()).into_iter().map(|f| f.0).take(1).collect();
        let (pc, phone) = sessions().await;
        let send = async {
            let proxy = open_proxy(&pc).await.unwrap();
            send_on(
                &proxy,
                "127.0.0.1".parse().unwrap(),
                "PC",
                "x",
                &outgoing,
                Arc::new(Ctl::default()),
            )
            .await
            .unwrap()
        };
        let receive = async {
            let proxy = phone_proxy(&phone).await;
            let local = "127.0.0.1".parse().unwrap();
            receive_on(&proxy, local, local, |_| async { None })
                .await
                .unwrap()
        };
        let (outcome, accepted) = tokio::join!(send, receive);
        assert_eq!(outcome, SendOutcome::Declined);
        assert!(!accepted);
    }

    /// The phone's half of the lane it opens when it sends to us.
    pub(crate) async fn phone_lane(session: &Session) -> Lane {
        let key = random_bytes::<32>().to_vec();
        let info = Msg::new()
            .int(1, 99)
            .int(2, 1)
            .int(3, session.connection())
            .bytes(4, &key)
            .build();
        let mut request = vec![0x10, 0, 2, 0x10];
        request.extend_from_slice(&((info.len() + 16) as u16).to_be_bytes());
        request.extend_from_slice(&[0; 10]);
        request.extend_from_slice(&info);
        let sealed = wire::seal(session.key().unwrap(), &request);
        let mut frame = vec![wire::PORT, 4];
        frame.extend_from_slice(&((sealed.len() + 6) as u16).to_be_bytes());
        frame.extend_from_slice(&[session.remote() as u8, 1]);
        frame.extend_from_slice(&sealed);
        session.control.write(frame).unwrap();
        let packet = session.control.read(EVENT_TIMEOUT).await.unwrap();
        assert_eq!(packet[..2], [wire::PORT, 4]);
        let reply = wire::open(session.key().unwrap(), &packet[6..]).unwrap();
        let info = Fields::parse(&reply[16..]).unwrap();
        assert_eq!(info.int(1), Some(99));
        let (token, port) = (info.int(2).unwrap() as u32, info.int(3).unwrap() as u16);
        let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let link = KcpLink::new(udp, SocketAddr::from(([127, 0, 0, 1], port)));
        link.send(choice(0, &[number(0, token)])).unwrap();
        let confirm = Row::parse(&link.recv().await.unwrap(), 4).unwrap();
        assert_eq!(confirm.number(0).unwrap(), token);
        Lane {
            control: Control::new(link),
            key: Zeroizing::new(key),
        }
    }

    #[tokio::test]
    async fn a_phone_sends_files_to_us() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let outgoing: Vec<OutgoingFile> = files.iter().map(|f| f.0.clone()).collect();
        // Here the phone connects and we listen: swap the roles.
        let (phone, pc) = sessions().await;
        let got = Received::default();
        let receive = async {
            let lane = accept_lane(&pc).await.unwrap();
            let local = "127.0.0.1".parse().unwrap();
            let sink = got.clone();
            receive_on(&lane, local, local, |offer| async move {
                assert_eq!(offer[0].name, "a.txt");
                Some(Box::new(Sink {
                    got: sink,
                    cancel: CancellationToken::new(),
                }) as Box<dyn IncomingSink>)
            })
            .await
            .unwrap()
        };
        let send = async {
            let lane = phone_lane(&phone).await;
            let outcome = send_on(
                &lane,
                "127.0.0.1".parse().unwrap(),
                "Xiaomi 14",
                "com.miui.mishare",
                &outgoing,
                Arc::new(Ctl::default()),
            )
            .await
            .unwrap();
            // A phone keeps its lane open after the last answer.
            (outcome, lane)
        };
        let (accepted, (outcome, _lane)) = tokio::join!(receive, send);
        assert!(accepted);
        assert_eq!(outcome, SendOutcome::Done);
        let received = got.0.lock().unwrap().clone();
        assert_eq!(received.len(), 3);
        assert_eq!(received[1].1, files[1].1);
    }

    #[test]
    fn manifests_are_checked() {
        let entry =
            |name: &[u8], id: &[u8]| Msg::new().bytes(1, name).int(2, 3).bytes(3, id).build();
        let offer = |entries: &[Vec<u8>]| {
            let mut m = Msg::new().int(1, 1).bytes(3, b"t");
            for e in entries {
                m = m.bytes(5, e);
            }
            Fields::parse_with(&m.build(), MAX_BUSINESS, &[5]).unwrap()
        };
        assert_eq!(
            manifest(&offer(&[entry(b"a", b"1"), entry(b"b", b"2")]))
                .unwrap()
                .len(),
            2
        );
        assert!(manifest(&offer(&[entry(b"a", b"1"), entry(b"b", b"1")])).is_err());
        assert!(manifest(&offer(&[entry(b"", b"1")])).is_err());
        assert!(manifest(&offer(&[])).is_err());
    }
}
