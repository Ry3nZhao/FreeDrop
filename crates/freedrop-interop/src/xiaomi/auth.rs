//! The handshake that proves both ends belong to the same Xiaomi account,
//! after HyperClix's `transport/auth.rs` (MIT), rewritten on ring.
//!
//! Both sides make a P-256 key for this handshake only and exchange the
//! public points with 32-byte nonces. With the ECDH secret as the AES-256-GCM
//! key they exchange a *credential*: the device certificate and an ECDSA
//! signature over `own point ‖ peer point` with the device key. The session
//! key is HKDF-SHA256 of the ECDH secret with a fixed salt, the info being
//! `client nonce ‖ server nonce`; the last message proves the server derived
//! it too.
//!
//! * Pairing (`family 2, subkind 4`): certificates are exchanged and checked
//!   against the account certificate (see [`Account::check_peer`]).
//! * Cached certificate (`family 4, subkind 5`, marker 4): both already hold
//!   the other's certificate from an earlier pairing; only signatures go over
//!   the wire.

use prost::Message;
use ring::agreement::{ECDH_P256, EphemeralPrivateKey, UnparsedPublicKey, agree_ephemeral};
use ring::rand::SystemRandom;
use ring::signature::{
    ECDSA_P256_SHA256_ASN1, ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, UnparsedPublicKey as Pk,
};
use zeroize::Zeroizing;

use super::account::{Account, aes_gcm, aes_gcm_open, parse};
use super::pb;
use crate::{Error, Result, random_bytes};

const PAIR_SALT: [u8; 32] =
    hex32("329bfc53393655d75ab08398ca9191effaa337f2e0beb573b1f9a3d015576480");
const AUTH_SALT: [u8; 32] =
    hex32("5ed5a3f836f6b54f7b1efad02714d5177b8a1f0f19e369cc0be8d98ba6297317");
const PAIR_CAPABILITY: u64 = 16;
const PAIR_CIPHER: u64 = 8;
const CERTIFICATE_CAPABILITY: u64 = 64;
const CERTIFICATE_CIPHER: u64 = 2;
const CERTIFICATE_MARKER: u64 = 4;

const fn hex32(s: &str) -> [u8; 32] {
    const fn nibble(c: u8) -> u8 {
        match c {
            b'0'..=b'9' => c - b'0',
            b'a'..=b'f' => c - b'a' + 10,
            _ => panic!("not hex"),
        }
    }
    let b = s.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < 32 {
        out[i] = nibble(b[2 * i]) << 4 | nibble(b[2 * i + 1]);
        i += 1;
    }
    out
}

fn bad(what: &str) -> Error {
    Error::Protocol(format!("Xiaomi account handshake: {what}"))
}

/// One message of the handshake.
#[derive(Clone, Debug, PartialEq)]
pub enum Frame {
    PairClientNotify {
        suite: pb::EncryptionSuite,
    },
    PairServerNotify {
        suite: pb::EncryptionSuite,
        credential: Vec<u8>,
    },
    PairClientFinished {
        credential: Vec<u8>,
        private_data: Option<Vec<u8>>,
    },
    PairServerFinished {
        proof: Vec<u8>,
    },
    CertificateNotify {
        suite: pb::EncryptionSuite,
        marker: u64,
    },
    CertificateReply {
        suite: pb::EncryptionSuite,
        signature: Vec<u8>,
    },
    CertificateFinished {
        signature: Vec<u8>,
        private_data: Option<Vec<u8>>,
    },
    CertificateProof {
        proof: Vec<u8>,
    },
}

fn flag() -> Option<pb::AuthFlag> {
    Some(pb::AuthFlag { enabled: Some(1) })
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let pair = |kind: u64, m: pb::PairAuthMessage| pb::AuthEnvelope {
            family: Some(2),
            subkind: Some(4),
            pair: Some(pb::PairAuthMessage {
                kind: Some(kind),
                ..m
            }),
            certificate: None,
        };
        let cert = |kind: u64, m: pb::CertificateAuthMessage| pb::AuthEnvelope {
            family: Some(4),
            subkind: Some(5),
            pair: None,
            certificate: Some(pb::CertificateAuthMessage {
                kind: Some(kind),
                ..m
            }),
        };
        let envelope = match self.clone() {
            Self::PairClientNotify { suite } => pair(
                1,
                pb::PairAuthMessage {
                    notify: Some(pb::PairClientNotify {
                        suite: Some(suite),
                        flag2: flag(),
                        flag3: flag(),
                    }),
                    ..Default::default()
                },
            ),
            Self::PairServerNotify { suite, credential } => pair(
                2,
                pb::PairAuthMessage {
                    reply: Some(pb::PairServerNotify {
                        suite: Some(suite),
                        encrypted_credential: Some(credential),
                        flag3: flag(),
                        flag4: flag(),
                    }),
                    ..Default::default()
                },
            ),
            Self::PairClientFinished {
                credential,
                private_data,
            } => pair(
                3,
                pb::PairAuthMessage {
                    finished: Some(pb::PairClientFinished {
                        encrypted_credential: Some(credential),
                        encrypted_private_data: private_data,
                    }),
                    ..Default::default()
                },
            ),
            Self::PairServerFinished { proof } => pair(
                4,
                pb::PairAuthMessage {
                    proof: Some(pb::PairServerFinished {
                        encrypted_proof: Some(proof),
                    }),
                    ..Default::default()
                },
            ),
            Self::CertificateNotify { suite, marker } => cert(
                1,
                pb::CertificateAuthMessage {
                    notify: Some(pb::CertificateNotify {
                        suite: Some(suite),
                        marker: Some(marker),
                    }),
                    ..Default::default()
                },
            ),
            Self::CertificateReply { suite, signature } => cert(
                2,
                pb::CertificateAuthMessage {
                    reply: Some(pb::CertificateReply {
                        suite: Some(suite),
                        encrypted_signature: Some(signature),
                        flag4: flag(),
                        flag5: flag(),
                    }),
                    ..Default::default()
                },
            ),
            Self::CertificateFinished {
                signature,
                private_data,
            } => cert(
                3,
                pb::CertificateAuthMessage {
                    finished: Some(pb::CertificateFinished {
                        encrypted_signature: Some(signature),
                        private_data,
                    }),
                    ..Default::default()
                },
            ),
            Self::CertificateProof { proof } => cert(
                4,
                pb::CertificateAuthMessage {
                    proof: Some(pb::CertificateProof {
                        encrypted_proof: Some(proof),
                    }),
                    ..Default::default()
                },
            ),
        };
        envelope.encode_to_vec()
    }

    pub fn decode(data: &[u8]) -> Result<Self> {
        let outer = pb::AuthEnvelope::decode(data).map_err(|_| bad("unreadable message"))?;
        if outer.subkind == Some(1) {
            return Err(bad("the phone refused"));
        }
        match (outer.family, outer.subkind) {
            (Some(2), Some(4)) => {
                let m = outer.pair.unwrap_or_default();
                Ok(match m.kind {
                    Some(1) => Self::PairClientNotify {
                        suite: m.notify.and_then(|n| n.suite).unwrap_or_default(),
                    },
                    Some(2) => {
                        let r = m.reply.unwrap_or_default();
                        Self::PairServerNotify {
                            suite: r.suite.unwrap_or_default(),
                            credential: r.encrypted_credential.unwrap_or_default(),
                        }
                    }
                    Some(3) => {
                        let f = m.finished.unwrap_or_default();
                        Self::PairClientFinished {
                            credential: f.encrypted_credential.unwrap_or_default(),
                            private_data: f.encrypted_private_data,
                        }
                    }
                    Some(4) => Self::PairServerFinished {
                        proof: m.proof.and_then(|p| p.encrypted_proof).unwrap_or_default(),
                    },
                    _ => return Err(bad("unknown pairing message")),
                })
            }
            (Some(4), Some(5)) => {
                let m = outer.certificate.unwrap_or_default();
                Ok(match m.kind {
                    Some(1) => {
                        let n = m.notify.unwrap_or_default();
                        Self::CertificateNotify {
                            suite: n.suite.unwrap_or_default(),
                            marker: n.marker.unwrap_or_default(),
                        }
                    }
                    Some(2) => {
                        let r = m.reply.unwrap_or_default();
                        Self::CertificateReply {
                            suite: r.suite.unwrap_or_default(),
                            signature: r.encrypted_signature.unwrap_or_default(),
                        }
                    }
                    Some(3) => {
                        let f = m.finished.unwrap_or_default();
                        Self::CertificateFinished {
                            signature: f.encrypted_signature.unwrap_or_default(),
                            private_data: f.private_data,
                        }
                    }
                    Some(4) => Self::CertificateProof {
                        proof: m.proof.and_then(|p| p.encrypted_proof).unwrap_or_default(),
                    },
                    _ => return Err(bad("unknown certificate message")),
                })
            }
            _ => Err(bad("unknown message family")),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    PairClient,
    PairServer,
    CertificateClient,
    CertificateServer,
}

/// The other side, once proven.
#[derive(Clone, Debug)]
pub struct Peer {
    /// Its device certificate (from the pairing, or the cached one).
    pub certificate: Vec<u8>,
    pub short_id: String,
}

/// One handshake in progress.
pub struct Handshake<'a> {
    account: &'a Account,
    mode: Mode,
    state: u8,
    ephemeral: Option<EphemeralPrivateKey>,
    point: Vec<u8>,
    nonce: [u8; 32],
    peer_point: Vec<u8>,
    peer_nonce: Vec<u8>,
    shared: Zeroizing<Vec<u8>>,
    pending: Zeroizing<Vec<u8>>,
    key: Option<Zeroizing<Vec<u8>>>,
    peer_type: u32,
    expected_short: Option<String>,
    peer: Option<Peer>,
    private_data: Option<Vec<u8>>,
}

/// Equal, in time that does not depend on where they differ.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn joined(parts: &[&[u8]]) -> Vec<u8> {
    parts.concat()
}

fn derive(shared: &[u8], info: &[u8], salt: &[u8; 32]) -> Zeroizing<Vec<u8>> {
    let mut key = Zeroizing::new(vec![0u8; 32]);
    hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), shared)
        .expand(info, &mut key)
        .expect("32 bytes is a valid HKDF length");
    key
}

fn suite(nonce: &[u8], capability: u64, cipher: u64, point: &[u8]) -> pb::EncryptionSuite {
    pb::EncryptionSuite {
        id: Some(1),
        nonce: Some(nonce.to_vec()),
        capability: Some(capability),
        cipher: Some(cipher),
        point: Some(pb::KeyPoint {
            kind: Some(1),
            data: Some(point.to_vec()),
        }),
    }
}

fn public_point(certificate: &[u8]) -> Result<Vec<u8>> {
    Ok(parse(certificate)?
        .public_key()
        .subject_public_key
        .data
        .to_vec())
}

impl<'a> Handshake<'a> {
    fn new(
        account: &'a Account,
        mode: Mode,
        peer_type: u32,
        expected_short: Option<String>,
    ) -> Result<Self> {
        let rng = SystemRandom::new();
        let ephemeral =
            EphemeralPrivateKey::generate(&ECDH_P256, &rng).map_err(|_| bad("no randomness"))?;
        let point = ephemeral
            .compute_public_key()
            .map_err(|_| bad("key failure"))?
            .as_ref()
            .to_vec();
        Ok(Self {
            account,
            mode,
            state: 0,
            ephemeral: Some(ephemeral),
            point,
            nonce: random_bytes::<32>(),
            peer_point: Vec::new(),
            peer_nonce: Vec::new(),
            shared: Zeroizing::new(Vec::new()),
            pending: Zeroizing::new(Vec::new()),
            key: None,
            peer_type,
            expected_short,
            peer: None,
            private_data: None,
        })
    }

    /// We start a first-time pairing; returns the handshake and our first message.
    pub fn pair_client(account: &'a Account, peer_type: u32) -> Result<(Self, Vec<u8>)> {
        let h = Self::new(account, Mode::PairClient, peer_type, None)?;
        let first = Frame::PairClientNotify {
            suite: suite(&h.nonce, PAIR_CAPABILITY, PAIR_CIPHER, &h.point),
        }
        .encode();
        Ok((h, first))
    }

    /// The phone starts a pairing; `expected_short` is the device it said it is.
    pub fn pair_server(
        account: &'a Account,
        peer_type: u32,
        expected_short: Option<String>,
    ) -> Result<Self> {
        Self::new(account, Mode::PairServer, peer_type, expected_short)
    }

    /// We prove ourselves with certificates both sides cached earlier.
    pub fn certificate_client(
        account: &'a Account,
        peer_type: u32,
        peer: Peer,
    ) -> Result<(Self, Vec<u8>)> {
        let mut h = Self::new(
            account,
            Mode::CertificateClient,
            peer_type,
            Some(peer.short_id.clone()),
        )?;
        h.peer = Some(peer);
        let first = Frame::CertificateNotify {
            suite: suite(
                &h.nonce,
                CERTIFICATE_CAPABILITY,
                CERTIFICATE_CIPHER,
                &h.point,
            ),
            marker: CERTIFICATE_MARKER,
        }
        .encode();
        Ok((h, first))
    }

    /// The phone proves itself with certificates cached earlier.
    pub fn certificate_server(account: &'a Account, peer_type: u32, peer: Peer) -> Result<Self> {
        let mut h = Self::new(
            account,
            Mode::CertificateServer,
            peer_type,
            Some(peer.short_id.clone()),
        )?;
        h.peer = Some(peer);
        Ok(h)
    }

    pub fn complete(&self) -> bool {
        self.key.is_some()
    }

    /// The session key, once complete.
    pub fn key(&self) -> Option<&[u8]> {
        self.key.as_deref().map(|k| k.as_slice())
    }

    pub fn peer(&self) -> Option<&Peer> {
        self.peer.as_ref()
    }

    pub fn take_private_data(&mut self) -> Option<Vec<u8>> {
        self.private_data.take()
    }

    fn exchange(&mut self, s: pb::EncryptionSuite, capability: u64, cipher: u64) -> Result<()> {
        let point = s.point.clone().unwrap_or_default();
        if s.id != Some(1)
            || s.capability.unwrap_or(0) & capability != capability
            || s.cipher.unwrap_or(0) & cipher != cipher
            || point.kind != Some(1)
        {
            return Err(bad("unsupported cipher suite"));
        }
        self.peer_nonce = s.nonce.unwrap_or_default();
        if self.peer_nonce.len() != 32 {
            return Err(bad("bad nonce"));
        }
        self.peer_point = point.data.unwrap_or_default();
        let ephemeral = self.ephemeral.take().ok_or_else(|| bad("key used twice"))?;
        let shared = agree_ephemeral(
            ephemeral,
            &UnparsedPublicKey::new(&ECDH_P256, &self.peer_point),
            |k| k.to_vec(),
        )
        .map_err(|_| bad("bad public key"))?;
        self.shared = Zeroizing::new(shared);
        Ok(())
    }

    fn sign(&self, data: &[u8]) -> Result<Vec<u8>> {
        let rng = SystemRandom::new();
        let key = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_ASN1_SIGNING,
            self.account.private_key(),
            &rng,
        )
        .map_err(|_| bad("unusable device key"))?;
        Ok(key
            .sign(&rng, data)
            .map_err(|_| bad("signing failed"))?
            .as_ref()
            .to_vec())
    }

    fn verify(point: &[u8], signature: &[u8], data: &[u8]) -> Result<()> {
        Pk::new(&ECDSA_P256_SHA256_ASN1, point)
            .verify(data, signature)
            .map_err(|_| bad("the other side's signature is wrong"))
    }

    fn own_credential(&self) -> Result<Vec<u8>> {
        Ok(pb::Credential {
            certificate: Some(self.account.certificate().to_vec()),
            signature: Some(self.sign(&joined(&[&self.point, &self.peer_point]))?),
        }
        .encode_to_vec())
    }

    fn verify_credential(&mut self, data: &[u8]) -> Result<()> {
        let credential = pb::Credential::decode(data).map_err(|_| bad("unreadable credential"))?;
        let certificate = credential.certificate.unwrap_or_default();
        let short = self.account.check_peer(
            &certificate,
            self.peer_type,
            self.expected_short.as_deref(),
        )?;
        Self::verify(
            &public_point(&certificate)?,
            &credential.signature.unwrap_or_default(),
            &joined(&[&self.peer_point, &self.point]),
        )?;
        self.peer = Some(Peer {
            certificate,
            short_id: short,
        });
        Ok(())
    }

    fn peer_point_key(&self) -> Result<Vec<u8>> {
        public_point(
            &self
                .peer
                .as_ref()
                .ok_or_else(|| bad("no cached certificate"))?
                .certificate,
        )
    }

    /// Feed the other side's message; returns ours, if any.
    pub fn handle(&mut self, data: &[u8]) -> Result<Option<Vec<u8>>> {
        let frame = Frame::decode(data)?;
        let reply = match (self.mode, self.state, frame) {
            (
                Mode::PairClient,
                0,
                Frame::PairServerNotify {
                    suite: s,
                    credential,
                },
            ) => {
                self.exchange(s, PAIR_CAPABILITY, PAIR_CIPHER)?;
                let credential = aes_gcm_open(&self.shared, &credential)?;
                self.verify_credential(&credential)?;
                self.pending = derive(
                    &self.shared,
                    &joined(&[&self.nonce, &self.peer_nonce]),
                    &PAIR_SALT,
                );
                self.state = 1;
                Some(Frame::PairClientFinished {
                    credential: aes_gcm(&self.shared, &self.own_credential()?)?,
                    private_data: None,
                })
            }
            (Mode::PairClient, 1, Frame::PairServerFinished { proof }) => {
                let proof = aes_gcm_open(&self.pending, &proof)?;
                if !same(&proof, &joined(&[&self.shared, &self.peer_point])) {
                    return Err(bad("the completion proof is wrong"));
                }
                self.key = Some(self.pending.clone());
                self.state = 2;
                None
            }
            (Mode::PairServer, 0, Frame::PairClientNotify { suite: s }) => {
                self.exchange(s, PAIR_CAPABILITY, PAIR_CIPHER)?;
                self.pending = derive(
                    &self.shared,
                    &joined(&[&self.peer_nonce, &self.nonce]),
                    &PAIR_SALT,
                );
                self.state = 1;
                Some(Frame::PairServerNotify {
                    suite: suite(&self.nonce, PAIR_CAPABILITY, PAIR_CIPHER, &self.point),
                    credential: aes_gcm(&self.shared, &self.own_credential()?)?,
                })
            }
            (
                Mode::PairServer,
                1,
                Frame::PairClientFinished {
                    credential,
                    private_data,
                },
            ) => {
                let credential = aes_gcm_open(&self.shared, &credential)?;
                self.verify_credential(&credential)?;
                if let Some(data) = private_data {
                    self.private_data = Some(aes_gcm_open(&self.pending, &data)?);
                }
                self.key = Some(self.pending.clone());
                self.state = 2;
                Some(Frame::PairServerFinished {
                    proof: aes_gcm(&self.pending, &joined(&[&self.shared, &self.point]))?,
                })
            }
            (Mode::CertificateServer, 0, Frame::CertificateNotify { suite: s, marker }) => {
                if marker != CERTIFICATE_MARKER {
                    return Err(bad("unknown certificate handshake"));
                }
                self.exchange(s, CERTIFICATE_CAPABILITY, CERTIFICATE_CIPHER)?;
                let signature = self.sign(&joined(&[&self.point, &self.peer_point]))?;
                self.state = 1;
                Some(Frame::CertificateReply {
                    suite: suite(
                        &self.nonce,
                        CERTIFICATE_CAPABILITY,
                        CERTIFICATE_CIPHER,
                        &self.point,
                    ),
                    signature: aes_gcm(&self.shared, &signature)?,
                })
            }
            (
                Mode::CertificateServer,
                1,
                Frame::CertificateFinished {
                    signature,
                    private_data,
                },
            ) => {
                let signature = aes_gcm_open(&self.shared, &signature)?;
                Self::verify(
                    &self.peer_point_key()?,
                    &signature,
                    &joined(&[&self.peer_point, &self.point]),
                )?;
                self.pending = derive(
                    &self.shared,
                    &joined(&[&self.peer_nonce, &self.nonce]),
                    &AUTH_SALT,
                );
                if let Some(data) = private_data {
                    self.private_data = Some(aes_gcm_open(&self.pending, &data)?);
                }
                self.key = Some(self.pending.clone());
                self.state = 2;
                Some(Frame::CertificateProof {
                    proof: aes_gcm(&self.pending, &joined(&[&self.shared, &self.point]))?,
                })
            }
            (
                Mode::CertificateClient,
                0,
                Frame::CertificateReply {
                    suite: s,
                    signature,
                },
            ) => {
                self.exchange(s, CERTIFICATE_CAPABILITY, CERTIFICATE_CIPHER)?;
                let signature = aes_gcm_open(&self.shared, &signature)?;
                Self::verify(
                    &self.peer_point_key()?,
                    &signature,
                    &joined(&[&self.peer_point, &self.point]),
                )?;
                self.pending = derive(
                    &self.shared,
                    &joined(&[&self.nonce, &self.peer_nonce]),
                    &AUTH_SALT,
                );
                self.state = 1;
                Some(Frame::CertificateFinished {
                    signature: aes_gcm(
                        &self.shared,
                        &self.sign(&joined(&[&self.point, &self.peer_point]))?,
                    )?,
                    private_data: None,
                })
            }
            (Mode::CertificateClient, 1, Frame::CertificateProof { proof }) => {
                let proof = aes_gcm_open(&self.pending, &proof)?;
                if !same(&proof, &joined(&[&self.shared, &self.peer_point])) {
                    return Err(bad("the completion proof is wrong"));
                }
                self.key = Some(self.pending.clone());
                self.state = 2;
                None
            }
            (_, state, _) => return Err(bad(&format!("unexpected message in state {state}"))),
        };
        Ok(reply.map(|f| f.encode()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xiaomi::account::tests::{authority, device};

    fn run(client: &mut Handshake<'_>, server: &mut Handshake<'_>, first: Vec<u8>) -> Result<()> {
        let mut to_server = Some(first);
        while let Some(message) = to_server.take() {
            if let Some(reply) = server.handle(&message)?
                && let Some(next) = client.handle(&reply)?
            {
                to_server = Some(next);
            }
        }
        Ok(())
    }

    #[test]
    fn pairing_then_cached_certificates() {
        let ca = authority();
        let pc = device(&ca, "10086", "windows-pc", 4);
        let phone = device(&ca, "10086", "phone-1", 1);

        let (mut client, first) = Handshake::pair_client(&pc, 1).unwrap();
        let mut server = Handshake::pair_server(&phone, 4, Some(pc.short_id())).unwrap();
        run(&mut client, &mut server, first).unwrap();
        assert!(client.complete() && server.complete());
        assert_eq!(client.key(), server.key());
        let phone_seen = client.peer().unwrap().clone();
        let pc_seen = server.peer().unwrap().clone();
        assert_eq!(phone_seen.short_id, phone.short_id());
        assert_eq!(pc_seen.short_id, pc.short_id());

        // Later: the certificates are cached, only signatures cross.
        let (mut client, first) = Handshake::certificate_client(&phone, 4, pc_seen).unwrap();
        let mut server = Handshake::certificate_server(&pc, 1, phone_seen).unwrap();
        run(&mut client, &mut server, first).unwrap();
        assert!(client.complete() && server.complete());
        assert_eq!(client.key(), server.key());
    }

    #[test]
    fn strangers_are_refused() {
        let ca = authority();
        let pc = device(&ca, "10086", "windows-pc", 4);
        // Another account under the same issuer.
        let other = device(&ca, "20000", "phone-2", 1);
        let (mut client, first) = Handshake::pair_client(&pc, 1).unwrap();
        let mut server = Handshake::pair_server(&other, 4, None).unwrap();
        assert!(run(&mut client, &mut server, first).is_err());
        assert!(!client.complete());

        // Another issuer altogether.
        let foreign = device(&authority(), "10086", "phone-3", 1);
        let (mut client, first) = Handshake::pair_client(&pc, 1).unwrap();
        let mut server = Handshake::pair_server(&foreign, 4, None).unwrap();
        assert!(run(&mut client, &mut server, first).is_err());

        // A cached certificate that is not the one the device signs with.
        let phone = device(&ca, "10086", "phone-1", 1);
        let impostor = device(&ca, "10086", "phone-1", 1);
        let cached = Peer {
            certificate: phone.certificate().to_vec(),
            short_id: phone.short_id(),
        };
        let pc_cached = Peer {
            certificate: pc.certificate().to_vec(),
            short_id: pc.short_id(),
        };
        let (mut client, first) = Handshake::certificate_client(&impostor, 4, pc_cached).unwrap();
        let mut server = Handshake::certificate_server(&pc, 1, cached).unwrap();
        assert!(run(&mut client, &mut server, first).is_err());
        assert!(!server.complete());
    }

    #[test]
    fn frames_round_trip() {
        let s = suite(&[1; 32], 16, 8, &[4; 65]);
        for frame in [
            Frame::PairClientNotify { suite: s.clone() },
            Frame::PairServerNotify {
                suite: s.clone(),
                credential: vec![1, 2],
            },
            Frame::PairClientFinished {
                credential: vec![3],
                private_data: Some(vec![4]),
            },
            Frame::PairServerFinished { proof: vec![5] },
            Frame::CertificateNotify {
                suite: s.clone(),
                marker: 4,
            },
            Frame::CertificateReply {
                suite: s.clone(),
                signature: vec![6],
            },
            Frame::CertificateFinished {
                signature: vec![7],
                private_data: None,
            },
            Frame::CertificateProof { proof: vec![8] },
        ] {
            assert_eq!(Frame::decode(&frame.encode()).unwrap(), frame);
        }
    }
}
