//! UKEY2 key agreement and the SecureMessage channel of Quick Share.
//!
//! Ported from adityatelange/quickshare-cli-py (MIT, `crypto.py`,
//! `ukey2.py`, `secure_frame.py`), which documents each constant against
//! Google's `google/nearby` and `google/ukey2` sources:
//!
//! * P-256 ECDH; the raw shared X coordinate is hashed with SHA-256.
//! * `auth = HKDF(salt "UKEY2 v1 auth", ikm secret, info ClientInit||ServerInit)`
//!   and `next` likewise with salt `"UKEY2 v1 next"`; the info is the raw
//!   bytes of both messages as they crossed the wire.
//! * D2D keys `HKDF(SHA256("D2D"), next, "client"|"server")`, then
//!   per-direction `ENC:2` / `SIG:1` keys with salt `SHA256("SecureMessage")`.
//! * Frames: AES-256-CBC (PKCS#7, random IV) then HMAC-SHA256 over the whole
//!   `HeaderAndBody`; the plaintext carries an increasing sequence number.
//!
//! Additions over the upstream code: the receive sequence number must be
//! exactly one more than the previous one (no replay, no reordering), and
//! the HMAC comparison is constant time.

use aes::cipher::block_padding::Pkcs7;
use aes::cipher::{BlockDecryptMut, BlockEncryptMut, KeyIvInit};
use hmac::{Hmac, KeyInit, Mac};
use prost::Message;
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::rand::SystemRandom;
use sha2::{Digest, Sha256, Sha512};

use super::pb;
use crate::{Error, Result};

type HmacSha256 = Hmac<Sha256>;

const AUTH_SALT: &[u8] = b"UKEY2 v1 auth";
const NEXT_SALT: &[u8] = b"UKEY2 v1 next";

fn hkdf(salt: &[u8], ikm: &[u8], info: &[u8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    hkdf::Hkdf::<Sha256>::new(Some(salt), ikm)
        .expand(info, &mut out)
        .expect("32 bytes is a valid HKDF-SHA256 length");
    out
}

fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn hmac(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = <HmacSha256 as KeyInit>::new_from_slice(key).expect("any key length");
    mac.update(data);
    mac.finalize().into_bytes().into()
}

fn bad(msg: impl Into<String>) -> Error {
    Error::Protocol(format!("Quick Share handshake: {}", msg.into()))
}

/// A P-256 coordinate as securemessage writes it: minimal big-endian with
/// one `0x00` always prepended ("two's complement, slightly wasteful").
fn encode_coordinate(c: &[u8]) -> Vec<u8> {
    let first = c.iter().position(|&b| b != 0).unwrap_or(c.len());
    let mut out = Vec::with_capacity(33);
    out.push(0);
    out.extend_from_slice(&c[first..]);
    out
}

/// Inverse of [`encode_coordinate`]: unsigned big-endian, left-padded to 32.
fn decode_coordinate(c: &[u8]) -> Result<[u8; 32]> {
    let first = c.iter().position(|&b| b != 0).unwrap_or(c.len());
    let digits = &c[first..];
    if digits.len() > 32 {
        return Err(bad("public key coordinate too long"));
    }
    let mut out = [0u8; 32];
    out[32 - digits.len()..].copy_from_slice(digits);
    Ok(out)
}

/// Serialised `GenericPublicKey` for an uncompressed SEC1 point.
fn encode_public_key(sec1: &[u8]) -> Vec<u8> {
    debug_assert_eq!(sec1.len(), 65);
    pb::GenericPublicKey {
        r#type: pb::EC_P256,
        ec_p256_public_key: Some(pb::EcP256PublicKey {
            x: encode_coordinate(&sec1[1..33]),
            y: encode_coordinate(&sec1[33..65]),
        }),
    }
    .encode_to_vec()
}

/// Uncompressed SEC1 point from a serialised `GenericPublicKey`.
fn decode_public_key(bytes: &[u8]) -> Result<Vec<u8>> {
    let key = pb::GenericPublicKey::decode(bytes).map_err(|e| bad(e.to_string()))?;
    if key.r#type != pb::EC_P256 {
        return Err(bad("peer public key is not P-256"));
    }
    let ec = key.ec_p256_public_key.ok_or_else(|| bad("no P-256 key"))?;
    let mut sec1 = Vec::with_capacity(65);
    sec1.push(4);
    sec1.extend_from_slice(&decode_coordinate(&ec.x)?);
    sec1.extend_from_slice(&decode_coordinate(&ec.y)?);
    Ok(sec1)
}

/// ECDH, then SHA-256 of the shared X coordinate.
fn agree(private: EphemeralPrivateKey, peer_sec1: &[u8]) -> Result<[u8; 32]> {
    agree_ephemeral(
        private,
        &UnparsedPublicKey::new(&ECDH_P256, peer_sec1),
        sha256,
    )
    .map_err(|_| bad("invalid peer public key"))
}

fn ukey2_message(message_type: i32, data: Vec<u8>) -> Vec<u8> {
    pb::Ukey2Message {
        message_type: Some(message_type),
        message_data: Some(data),
    }
    .encode_to_vec()
}

fn parse_ukey2(bytes: &[u8], expected: i32) -> Result<Vec<u8>> {
    let msg = pb::Ukey2Message::decode(bytes).map_err(|e| bad(e.to_string()))?;
    match msg.message_type {
        Some(t) if t == expected => Ok(msg.message_data.unwrap_or_default()),
        Some(pb::ukey2_type::ALERT) => Err(bad("the peer sent an alert")),
        other => Err(bad(format!("unexpected message type {other:?}"))),
    }
}

/// Session keys and the code both users compare.
#[derive(Clone)]
pub struct SessionKeys {
    encrypt: [u8; 32],
    send_hmac: [u8; 32],
    decrypt: [u8; 32],
    recv_hmac: [u8; 32],
    pub auth_string: [u8; 32],
}

impl SessionKeys {
    fn derive(secret: &[u8; 32], client_init: &[u8], server_init: &[u8], is_server: bool) -> Self {
        let info = [client_init, server_init].concat();
        let auth_string = hkdf(AUTH_SALT, secret, &info);
        let next = hkdf(NEXT_SALT, secret, &info);
        let d2d_salt = sha256(b"D2D");
        let client = hkdf(&d2d_salt, &next, b"client");
        let server = hkdf(&d2d_salt, &next, b"server");
        let (own, peer) = if is_server {
            (server, client)
        } else {
            (client, server)
        };
        let sm_salt = sha256(b"SecureMessage");
        Self {
            encrypt: hkdf(&sm_salt, &own, b"ENC:2"),
            send_hmac: hkdf(&sm_salt, &own, b"SIG:1"),
            decrypt: hkdf(&sm_salt, &peer, b"ENC:2"),
            recv_hmac: hkdf(&sm_salt, &peer, b"SIG:1"),
            auth_string,
        }
    }

    /// The four-digit code Quick Share shows on both screens.
    pub fn pin(&self) -> String {
        four_digit_pin(&self.auth_string)
    }

    pub fn channel(&self) -> SecureChannel {
        SecureChannel {
            keys: self.clone(),
            send_seq: 0,
            recv_seq: 0,
        }
    }
}

/// Port of nearby's `ToFourDigitString`: signed bytes, truncating modulo.
pub fn four_digit_pin(auth: &[u8]) -> String {
    const MODULO: i64 = 9973;
    const BASE: i64 = 31;
    let mut hash: i64 = 0;
    let mut multiplier: i64 = 1;
    for &b in auth {
        hash = (hash + i64::from(b as i8) * multiplier) % MODULO;
        multiplier = (multiplier * BASE) % MODULO;
    }
    format!("{:04}", hash.abs())
}

/// Server (receiver) side of UKEY2, step by step.
pub struct ServerHandshake {
    client_init: Vec<u8>,
    commitment: Vec<u8>,
    private: EphemeralPrivateKey,
    server_init: Vec<u8>,
}

impl ServerHandshake {
    /// Check the client's `ClientInit` and prepare our `ServerInit`.
    pub fn new(client_init: Vec<u8>) -> Result<Self> {
        let data = parse_ukey2(&client_init, pb::ukey2_type::CLIENT_INIT)?;
        let init = pb::Ukey2ClientInit::decode(data.as_slice()).map_err(|e| bad(e.to_string()))?;
        if init.version != Some(1) {
            return Err(bad("unsupported version"));
        }
        if init.random.as_ref().map(Vec::len) != Some(32) {
            return Err(bad("bad random"));
        }
        if init.next_protocol.as_deref() != Some(pb::NEXT_PROTOCOL) {
            return Err(bad("unsupported next protocol"));
        }
        let commitment = init
            .cipher_commitments
            .iter()
            .find(|c| c.handshake_cipher == Some(pb::P256_SHA512))
            .and_then(|c| c.commitment.clone())
            .ok_or_else(|| bad("no P-256 commitment"))?;
        let rng = SystemRandom::new();
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| bad("rng"))?;
        let public = private.compute_public_key().map_err(|_| bad("rng"))?;
        let server_init = ukey2_message(
            pb::ukey2_type::SERVER_INIT,
            pb::Ukey2ServerInit {
                version: Some(1),
                random: Some(crate::random_bytes::<32>().to_vec()),
                handshake_cipher: Some(pb::P256_SHA512),
                public_key: Some(encode_public_key(public.as_ref())),
            }
            .encode_to_vec(),
        );
        Ok(Self {
            client_init,
            commitment,
            private,
            server_init,
        })
    }

    /// The `ServerInit` to send.
    pub fn server_init(&self) -> &[u8] {
        &self.server_init
    }

    /// Check `ClientFinished` against the commitment and derive the keys.
    pub fn finish(self, client_finished: &[u8]) -> Result<SessionKeys> {
        let digest = Sha512::digest(client_finished);
        if !constant_time_eq(&digest, &self.commitment) {
            return Err(bad("ClientFinished does not match the commitment"));
        }
        let data = parse_ukey2(client_finished, pb::ukey2_type::CLIENT_FINISH)?;
        let finished =
            pb::Ukey2ClientFinished::decode(data.as_slice()).map_err(|e| bad(e.to_string()))?;
        let peer = decode_public_key(&finished.public_key.unwrap_or_default())?;
        let secret = agree(self.private, &peer)?;
        Ok(SessionKeys::derive(
            &secret,
            &self.client_init,
            &self.server_init,
            true,
        ))
    }
}

/// Client (sender) side of UKEY2.
pub struct ClientHandshake {
    private: EphemeralPrivateKey,
    client_init: Vec<u8>,
    client_finished: Vec<u8>,
}

impl ClientHandshake {
    pub fn new() -> Result<Self> {
        let rng = SystemRandom::new();
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| bad("rng"))?;
        let public = private.compute_public_key().map_err(|_| bad("rng"))?;
        // ClientFinished is built first: ClientInit commits to its hash.
        let client_finished = ukey2_message(
            pb::ukey2_type::CLIENT_FINISH,
            pb::Ukey2ClientFinished {
                public_key: Some(encode_public_key(public.as_ref())),
            }
            .encode_to_vec(),
        );
        let client_init = ukey2_message(
            pb::ukey2_type::CLIENT_INIT,
            pb::Ukey2ClientInit {
                version: Some(1),
                random: Some(crate::random_bytes::<32>().to_vec()),
                cipher_commitments: vec![pb::CipherCommitment {
                    handshake_cipher: Some(pb::P256_SHA512),
                    commitment: Some(Sha512::digest(&client_finished).to_vec()),
                }],
                next_protocol: Some(pb::NEXT_PROTOCOL.into()),
            }
            .encode_to_vec(),
        );
        Ok(Self {
            private,
            client_init,
            client_finished,
        })
    }

    pub fn client_init(&self) -> &[u8] {
        &self.client_init
    }

    /// Check `ServerInit`; returns the `ClientFinished` to send and the keys.
    pub fn finish(self, server_init: &[u8]) -> Result<(Vec<u8>, SessionKeys)> {
        let data = parse_ukey2(server_init, pb::ukey2_type::SERVER_INIT)?;
        let init = pb::Ukey2ServerInit::decode(data.as_slice()).map_err(|e| bad(e.to_string()))?;
        if init.version != Some(1) {
            return Err(bad("unsupported version"));
        }
        if init.random.as_ref().map(Vec::len) != Some(32) {
            return Err(bad("bad random"));
        }
        if init.handshake_cipher != Some(pb::P256_SHA512) {
            return Err(bad("unsupported cipher"));
        }
        let peer = decode_public_key(&init.public_key.unwrap_or_default())?;
        let secret = agree(self.private, &peer)?;
        let keys = SessionKeys::derive(&secret, &self.client_init, server_init, false);
        Ok((self.client_finished, keys))
    }
}

/// Encrypts and authenticates frames after the handshake.
pub struct SecureChannel {
    keys: SessionKeys,
    send_seq: i32,
    recv_seq: i32,
}

impl SecureChannel {
    /// Wrap one plaintext `OfflineFrame` into a serialised `SecureMessage`.
    pub fn seal(&mut self, frame: &[u8]) -> Vec<u8> {
        self.send_seq = self.send_seq.wrapping_add(1);
        let plain = pb::DeviceToDeviceMessage {
            message: Some(frame.to_vec()),
            sequence_number: Some(self.send_seq),
        }
        .encode_to_vec();
        let iv: [u8; 16] = crate::random_bytes();
        let body = cbc::Encryptor::<aes::Aes256>::new(&self.keys.encrypt.into(), &iv.into())
            .encrypt_padded_vec_mut::<Pkcs7>(&plain);
        let header_and_body = pb::HeaderAndBody {
            header: pb::Header {
                signature_scheme: pb::HMAC_SHA256,
                encryption_scheme: pb::AES_256_CBC,
                iv: Some(iv.to_vec()),
                public_metadata: Some(
                    pb::GcmMetadata {
                        r#type: pb::GCM_DEVICE_TO_DEVICE_MESSAGE,
                        version: Some(1),
                    }
                    .encode_to_vec(),
                ),
                ..Default::default()
            },
            body,
        }
        .encode_to_vec();
        let signature = hmac(&self.keys.send_hmac, &header_and_body).to_vec();
        pb::SecureMessage {
            header_and_body,
            signature,
        }
        .encode_to_vec()
    }

    /// Verify and decrypt one serialised `SecureMessage`.
    pub fn open(&mut self, message: &[u8]) -> Result<Vec<u8>> {
        let fail = |m: &str| Error::Protocol(format!("Quick Share frame: {m}"));
        let msg = pb::SecureMessage::decode(message).map_err(|_| fail("not a SecureMessage"))?;
        let mut mac = <HmacSha256 as KeyInit>::new_from_slice(&self.keys.recv_hmac).expect("key");
        mac.update(&msg.header_and_body);
        mac.verify_slice(&msg.signature)
            .map_err(|_| fail("bad signature"))?;
        let hb = pb::HeaderAndBody::decode(msg.header_and_body.as_slice())
            .map_err(|_| fail("bad header"))?;
        if hb.header.encryption_scheme != pb::AES_256_CBC
            || hb.header.signature_scheme != pb::HMAC_SHA256
        {
            return Err(fail("unexpected scheme"));
        }
        let iv: [u8; 16] = hb
            .header
            .iv
            .as_deref()
            .and_then(|v| v.try_into().ok())
            .ok_or_else(|| fail("bad IV"))?;
        let plain = cbc::Decryptor::<aes::Aes256>::new(&self.keys.decrypt.into(), &iv.into())
            .decrypt_padded_vec_mut::<Pkcs7>(&hb.body)
            .map_err(|_| fail("bad padding"))?;
        let d2d = pb::DeviceToDeviceMessage::decode(plain.as_slice())
            .map_err(|_| fail("bad inner message"))?;
        let seq = d2d.sequence_number.unwrap_or(0);
        if seq != self.recv_seq.wrapping_add(1) {
            return Err(fail("sequence number out of order"));
        }
        self.recv_seq = seq;
        Ok(d2d.message.unwrap_or_default())
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salts_match_the_published_constants() {
        // Literal values from quickshare-cli-py's crypto.py.
        assert_eq!(
            data_encoding::HEXLOWER.encode(&sha256(b"D2D")),
            "82aa55a0d397f88346ca1cee8d3909b95f13fa7deb1d4ab38376b8256da85510"
        );
        assert_eq!(
            data_encoding::HEXLOWER.encode(&sha256(b"SecureMessage")),
            "bf9d2a53c63616d75db0a7165b91c1ef73e537f2427405fa23610a4be657642e"
        );
    }

    #[test]
    fn pin_matches_the_reference_algorithm() {
        // Values computed with quickshare-cli-py's to_four_digit_pin.
        assert_eq!(four_digit_pin(&[0u8; 32]), "0000");
        assert_eq!(four_digit_pin(&[1u8; 32]), PIN_ONES);
        assert_eq!(four_digit_pin(&[0xffu8; 32]), PIN_FFS);
        let seq: Vec<u8> = (0u8..32).collect();
        assert_eq!(four_digit_pin(&seq), PIN_SEQ);
    }

    // Computed with the Python reference (quickshare-cli-py, crypto.py).
    const PIN_ONES: &str = "6509";
    const PIN_FFS: &str = "6509";
    const PIN_SEQ: &str = "5095";

    #[test]
    fn coordinates_round_trip() {
        let mut c = [0u8; 32];
        c[31] = 5;
        assert_eq!(encode_coordinate(&c), vec![0, 5]);
        assert_eq!(decode_coordinate(&[0, 5]).unwrap(), c);
        let full = [0xabu8; 32];
        assert_eq!(encode_coordinate(&full).len(), 33);
        assert_eq!(decode_coordinate(&encode_coordinate(&full)).unwrap(), full);
        assert!(decode_coordinate(&[1u8; 33]).is_err());
    }

    #[test]
    fn handshake_agrees_and_channel_works_both_ways() {
        let client = ClientHandshake::new().unwrap();
        let server = ServerHandshake::new(client.client_init().to_vec()).unwrap();
        let server_init = server.server_init().to_vec();
        let (finished, client_keys) = client.finish(&server_init).unwrap();
        let server_keys = server.finish(&finished).unwrap();
        assert_eq!(client_keys.pin(), server_keys.pin());
        let mut c = client_keys.channel();
        let mut s = server_keys.channel();
        let m1 = c.seal(b"hello");
        assert_eq!(s.open(&m1).unwrap(), b"hello");
        let m2 = s.seal(b"world");
        assert_eq!(c.open(&m2).unwrap(), b"world");
        // Replay is refused.
        assert!(s.open(&m1).is_err());
        // Tampering is refused.
        let mut m3 = c.seal(b"x");
        let last = m3.len() - 1;
        m3[last] ^= 1;
        assert!(s.open(&m3).is_err());
    }

    #[test]
    fn a_wrong_commitment_is_refused() {
        let client = ClientHandshake::new().unwrap();
        let other = ClientHandshake::new().unwrap();
        let server = ServerHandshake::new(client.client_init().to_vec()).unwrap();
        let server_init = server.server_init().to_vec();
        let (finished_other, _) = other.finish(&server_init).unwrap();
        assert!(server.finish(&finished_other).is_err());
    }
}
