//! Direct links: a Wi-Fi network two devices set up between themselves when
//! they share none (S2b-2 in `docs/PROTOCOL.md`).
//!
//! One device hosts a small network (a Wi-Fi Direct group), the other joins
//! it, and the usual QUIC connection runs across it. The credentials of that
//! network travel over the introduction channel ([`crate::intro`]), which is
//! neither encrypted nor authenticated, so they are sealed to a one-off
//! X25519 key the asking device sends along with its request. That keeps
//! them from anyone merely listening. Since protocol version 2 the whole
//! answer is also sealed and signed by the asked device, and the asker's key
//! is covered by its knock ([`crate::intro`]), so neither side can be
//! impersonated or have its key swapped. Who is on the other end of the
//! data connection is still settled by the QUIC handshake that follows.
//!
//! ```text
//! sealed     = responder_key(32) || nonce(12) || ChaCha20-Poly1305(credentials)
//! key        = HKDF-SHA-256(X25519(..), salt "freedrop link v1",
//!                           info initiator_key || responder_key)
//! aad        = initiator_key || responder_key
//! credentials = field*   (type(1) || length(1) || value, as in intro)
//!   1  network name (SSID), 1..=32 bytes of UTF-8
//!   2  passphrase, 8..=63 bytes of UTF-8
//!   3  QUIC endpoint of the host on that network: IPv4(4) || port(2, big endian)
//!   4  channel frequency in MHz (2 bytes, big endian), optional
//! ```

use std::fmt;
use std::net::SocketAddrV4;

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use x25519_dalek::{PublicKey as XPublicKey, StaticSecret};

use crate::util::{hkdf32, random_bytes};
use crate::{Error, Result};

/// A link nobody used for this long is released (default of
/// [`crate::backend::Link::idle_timeout`]).
pub const LINK_IDLE: std::time::Duration = std::time::Duration::from_secs(120);

/// Length of the public keys exchanged.
pub const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const SALT: &[u8] = b"freedrop link v1";

const FIELD_SSID: u8 = 1;
const FIELD_PASSPHRASE: u8 = 2;
const FIELD_ENDPOINT: u8 = 3;
const FIELD_FREQUENCY: u8 = 4;

/// How to join a network another device hosts, and where to find it there.
#[derive(Clone, PartialEq, Eq)]
pub struct LinkCredentials {
    pub ssid: String,
    pub passphrase: String,
    /// The host's QUIC endpoint on that network.
    pub endpoint: SocketAddrV4,
    /// Channel the network is on, if the host knows; lets the joining side
    /// skip a full scan.
    pub frequency: Option<u16>,
}

impl fmt::Debug for LinkCredentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LinkCredentials")
            .field("ssid", &self.ssid)
            .field("passphrase", &"<hidden>")
            .field("endpoint", &self.endpoint)
            .field("frequency", &self.frequency)
            .finish()
    }
}

impl LinkCredentials {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut put = |kind: u8, value: &[u8]| {
            out.push(kind);
            out.push(value.len() as u8);
            out.extend_from_slice(value);
        };
        put(FIELD_SSID, self.ssid.as_bytes());
        put(FIELD_PASSPHRASE, self.passphrase.as_bytes());
        let mut endpoint = self.endpoint.ip().octets().to_vec();
        endpoint.extend_from_slice(&self.endpoint.port().to_be_bytes());
        put(FIELD_ENDPOINT, &endpoint);
        if let Some(frequency) = self.frequency {
            put(FIELD_FREQUENCY, &frequency.to_be_bytes());
        }
        out
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let (mut ssid, mut passphrase, mut endpoint, mut frequency) = (None, None, None, None);
        for (kind, value) in crate::intro::fields(bytes) {
            match (kind, value) {
                (FIELD_SSID, _) => ssid = std::str::from_utf8(value).ok().map(str::to_owned),
                (FIELD_PASSPHRASE, _) => {
                    passphrase = std::str::from_utf8(value).ok().map(str::to_owned)
                }
                (FIELD_ENDPOINT, &[a, b, c, d, hi, lo]) => {
                    endpoint = Some(SocketAddrV4::new(
                        [a, b, c, d].into(),
                        u16::from_be_bytes([hi, lo]),
                    ))
                }
                (FIELD_FREQUENCY, &[hi, lo]) => frequency = Some(u16::from_be_bytes([hi, lo])),
                _ => {}
            }
        }
        let credentials = LinkCredentials {
            ssid: ssid.unwrap_or_default(),
            passphrase: passphrase.unwrap_or_default(),
            endpoint: endpoint.ok_or_else(|| bad("no endpoint"))?,
            frequency,
        };
        credentials.check()?;
        Ok(credentials)
    }

    /// Whether these are credentials we are willing to use (and to hand out).
    pub fn check(&self) -> Result<()> {
        if !(1..=32).contains(&self.ssid.len()) {
            return Err(bad("network name must be 1 to 32 bytes"));
        }
        if !(8..=63).contains(&self.passphrase.len()) {
            return Err(bad("passphrase must be 8 to 63 bytes"));
        }
        // Not authenticated: must not be able to point us at arbitrary hosts.
        if !crate::intro::is_local_scope((*self.endpoint.ip()).into()) || self.endpoint.port() == 0
        {
            return Err(bad("endpoint is not on a local network"));
        }
        Ok(())
    }
}

fn bad(what: &str) -> Error {
    Error::Protocol(format!("unusable link credentials: {what}"))
}

fn cipher(
    shared: &[u8; 32],
    initiator: &[u8; KEY_LEN],
    responder: &[u8; KEY_LEN],
) -> ChaCha20Poly1305 {
    let mut info = [0u8; 2 * KEY_LEN];
    info[..KEY_LEN].copy_from_slice(initiator);
    info[KEY_LEN..].copy_from_slice(responder);
    let key = hkdf32(shared, SALT, &info);
    ChaCha20Poly1305::new(&key.into())
}

fn aad(initiator: &[u8; KEY_LEN], responder: &[u8; KEY_LEN]) -> [u8; 2 * KEY_LEN] {
    let mut aad = [0u8; 2 * KEY_LEN];
    aad[..KEY_LEN].copy_from_slice(initiator);
    aad[KEY_LEN..].copy_from_slice(responder);
    aad
}

/// The asking side's one-off key. Lives for one connection attempt.
pub struct LinkSecret {
    secret: StaticSecret,
    public: [u8; KEY_LEN],
}

impl Default for LinkSecret {
    fn default() -> Self {
        Self::new()
    }
}

impl LinkSecret {
    pub fn new() -> Self {
        let secret = StaticSecret::from(random_bytes::<32>());
        let public = XPublicKey::from(&secret).to_bytes();
        LinkSecret { secret, public }
    }

    /// What goes into the request.
    pub fn public(&self) -> [u8; KEY_LEN] {
        self.public
    }

    /// X25519 with the other side's one-off key.
    pub(crate) fn agree(&self, other: &[u8; KEY_LEN]) -> Result<[u8; 32]> {
        let shared = self.secret.diffie_hellman(&XPublicKey::from(*other));
        if !shared.was_contributory() {
            return Err(bad("degenerate key"));
        }
        Ok(*shared.as_bytes())
    }

    /// Unseal what the asked device sent back.
    pub fn open(&self, sealed: &[u8]) -> Result<LinkCredentials> {
        if sealed.len() < KEY_LEN + NONCE_LEN {
            return Err(bad("too short"));
        }
        let (responder, rest) = sealed.split_at(KEY_LEN);
        let (nonce, body) = rest.split_at(NONCE_LEN);
        let responder: [u8; KEY_LEN] = responder.try_into().expect("split at KEY_LEN");
        let shared = self.secret.diffie_hellman(&XPublicKey::from(responder));
        if !shared.was_contributory() {
            return Err(bad("degenerate key"));
        }
        let plain = cipher(shared.as_bytes(), &self.public, &responder)
            .decrypt(
                &Nonce::try_from(nonce).expect("split at NONCE_LEN"),
                Payload {
                    msg: body,
                    aad: &aad(&self.public, &responder),
                },
            )
            .map_err(|_| bad("does not decrypt"))?;
        LinkCredentials::decode(&plain)
    }
}

/// The answering side of a one-off key agreement: a fresh key pair, used
/// once against `initiator`. Returns our public key and the shared secret.
pub(crate) fn respond(initiator: &[u8; KEY_LEN]) -> Result<([u8; KEY_LEN], [u8; 32])> {
    let secret = StaticSecret::from(random_bytes::<32>());
    let public = XPublicKey::from(&secret).to_bytes();
    let shared = secret.diffie_hellman(&XPublicKey::from(*initiator));
    if !shared.was_contributory() {
        return Err(bad("degenerate key"));
    }
    Ok((public, *shared.as_bytes()))
}

/// Seal `credentials` for the device that sent `initiator` as its key.
pub fn seal(initiator: &[u8; KEY_LEN], credentials: &LinkCredentials) -> Result<Vec<u8>> {
    credentials.check()?;
    let secret = StaticSecret::from(random_bytes::<32>());
    let responder = XPublicKey::from(&secret).to_bytes();
    let shared = secret.diffie_hellman(&XPublicKey::from(*initiator));
    if !shared.was_contributory() {
        return Err(bad("degenerate key"));
    }
    let nonce = random_bytes::<NONCE_LEN>();
    let body = cipher(shared.as_bytes(), initiator, &responder)
        .encrypt(
            &Nonce::from(nonce),
            Payload {
                msg: &credentials.encode(),
                aad: &aad(initiator, &responder),
            },
        )
        .map_err(|_| bad("does not encrypt"))?;
    let mut out = responder.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&body);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials() -> LinkCredentials {
        LinkCredentials {
            ssid: "DIRECT-fd-Desk".into(),
            passphrase: "correct horse battery".into(),
            endpoint: "192.168.137.1:47001".parse().unwrap(),
            frequency: Some(5180),
        }
    }

    #[test]
    fn sealed_credentials_open_for_the_asker_only() {
        let asker = LinkSecret::new();
        let sealed = seal(&asker.public(), &credentials()).unwrap();
        assert_eq!(asker.open(&sealed).unwrap(), credentials());
        assert!(LinkSecret::new().open(&sealed).is_err());
        // Longest possible credentials still fit one introduction field.
        let longest = LinkCredentials {
            ssid: "s".repeat(32),
            passphrase: "p".repeat(63),
            ..credentials()
        };
        assert!(seal(&asker.public(), &longest).unwrap().len() <= 255);
    }

    #[test]
    fn tampering_is_detected() {
        let asker = LinkSecret::new();
        let mut sealed = seal(&asker.public(), &credentials()).unwrap();
        let last = sealed.len() - 1;
        sealed[last] ^= 1;
        assert!(asker.open(&sealed).is_err());
        assert!(asker.open(&sealed[..20]).is_err());
    }

    #[test]
    fn unusable_credentials_are_refused() {
        let asker = LinkSecret::new();
        for wrong in [
            LinkCredentials {
                passphrase: "short".into(),
                ..credentials()
            },
            LinkCredentials {
                ssid: String::new(),
                ..credentials()
            },
            LinkCredentials {
                endpoint: "8.8.8.8:53".parse().unwrap(),
                ..credentials()
            },
        ] {
            assert!(seal(&asker.public(), &wrong).is_err());
            assert!(wrong.check().is_err());
        }
        let shown = format!("{:?}", credentials());
        assert!(!shown.contains("horse"));
    }
}
