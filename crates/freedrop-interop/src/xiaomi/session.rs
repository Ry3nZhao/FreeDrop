// SPDX-License-Identifier: GPL-3.0-only
// Portions Copyright (c) 2026 anDrop contributors (TakeruF/androp 5c808fc).
//! A Lyra session, after anDrop's `lyra_session.py`, `lyra_receiver.py` and
//! `lyra_control.py` (TakeruF/androp, GPL-3.0-only) for "everyone" mode and
//! HyperClix (ZeroFormStudio, MIT) for same-account mode, rewritten in Rust.
//!
//! Both sides open with a physical sync, then a logical sync for the sharing
//! service (trust level 48). What follows in the logical "auth" slot
//! depends on the other side:
//!
//! - **Same account:** both syncs carry a uid feature (a salted hash of the
//!   account ID). When the other side's matches ours, the device
//!   certificate handshake of [`super::auth`] runs in the auth slot: each
//!   side proves it holds a device certificate of the same account, and the
//!   session key comes out of it. The phone is then known for sure.
//! - **Everyone:** an anonymous P-256 agreement with a key for this session
//!   only, AES-256-GCM from the ECDH secret (HKDF-SHA256, fixed salt, the
//!   nonces as info). Nothing proves who the other side is: anyone on the
//!   network can stand in for the phone.
//!
//! The sharing service is then requested inside the encrypted channel.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::rand::SystemRandom;
use tokio::sync::{Mutex, mpsc};
use zeroize::Zeroizing;

use prost::Message as _;
use sha2::{Digest, Sha256};

use super::account::Account;
use super::auth::{Frame, Handshake, Peer};
use super::link::KcpLink;
use super::pb;
use super::wire::{self, Fields, LOGICAL, Msg, PHYSICAL, fail, require};
use crate::{Result, random_bytes};

/// The phone's sharing service.
pub const SERVICE: &[u8] = b"com.miui.mishare.connectivity:miLyraShareTransfer";
pub const EVERYONE: u64 = 48;
/// The trust level a side answers with once it recognised the same account.
pub const PAIR: u64 = 16;
/// Our logical connection number.
pub const LOCAL: u64 = 0x17_0002;
/// The device type anDrop announces; phones accept it as a computer.
pub const DEVICE_TYPE: u64 = 21;
/// Wi-Fi medium of the LAN path.
pub const MEDIUM_LAN: u64 = 128;
const SALT: [u8; 32] = [
    0x5e, 0xd5, 0xa3, 0xf8, 0x36, 0xf6, 0xb5, 0x4f, 0x7b, 0x1e, 0xfa, 0xd0, 0x27, 0x14, 0xd5, 0x17,
    0x7b, 0x8a, 0x1f, 0x0f, 0x19, 0xe3, 0x69, 0xcc, 0x0b, 0xe8, 0xd9, 0x8b, 0xa6, 0x29, 0x73, 0x17,
];
const PROFILE: [u8; 29] = [
    0x01, 0x00, 0xff, 0xff, 0x00, 0x00, 0x00, 0x15, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x04,
    0x00, 0x00, 0xff, 0x00, 0x00, 0x06, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x01,
];
const READ_TIMEOUT: Duration = Duration::from_secs(8);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Splits the KCP messages into mesh frames and answers physical
/// heartbeats on its own, so the phone keeps the link while we wait.
pub struct Control {
    link: Arc<KcpLink>,
    frames: Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Control {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Control {
    pub fn new(link: KcpLink) -> Self {
        let link = Arc::new(link);
        let (tx, frames) = mpsc::unbounded_channel();
        let reader = link.clone();
        let task = tokio::spawn(async move {
            let mut buffer = Vec::new();
            loop {
                match reader.recv().await {
                    Ok(message) => buffer.extend_from_slice(&message),
                    Err(err) => {
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
                while buffer.len() >= 4 {
                    let size = u16::from_be_bytes([buffer[2], buffer[3]]) as usize;
                    if size < 4 {
                        let _ = tx.send(Err(fail("invalid_length")));
                        return;
                    }
                    if buffer.len() < size {
                        break;
                    }
                    let frame: Vec<u8> = buffer.drain(..size).collect();
                    if let Some(beat) = heartbeat(&frame) {
                        let reply = Msg::new().int(2, 5).bytes(7, &beat).build();
                        let _ = reader.send(wire::envelope(PHYSICAL, &reply));
                        continue;
                    }
                    if tx.send(Ok(frame)).is_err() {
                        return;
                    }
                }
                if buffer.len() > 2 * wire::MAX_MESSAGE {
                    let _ = tx.send(Err(fail("buffer_full")));
                    return;
                }
            }
        });
        Self {
            link,
            frames: Mutex::new(frames),
            task,
        }
    }

    pub fn peer(&self) -> SocketAddr {
        self.link.peer()
    }

    pub fn local(&self) -> SocketAddr {
        self.link.local()
    }

    pub fn write(&self, frame: Vec<u8>) -> Result<()> {
        self.link.send(frame)
    }

    /// Give what was written a moment to be acknowledged before closing.
    pub async fn drain(&self) {
        self.link.drain(Duration::from_secs(4)).await;
    }

    pub async fn read(&self, timeout: Duration) -> Result<Vec<u8>> {
        let mut frames = self.frames.lock().await;
        match tokio::time::timeout(timeout, frames.recv()).await {
            Ok(Some(frame)) => frame,
            Ok(None) => Err(fail("closed")),
            Err(_) => Err(fail("timeout")),
        }
    }

    pub async fn exchange(&self, frame: Vec<u8>) -> Result<(u8, Fields)> {
        self.write(frame)?;
        wire::unpack(&self.read(READ_TIMEOUT).await?)
    }
}

/// The body of a physical heartbeat (kind 4), if `frame` is one.
fn heartbeat(frame: &[u8]) -> Option<Vec<u8>> {
    if frame.first() != Some(&PHYSICAL) {
        return None;
    }
    let (_, physical) = wire::unpack(frame).ok()?;
    (physical.int(2) == Some(4))
        .then(|| physical.bytes(6).map(<[u8]>::to_vec))
        .flatten()
}

/// The uid feature of a logical sync: a fresh nonce and
/// `SHA-256(nonce ‖ SHA-256(uid))`, so the account shows only to a side that
/// already knows it.
pub fn uid_feature(uid: &str) -> Vec<u8> {
    let nonce = random_bytes::<8>();
    let digest = Sha256::new()
        .chain_update(nonce)
        .chain_update(Sha256::digest(uid.as_bytes()))
        .finalize();
    pb::UidFeature {
        nonce: Some(nonce.to_vec()),
        digest: Some(digest.to_vec()),
    }
    .encode_to_vec()
}

/// Whether `feature` was made from `uid`.
pub fn same_uid(feature: &[u8], uid: &str) -> bool {
    let Ok(feature) = pb::UidFeature::decode(feature) else {
        return false;
    };
    let (Some(nonce), Some(digest)) = (feature.nonce, feature.digest) else {
        return false;
    };
    let expected = Sha256::new()
        .chain_update(&nonce)
        .chain_update(Sha256::digest(uid.as_bytes()))
        .finalize();
    digest.len() == expected.len()
        && digest
            .iter()
            .zip(expected.iter())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// Where the certificate of a paired device is kept.
fn peer_path(dir: &std::path::Path, short: &str) -> Option<std::path::PathBuf> {
    (short.len() == 8 && short.bytes().all(|b| b.is_ascii_hexdigit())).then(|| {
        dir.join("peers")
            .join(format!("{}.der", short.to_ascii_uppercase()))
    })
}

/// Keep the certificate of a device proven in a pairing, for the
/// certificate handshake it may open with later.
pub fn save_peer(dir: &std::path::Path, peer: &Peer) -> Result<()> {
    let path = peer_path(dir, &peer.short_id).ok_or_else(|| fail("peer_id"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, &peer.certificate)?;
    Ok(())
}

/// The cached certificate of device `short`, if it is still one of this
/// account's for a device of `peer_type`.
pub fn load_peer(
    dir: &std::path::Path,
    account: &Account,
    short: &str,
    peer_type: u32,
) -> Option<Peer> {
    let certificate = std::fs::read(peer_path(dir, short)?).ok()?;
    let short_id = account
        .check_peer(&certificate, peer_type, Some(short))
        .ok()?;
    Some(Peer {
        certificate,
        short_id,
    })
}

/// The session key agreement: a P-256 key and nonce for this session only.
pub struct Agreement {
    private: EphemeralPrivateKey,
    point: Vec<u8>,
    nonce: [u8; 32],
}

impl Agreement {
    pub fn new() -> Result<Self> {
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new())
            .map_err(|_| fail("no_randomness"))?;
        let point = private
            .compute_public_key()
            .map_err(|_| fail("key"))?
            .as_ref()
            .to_vec();
        Ok(Self {
            private,
            point,
            nonce: random_bytes::<32>(),
        })
    }

    pub fn offer(&self, responder: bool) -> Vec<u8> {
        let point = Msg::new().int(1, 1).bytes(2, &self.point).build();
        let suite = Msg::new()
            .int(1, 1)
            .bytes(2, &self.nonce)
            .int(3, 32)
            .int(4, 2)
            .bytes(5, &point)
            .build();
        let wrapped = Msg::new().bytes(1, &suite).build();
        let proposal = Msg::new()
            .int(1, if responder { 2 } else { 1 })
            .bytes(if responder { 3 } else { 2 }, &wrapped)
            .build();
        Msg::new().int(1, 5).int(2, 6).bytes(8, &proposal).build()
    }

    /// The session key, from the other side's offer.
    pub fn finish(self, data: &[u8], responder: bool) -> Result<Zeroizing<Vec<u8>>> {
        let response = Fields::parse(data)?;
        require(
            response.int(1) == Some(5) && response.int(2) == Some(6),
            "agreement_response",
        )?;
        let phase = response.sub(8)?;
        require(
            phase.int(1) == Some(if responder { 1 } else { 2 }),
            "agreement_phase",
        )?;
        let suite = phase.sub(if responder { 2 } else { 3 })?.sub(1)?;
        require(
            (suite.int(1), suite.int(3), suite.int(4)) == (Some(1), Some(32), Some(2)),
            "unsupported_suite",
        )?;
        let nonce = suite
            .bytes(2)
            .filter(|n| n.len() == 32)
            .ok_or_else(|| fail("invalid_nonce"))?;
        let key = suite.sub(5)?;
        let raw = key
            .bytes(2)
            .filter(|r| key.int(1) == Some(1) && r.len() == 65 && r[0] == 4)
            .ok_or_else(|| fail("invalid_public_key"))?;
        let secret = agree_ephemeral(
            self.private,
            &UnparsedPublicKey::new(&ECDH_P256, raw),
            |s| Zeroizing::new(s.to_vec()),
        )
        .map_err(|_| fail("invalid_public_key"))?;
        let info = if responder {
            [nonce, &self.nonce[..]].concat()
        } else {
            [&self.nonce[..], nonce].concat()
        };
        let mut out = Zeroizing::new(vec![0u8; 32]);
        hkdf::Hkdf::<sha2::Sha256>::new(Some(&SALT), &secret)
            .expand(&info, &mut out)
            .expect("32 bytes is a valid HKDF length");
        Ok(out)
    }
}

/// Who we say we are to the phone: a name of our own and the digest of
/// this build. Neither is checked by the phone; neither proves anything.
#[derive(Clone, Debug)]
pub struct Identity {
    pub app_id: String,
    pub digest: [u8; 32],
    pub name: String,
}

impl Identity {
    pub fn new(name: &str) -> Self {
        use sha2::Digest;
        let digest = std::env::current_exe()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .map(|b| sha2::Sha256::digest(&b).into())
            .unwrap_or_else(|| sha2::Sha256::digest(b"FreeDrop").into());
        Self {
            app_id: "io.github.freedrop".into(),
            digest,
            name: name.chars().take(15).collect(),
        }
    }

    fn digest_text(&self) -> String {
        self.digest
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":")
    }
}

/// One side of an everyone-mode session.
pub struct Session {
    pub control: Control,
    remote: Option<u64>,
    connection: u64,
    cipher: Option<Zeroizing<Vec<u8>>>,
    /// The receiver's copy of the sender's inline port announcement.
    pub inline_port: Option<Vec<u8>>,
    /// The device type the phone gave in its sync, if any.
    pub peer_type: Option<u64>,
    /// The short device ID the phone gave in its sync, if any.
    pub peer_short: Option<String>,
    /// The phone, when the certificate handshake proved it is a device of
    /// the same account.
    pub peer: Option<Peer>,
}

impl Session {
    pub fn new(control: Control) -> Self {
        Self {
            control,
            remote: None,
            connection: LOCAL,
            cipher: None,
            inline_port: None,
            peer_type: None,
            peer_short: None,
            peer: None,
        }
    }

    pub fn key(&self) -> Result<&[u8]> {
        self.cipher
            .as_deref()
            .map(|k| k.as_slice())
            .ok_or_else(|| fail("missing_key"))
    }

    pub fn remote(&self) -> u64 {
        self.remote.unwrap_or(0)
    }

    pub fn connection(&self) -> u64 {
        self.connection
    }

    fn seal_body(&self, body: Vec<u8>) -> (Vec<u8>, bool) {
        match &self.cipher {
            Some(key) => (wire::seal(key, &body), true),
            None => (body, false),
        }
    }

    fn open_body(&self, outer: &Fields) -> Result<Fields> {
        let data = outer.bytes(5).ok_or_else(|| fail("missing_payload"))?;
        require(
            outer.int(4).unwrap_or(0) == self.cipher.is_some() as u64,
            "protection_mismatch",
        )?;
        match &self.cipher {
            Some(key) => Fields::parse(&wire::open(key, data)?),
            None => Fields::parse(data),
        }
    }

    // ---- the side that connects (we send to a phone) ----

    fn logical(&self, kind: u64, tag: u32, payload: &[u8]) -> Vec<u8> {
        let (body, sealed) = self.seal_body(Msg::new().int(1, kind).bytes(tag, payload).build());
        let mut header = Msg::new().int(1, 1);
        if let Some(remote) = self.remote {
            header = header.int(2, remote);
        }
        header = header.int(3, LOCAL);
        if sealed {
            header = header.int(4, 1);
        }
        wire::envelope(LOGICAL, &header.bytes(5, &body).build())
    }

    async fn request(
        &mut self,
        kind: u64,
        tag: u32,
        payload: &[u8],
        expected: u64,
    ) -> Result<Fields> {
        let (family, outer) = self
            .control
            .exchange(self.logical(kind, tag, payload))
            .await?;
        require(family == LOGICAL, "expected_logical")?;
        let peer = outer
            .int(1)
            .filter(|p| *p > 0 && *p <= 0xffff_ffff)
            .ok_or_else(|| fail("remote_id"))?;
        require(self.remote.is_none_or(|r| r == peer), "remote_changed")?;
        self.remote = Some(peer);
        let result = self.open_body(&outer)?;
        require(result.int(1) != Some(4), "remote_closed")?;
        require(result.int(1) == Some(expected), "unexpected_reply")?;
        Ok(result)
    }

    /// Sync, agree on a mode and derive the session key. With `account`,
    /// a phone of the same account is proven by certificate and ends up in
    /// [`Session::peer`]; otherwise only a phone visible to everyone answers.
    pub async fn negotiate(
        &mut self,
        me: &Identity,
        medium: u64,
        account: Option<&Account>,
    ) -> Result<()> {
        require(
            self.remote.is_none() && self.cipher.is_none(),
            "already_started",
        )?;
        require(matches!(medium, 128 | 256), "medium")?;
        // Signed in, we are the device of our certificate.
        let (short, device_type) = match account {
            Some(account) => (account.short_id(), u64::from(account.device_type)),
            None => (
                format!("{:08X}", u32::from_be_bytes(random_bytes::<4>())),
                DEVICE_TYPE,
            ),
        };
        let device = Msg::new()
            .bytes(2, short.as_bytes())
            .int(5, device_type)
            .bytes(6, me.name.as_bytes())
            .build();
        let info = Msg::new()
            .int(1, now_ms())
            .bytes(2, &device)
            .int(3, medium)
            .int(5, 128)
            .build();
        let sync = Msg::new()
            .int(1, LOCAL - 1)
            .int(2, 1)
            .bytes(3, &info)
            .build();
        let (family, physical) = self
            .control
            .exchange(wire::envelope(PHYSICAL, &sync))
            .await?;
        require(
            family == PHYSICAL && physical.int(2) == Some(2),
            "sync_reply",
        )?;
        let theirs = physical.sub(4).ok().and_then(|r| r.sub(2).ok());
        self.peer_type = theirs.as_ref().and_then(|d| d.int(5));
        self.peer_short = theirs
            .as_ref()
            .and_then(|d| d.bytes(2))
            .map(|b| String::from_utf8_lossy(b).into_owned());

        let feature = account.map(|a| uid_feature(&a.uid)).unwrap_or_default();
        let query = Msg::new()
            .int(1, 10_000)
            .int(2, EVERYONE)
            .bytes(4, SERVICE)
            .bytes(5, &feature)
            .build();
        let result = self.request(5, 6, &query, 5).await?;
        let reply = result.sub(6)?;
        if let Some(account) = account
            && reply
                .bytes(5)
                .is_some_and(|theirs| same_uid(theirs, &account.uid))
        {
            let proven = self.prove_client(account).await;
            if proven.is_err() {
                self.close();
            }
            return proven;
        }
        require(reply.int(2) == Some(EVERYONE), "trust_mode")?;

        let agreement = Agreement::new()?;
        let auth = Msg::new()
            .int(1, 1)
            .bytes(2, &agreement.offer(false))
            .build();
        let result = self.request(6, 7, &auth, 6).await?;
        let theirs = result.sub(7)?;
        self.cipher = Some(agreement.finish(theirs.bytes(2).unwrap_or_default(), false)?);
        Ok(())
    }

    /// The certificate handshake as the side that connects: a pairing, in
    /// which both certificates cross encrypted and are checked against the
    /// account's authority.
    async fn prove_client(&mut self, account: &Account) -> Result<()> {
        let peer_type = self
            .peer_type
            .and_then(|t| u32::try_from(t).ok())
            .ok_or_else(|| fail("peer_type"))?;
        let (mut handshake, first) = Handshake::pair_client(account, peer_type)?;
        let mut message = Msg::new().int(1, 1).bytes(2, &first).build();
        loop {
            let result = self.request(6, 7, &message, 6).await?;
            let theirs = result.sub(7)?;
            let reply = handshake.handle(theirs.bytes(2).unwrap_or_default())?;
            if let Some(reply) = &reply {
                message = Msg::new()
                    .int(1, theirs.int(1).unwrap_or(1))
                    .bytes(2, reply)
                    .build();
            }
            if handshake.complete() {
                // Our last word still goes out in the clear.
                if reply.is_some() {
                    self.control.write(self.logical(6, 7, &message))?;
                }
                break;
            }
            require(reply.is_some(), "auth_stalled")?;
        }
        let key = handshake.key().ok_or_else(|| fail("missing_key"))?;
        self.cipher = Some(Zeroizing::new(key.to_vec()));
        self.peer = handshake.peer().cloned();
        Ok(())
    }

    /// Ask for the sharing service inside the encrypted channel.
    pub async fn open_service(&mut self, me: &Identity) -> Result<()> {
        self.key()?;
        let identity = Msg::new()
            .int(1, 2)
            .bytes(2, me.app_id.as_bytes())
            .bytes(3, me.digest_text().as_bytes())
            .bytes(5, &PROFILE)
            .build();
        let request = Msg::new()
            .int(1, 1)
            .bytes(2, SERVICE)
            .bytes(3, &identity)
            .int(4, EVERYONE)
            .int(5, 10_000)
            .int(6, MEDIUM_LAN)
            .build();
        let reply = self.request(1, 2, &request, 2).await?;
        require(reply.sub(3)?.int(1).unwrap_or(0) == 0, "service_rejected")
    }

    /// Tell the other side we give up on this logical channel, so it does
    /// not wait for us.
    fn close(&self) {
        let body = Msg::new().int(1, 4).bytes(5, &[]).build();
        let mut header = Msg::new().int(1, 1);
        if let Some(remote) = self.remote {
            header = header.int(2, remote);
        }
        header = header.int(3, self.connection);
        let _ = self
            .control
            .write(wire::envelope(LOGICAL, &header.bytes(5, &body).build()));
    }

    /// Acknowledge the service (the first step of a transfer we start).
    pub fn acknowledge(&self) -> Result<()> {
        self.control
            .write(self.logical(3, 4, &Msg::new().int(1, 0).build()))
    }

    // ---- the side that listens (a phone sends to us) ----

    async fn logical_request(&mut self, kind: u64, tag: u32) -> Result<Fields> {
        let (family, outer) = wire::unpack(&self.control.read(READ_TIMEOUT).await?)?;
        require(family == LOGICAL, "logical_header")?;
        match self.remote {
            None => {
                let remote = outer.int(1).filter(|r| (1..=255).contains(r));
                let connection = outer.int(3).filter(|c| *c > 0 && *c <= 0xffff_ffff);
                require(outer.int(2).unwrap_or(0) == 0, "logical_id")?;
                self.remote = Some(remote.ok_or_else(|| fail("logical_id"))?);
                self.connection = connection.ok_or_else(|| fail("logical_id"))?;
            }
            Some(remote) => require(
                (outer.int(1), outer.int(2), outer.int(3))
                    == (Some(remote), Some(1), Some(self.connection)),
                "logical_changed",
            )?,
        }
        let inner = self.open_body(&outer)?;
        require(inner.int(1) == Some(kind), "request_type")?;
        inner.sub(tag)
    }

    fn reply(&self, kind: u64, tag: u32, payload: &[u8]) -> Result<()> {
        let (body, sealed) = self.seal_body(Msg::new().int(1, kind).bytes(tag, payload).build());
        let mut header = Msg::new()
            .int(1, 1)
            .int(2, self.remote())
            .int(3, self.connection);
        if sealed {
            header = header.int(4, 1);
        }
        self.control
            .write(wire::envelope(LOGICAL, &header.bytes(5, &body).build()))
    }

    /// Answer a phone that connected to our listening port, up to the
    /// service acknowledgement. `ident` is what our advertisement shows.
    /// With `account` (and the directory of its paired devices), a phone of
    /// the same account is proven by certificate and ends up in
    /// [`Session::peer`]; any other phone is let in only if `everyone`.
    pub async fn accept_service(
        &mut self,
        me: &Identity,
        ident: [u8; 4],
        account: Option<(&Account, &std::path::Path)>,
        everyone: bool,
    ) -> Result<()> {
        let (family, physical) = wire::unpack(&self.control.read(READ_TIMEOUT).await?)?;
        require(
            family == PHYSICAL && physical.int(2) == Some(1),
            "sync_request",
        )?;
        let info = physical.sub(3)?;
        let medium = info
            .int(3)
            .filter(|m| matches!(m, 128 | 256))
            .ok_or_else(|| fail("medium"))?;
        let theirs = info.sub(2).ok();
        self.peer_type = theirs.as_ref().and_then(|d| d.int(5));
        self.peer_short = theirs
            .as_ref()
            .and_then(|d| d.bytes(2))
            .map(|b| String::from_utf8_lossy(b).into_owned());
        let hex: String = ident.iter().map(|b| format!("{b:02X}")).collect();
        let device_type = account.map_or(DEVICE_TYPE, |(a, _)| u64::from(a.device_type));
        let device = Msg::new()
            .bytes(2, hex.as_bytes())
            .int(5, device_type)
            .bytes(6, me.name.as_bytes())
            .build();
        let reply = Msg::new()
            .int(1, now_ms())
            .bytes(2, &device)
            .int(3, medium)
            .build();
        self.control.write(wire::envelope(
            PHYSICAL,
            &Msg::new()
                .int(1, LOCAL - 1)
                .int(2, 2)
                .bytes(4, &reply)
                .build(),
        ))?;

        let query = self.logical_request(5, 6).await?;
        let service = query
            .bytes(4)
            .filter(|s| s.ends_with(b":miLyraShareTransfer") && s.len() <= 128)
            .ok_or_else(|| fail("service"))?
            .to_vec();
        require(query.int(2) == Some(EVERYONE), "trust_mode")?;
        let same = account.filter(|(a, _)| {
            query
                .bytes(5)
                .is_some_and(|theirs| same_uid(theirs, &a.uid))
        });
        let embedded = match same {
            Some((account, dir)) => {
                self.reply(
                    5,
                    6,
                    &Msg::new()
                        .int(1, 10_000)
                        .int(2, PAIR)
                        .bytes(4, &service)
                        .bytes(5, &uid_feature(&account.uid))
                        .build(),
                )?;
                match self.prove_server(account, dir).await {
                    Ok(embedded) => embedded,
                    Err(err) => {
                        self.close();
                        return Err(err);
                    }
                }
            }
            None => {
                if !everyone {
                    self.close();
                    return Err(fail("not_visible"));
                }
                self.reply(
                    5,
                    6,
                    &Msg::new()
                        .int(1, 10_000)
                        .int(2, EVERYONE)
                        .bytes(5, b"")
                        .build(),
                )?;
                let auth = self.logical_request(6, 7).await?;
                let agreement = Agreement::new()?;
                let offer = agreement.offer(true);
                let key = agreement.finish(auth.bytes(2).unwrap_or_default(), true)?;
                self.reply(6, 7, &Msg::new().int(1, 1).bytes(2, &offer).build())?;
                self.cipher = Some(key);
                None
            }
        };

        // A phone may carry the service request inside the handshake.
        let request = match embedded {
            Some(inner) => {
                let inner = Fields::parse(&inner)?;
                require(inner.int(1) == Some(1), "request_type")?;
                inner.sub(2)?
            }
            None => self.logical_request(1, 2).await?,
        };
        require(
            request.bytes(2) == Some(service.as_slice()) && request.int(4) == Some(EVERYONE),
            "service_mismatch",
        )?;
        self.inline_port = request.sub(3)?.bytes(10).map(<[u8]>::to_vec);
        let identity = Msg::new()
            .int(1, 2)
            .bytes(2, me.app_id.as_bytes())
            .int(6, 1)
            .build();
        self.reply(2, 3, &Msg::new().bytes(2, &identity).int(3, 1).build())?;

        let ack = self.logical_request(3, 4).await?;
        require(ack.int(1).unwrap_or(0) == 0, "ack_failed")
    }

    /// The certificate handshake as the side that listens: a pairing, or,
    /// when the phone opens with certificates, a check against the
    /// certificate cached from the last pairing. Returns a service request
    /// the phone carried inside it.
    async fn prove_server(
        &mut self,
        account: &Account,
        dir: &std::path::Path,
    ) -> Result<Option<Vec<u8>>> {
        let peer_type = self
            .peer_type
            .and_then(|t| u32::try_from(t).ok())
            .ok_or_else(|| fail("peer_type"))?;
        let short = self.peer_short.clone().ok_or_else(|| fail("peer_id"))?;
        let mut exchange = self.logical_request(6, 7).await?;
        let opening = exchange.bytes(2).unwrap_or_default();
        let mut handshake = if matches!(Frame::decode(opening)?, Frame::CertificateNotify { .. }) {
            let peer = load_peer(dir, account, &short, peer_type).ok_or_else(|| {
                fail("unknown_device: send to this phone once so the two can pair")
            })?;
            Handshake::certificate_server(account, peer_type, peer)?
        } else {
            Handshake::pair_server(account, peer_type, Some(short))?
        };
        loop {
            let reply = handshake.handle(exchange.bytes(2).unwrap_or_default())?;
            if let Some(reply) = &reply {
                self.reply(
                    6,
                    7,
                    &Msg::new()
                        .int(1, exchange.int(1).unwrap_or(1))
                        .bytes(2, reply)
                        .build(),
                )?;
            }
            if handshake.complete() {
                break;
            }
            require(reply.is_some(), "auth_stalled")?;
            exchange = self.logical_request(6, 7).await?;
        }
        let key = handshake.key().ok_or_else(|| fail("missing_key"))?;
        self.cipher = Some(Zeroizing::new(key.to_vec()));
        self.peer = handshake.peer().cloned();
        Ok(handshake.take_private_data())
    }

    // ---- Express proxy frames (mesh kind 4) inside this session ----

    pub fn proxy_write(&self, kind: u8, body: &[u8]) -> Result<()> {
        let mut channel = vec![16, 0, kind, 16];
        channel.extend_from_slice(&((16 + body.len()) as u16).to_be_bytes());
        channel.extend_from_slice(&[0; 10]);
        channel.extend_from_slice(body);
        let sealed = wire::seal(self.key()?, &channel);
        let mut frame = vec![wire::PROXY, 4];
        frame.extend_from_slice(&((sealed.len() + 5) as u16).to_be_bytes());
        frame.push(self.remote() as u8);
        frame.extend_from_slice(&sealed);
        self.control.write(frame)
    }

    pub async fn proxy_read(&self, expected: u8, timeout: Duration) -> Result<Vec<u8>> {
        let packet = self.control.read(timeout).await?;
        require(
            packet.len() >= 33 && packet[..2] == [wire::PROXY, 4],
            "expected_proxy",
        )?;
        let data = wire::open(self.key()?, &packet[5..])?;
        require(data.len() >= 16 && data[2] == expected, "proxy_kind")?;
        Ok(data[16..].to_vec())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::net::UdpSocket;

    /// A connected pair of controls over loopback UDP.
    pub(crate) async fn controls() -> (Control, Control) {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (aa, ba) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        (
            Control::new(KcpLink::new(a, ba)),
            Control::new(KcpLink::new(b, aa)),
        )
    }

    /// Two sessions up to the acknowledged service: (ours sending, phone listening).
    pub(crate) async fn sessions() -> (Session, Session) {
        let (a, b) = controls().await;
        let (mut pc, mut phone) = (Session::new(a), Session::new(b));
        let me = Identity::new("FreeDrop PC");
        let them = Identity::new("Xiaomi 14");
        let listen = async {
            phone
                .accept_service(&them, [1, 2, 3, 4], None, true)
                .await
                .unwrap();
        };
        let connect = async {
            pc.negotiate(&me, MEDIUM_LAN, None).await.unwrap();
            pc.open_service(&me).await.unwrap();
            pc.acknowledge().unwrap();
        };
        tokio::join!(listen, connect);
        (pc, phone)
    }

    use crate::xiaomi::account::tests::{authority, device};

    #[test]
    fn uid_features() {
        let feature = uid_feature("10086");
        assert!(same_uid(&feature, "10086"));
        assert!(!same_uid(&feature, "10087"));
        assert!(!same_uid(b"", "10086"));
        // A fresh nonce each time: the account does not show to strangers.
        assert_ne!(feature, uid_feature("10086"));
    }

    #[test]
    fn paired_certificates_are_kept_and_checked() {
        let dir = tempfile::tempdir().unwrap();
        let ca = authority();
        let pc = device(&ca, "10086", "windows-pc", 4);
        let phone = device(&ca, "10086", "phone-1", 1);
        let proof = Peer {
            certificate: phone.certificate().to_vec(),
            short_id: phone.short_id(),
        };
        save_peer(dir.path(), &proof).unwrap();
        let loaded = load_peer(dir.path(), &pc, &phone.short_id(), 1).unwrap();
        assert_eq!(loaded.certificate, proof.certificate);
        // Not for another kind of device, another ID or another account.
        assert!(load_peer(dir.path(), &pc, &phone.short_id(), 2).is_none());
        assert!(load_peer(dir.path(), &pc, "00000000", 1).is_none());
        let stranger = device(&authority(), "10086", "windows-pc", 4);
        assert!(load_peer(dir.path(), &stranger, &phone.short_id(), 1).is_none());
        assert!(load_peer(dir.path(), &pc, "../../x", 1).is_none());
    }

    /// Connect `pc` (signed in as `ours`) to a listening phone signed in as
    /// `theirs`, letting anyone in if `everyone`.
    async fn connect(
        ours: Option<&Account>,
        theirs: Option<&Account>,
        everyone: bool,
    ) -> (Result<Session>, Result<Session>) {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = controls().await;
        let (mut pc, mut phone) = (Session::new(a), Session::new(b));
        let me = Identity::new("FreeDrop PC");
        let them = Identity::new("Xiaomi 14");
        let ident = theirs.map_or([1, 2, 3, 4], |t| {
            let bytes = data_encoding::HEXUPPER
                .decode(t.short_id().as_bytes())
                .unwrap();
            bytes.try_into().unwrap()
        });
        let listen = async {
            phone
                .accept_service(&them, ident, theirs.map(|t| (t, dir.path())), everyone)
                .await?;
            Ok(phone)
        };
        let connect = async {
            let run = async {
                pc.negotiate(&me, MEDIUM_LAN, ours).await?;
                pc.open_service(&me).await?;
                pc.acknowledge()
            };
            // A refused side would otherwise wait for its read timeout.
            match tokio::time::timeout(Duration::from_secs(3), run).await {
                Ok(result) => result.map(|()| pc),
                Err(_) => Err(fail("timed_out")),
            }
        };
        tokio::join!(connect, listen)
    }

    #[tokio::test]
    async fn same_account_handshake() {
        let ca = authority();
        let pc_account = device(&ca, "10086", "windows-pc", 4);
        let phone_account = device(&ca, "10086", "phone-1", 1);
        let (pc, phone) = connect(Some(&pc_account), Some(&phone_account), false).await;
        let (pc, phone) = (pc.unwrap(), phone.unwrap());
        assert_eq!(pc.key().unwrap(), phone.key().unwrap());
        assert_eq!(pc.peer.as_ref().unwrap().short_id, phone_account.short_id());
        assert_eq!(phone.peer.as_ref().unwrap().short_id, pc_account.short_id());
        assert_eq!(pc.peer_type, Some(1));
        pc.proxy_write(5, b"hi").unwrap();
        assert_eq!(phone.proxy_read(5, READ_TIMEOUT).await.unwrap(), b"hi");
    }

    #[tokio::test]
    async fn other_accounts_need_everyone_mode() {
        let pc_account = device(&authority(), "1", "windows-pc", 4);
        let phone_account = device(&authority(), "2", "phone-1", 1);
        // Hidden: a phone of another account is turned away.
        let (pc, phone) = connect(Some(&pc_account), Some(&phone_account), false).await;
        assert!(pc.is_err() && phone.is_err());
        // Visible to everyone: let in, but nobody is proven.
        let (pc, phone) = connect(Some(&pc_account), Some(&phone_account), true).await;
        let (pc, phone) = (pc.unwrap(), phone.unwrap());
        assert!(pc.peer.is_none() && phone.peer.is_none());
        assert_eq!(pc.key().unwrap(), phone.key().unwrap());
        // Signed out on our side, the same.
        let (pc, phone) = connect(None, Some(&phone_account), true).await;
        assert!(pc.unwrap().peer.is_none() && phone.unwrap().peer.is_none());
    }

    #[tokio::test]
    async fn a_forged_certificate_is_refused() {
        // Same account ID, but a certificate from another authority.
        let pc_account = device(&authority(), "10086", "windows-pc", 4);
        let phone_account = device(&authority(), "10086", "phone-1", 1);
        let (pc, phone) = connect(Some(&pc_account), Some(&phone_account), true).await;
        assert!(pc.is_err() && phone.is_err());
    }

    #[test]
    fn agreement_matches() {
        let (a, b) = (Agreement::new().unwrap(), Agreement::new().unwrap());
        let (oa, ob) = (a.offer(false), b.offer(true));
        let ka = a.finish(&ob, false).unwrap();
        let kb = b.finish(&oa, true).unwrap();
        assert_eq!(ka, kb);
    }

    #[tokio::test]
    async fn everyone_mode_handshake() {
        let (pc, phone) = sessions().await;
        assert_eq!(pc.key().unwrap(), phone.key().unwrap());
        assert_eq!(phone.connection(), LOCAL);
        assert_eq!(pc.remote(), 1);
        assert_eq!(pc.peer_type, Some(DEVICE_TYPE));
        pc.proxy_write(5, b"hi").unwrap();
        assert_eq!(phone.proxy_read(5, READ_TIMEOUT).await.unwrap(), b"hi");
    }

    #[tokio::test]
    async fn heartbeats_are_answered() {
        let (a, b) = controls().await;
        let beat = Msg::new().int(1, 77).build();
        b.write(wire::envelope(
            PHYSICAL,
            &Msg::new().int(2, 4).bytes(6, &beat).build(),
        ))
        .unwrap();
        let (family, reply) = wire::unpack(&b.read(READ_TIMEOUT).await.unwrap()).unwrap();
        assert_eq!(
            (family, reply.int(2), reply.bytes(7)),
            (PHYSICAL, Some(5), Some(beat.as_slice()))
        );
        drop(a);
    }
}
