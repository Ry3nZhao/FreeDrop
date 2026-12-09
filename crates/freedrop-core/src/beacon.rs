//! Privacy preserving discovery tokens for the `mine` visibility.
//!
//! In `mine` mode a device must be recognisable by its paired devices without
//! revealing its name or any stable identifier to anyone else. Two tokens
//! derived from the group secret make that work:
//!
//! * A **beacon** is what the device announces instead of its identity: a
//!   fresh random nonce and a MAC over it keyed with the group secret and the
//!   announcer's device ID. Members test the MAC against every member they
//!   know; outsiders see random bytes that change with every rotation.
//! * A **knock** is what a member presents when connecting to a device that
//!   announced a beacon, *before* that device reveals its certificate (and
//!   thereby its stable public key). It proves knowledge of the group secret
//!   and is bound to the beacon's nonce so it expires with it.
//!
//! A knock can additionally be **bound** to some bytes of the request it
//! travels with (protocol version 2, see [`make_bound_knock`]): the side
//! channel introduction binds it to the asker's one-off X25519 key, so a
//! device in the middle cannot take a member's knock and swap in its own key
//! to get the answer (or the credentials of a direct link) sealed to itself.

use crate::id::DeviceId;
use crate::util::{ct_eq, hkdf32, hmac256, random_bytes};

pub const NONCE_LEN: usize = 8;
pub const TAG_LEN: usize = 16;
/// Encoded beacon size: nonce followed by tag.
pub const BEACON_LEN: usize = NONCE_LEN + TAG_LEN;
/// Tag bytes kept in the short form used where space is scarce (Bluetooth LE
/// advertisements). 96 bits are still far out of reach of guessing.
pub const SHORT_TAG_LEN: usize = 12;
/// Encoded size of the short form: nonce followed by the truncated tag.
pub const SHORT_BEACON_LEN: usize = NONCE_LEN + SHORT_TAG_LEN;
/// Encoded knock size: client nonce followed by tag.
pub const KNOCK_LEN: usize = NONCE_LEN + TAG_LEN;

/// Rotating, unlinkable stand-in for a device's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub nonce: [u8; NONCE_LEN],
    /// The tag; in a beacon parsed from the short form only the first
    /// `tag_len` bytes are meaningful and the rest is zero.
    pub tag: [u8; TAG_LEN],
    tag_len: usize,
}

fn beacon_tag(secret: &[u8; 32], device: &DeviceId, nonce: &[u8; NONCE_LEN]) -> [u8; TAG_LEN] {
    let key = hkdf32(secret, device.as_bytes(), b"freedrop/beacon/v1");
    let mac = hmac256(&key, &[nonce]);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&mac[..TAG_LEN]);
    tag
}

impl Beacon {
    /// Create a fresh beacon for `device`.
    pub fn new(secret: &[u8; 32], device: &DeviceId) -> Self {
        Self::with_nonce(secret, device, random_bytes())
    }

    pub fn with_nonce(secret: &[u8; 32], device: &DeviceId, nonce: [u8; NONCE_LEN]) -> Self {
        Beacon {
            nonce,
            tag: beacon_tag(secret, device, &nonce),
            tag_len: TAG_LEN,
        }
    }

    /// Does this beacon belong to `device` under `secret`?
    pub fn matches(&self, secret: &[u8; 32], device: &DeviceId) -> bool {
        let expected = beacon_tag(secret, device, &self.nonce);
        ct_eq(&expected[..self.tag_len], &self.tag[..self.tag_len])
    }

    /// The short form: the nonce and the first [`SHORT_TAG_LEN`] tag bytes.
    pub fn to_short_bytes(&self) -> [u8; SHORT_BEACON_LEN] {
        let mut out = [0u8; SHORT_BEACON_LEN];
        out[..NONCE_LEN].copy_from_slice(&self.nonce);
        out[NONCE_LEN..].copy_from_slice(&self.tag[..SHORT_TAG_LEN]);
        out
    }

    pub fn to_bytes(&self) -> [u8; BEACON_LEN] {
        let mut out = [0u8; BEACON_LEN];
        out[..NONCE_LEN].copy_from_slice(&self.nonce);
        out[NONCE_LEN..].copy_from_slice(&self.tag);
        out
    }

    /// Parse the full or the short form.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let tag_len = match bytes.len() {
            BEACON_LEN => TAG_LEN,
            SHORT_BEACON_LEN => SHORT_TAG_LEN,
            _ => return None,
        };
        let mut nonce = [0u8; NONCE_LEN];
        let mut tag = [0u8; TAG_LEN];
        nonce.copy_from_slice(&bytes[..NONCE_LEN]);
        tag[..tag_len].copy_from_slice(&bytes[NONCE_LEN..]);
        Some(Beacon {
            nonce,
            tag,
            tag_len,
        })
    }
}

/// Separates bound knocks from plain ones; the MAC input of a plain knock
/// is exactly 16 bytes, a bound one is always longer.
const BIND_LABEL: &[u8] = b"freedrop/knock-bind/v2";

fn knock_tag(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    client_nonce: &[u8; NONCE_LEN],
    binding: Option<&[u8]>,
) -> [u8; TAG_LEN] {
    let key = hkdf32(secret, server.as_bytes(), b"freedrop/knock/v1");
    let mac = match binding {
        None => hmac256(&key, &[server_nonce, client_nonce]),
        Some(binding) => hmac256(&key, &[server_nonce, client_nonce, BIND_LABEL, binding]),
    };
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&mac[..TAG_LEN]);
    tag
}

fn build_knock(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    binding: Option<&[u8]>,
) -> [u8; KNOCK_LEN] {
    let client_nonce: [u8; NONCE_LEN] = random_bytes();
    let tag = knock_tag(secret, server, server_nonce, &client_nonce, binding);
    let mut out = [0u8; KNOCK_LEN];
    out[..NONCE_LEN].copy_from_slice(&client_nonce);
    out[NONCE_LEN..].copy_from_slice(&tag);
    out
}

fn check_knock(
    knock: &[u8],
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    binding: Option<&[u8]>,
) -> Option<[u8; NONCE_LEN]> {
    if knock.len() != KNOCK_LEN {
        return None;
    }
    let mut client_nonce = [0u8; NONCE_LEN];
    client_nonce.copy_from_slice(&knock[..NONCE_LEN]);
    let expected = knock_tag(secret, server, server_nonce, &client_nonce, binding);
    ct_eq(&expected, &knock[NONCE_LEN..]).then_some(client_nonce)
}

/// Build a knock for connecting to `server`, whose current beacon carries
/// `server_nonce`.
pub fn make_knock(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
) -> [u8; KNOCK_LEN] {
    build_knock(secret, server, server_nonce, None)
}

/// Like [`make_knock`], but the tag also covers `binding`: the knock is only
/// good together with exactly these bytes. Same size and layout as a plain
/// knock; a bound knock never verifies as a plain one and vice versa.
pub fn make_bound_knock(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    binding: &[u8],
) -> [u8; KNOCK_LEN] {
    build_knock(secret, server, server_nonce, Some(binding))
}

/// Server side check. On success returns the client nonce so the caller can
/// reject replays.
pub fn verify_knock(
    knock: &[u8],
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
) -> Option<[u8; NONCE_LEN]> {
    check_knock(knock, secret, server, server_nonce, None)
}

/// Server side check of a [`make_bound_knock`] knock against `binding`.
pub fn verify_bound_knock(
    knock: &[u8],
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    binding: &[u8],
) -> Option<[u8; NONCE_LEN]> {
    check_knock(knock, secret, server, server_nonce, Some(binding))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> DeviceId {
        DeviceId::from_public_key(&[n; 32])
    }

    #[test]
    fn beacon_is_recognised_only_with_secret_and_device() {
        let secret = [1u8; 32];
        let beacon = Beacon::new(&secret, &id(1));
        assert!(beacon.matches(&secret, &id(1)));
        assert!(!beacon.matches(&secret, &id(2)));
        assert!(!beacon.matches(&[2u8; 32], &id(1)));
    }

    #[test]
    fn beacons_are_unlinkable_across_rotations() {
        let secret = [1u8; 32];
        let a = Beacon::new(&secret, &id(1));
        let b = Beacon::new(&secret, &id(1));
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.tag, b.tag);
    }

    #[test]
    fn beacon_bytes_roundtrip() {
        let beacon = Beacon::new(&[3u8; 32], &id(4));
        assert_eq!(Beacon::from_bytes(&beacon.to_bytes()), Some(beacon));
        assert_eq!(Beacon::from_bytes(&[0u8; 5]), None);
    }

    #[test]
    fn short_form_is_recognised_like_the_full_one() {
        let secret = [3u8; 32];
        let full = Beacon::new(&secret, &id(4));
        let short = Beacon::from_bytes(&full.to_short_bytes()).unwrap();
        assert_eq!(short.nonce, full.nonce);
        assert!(short.matches(&secret, &id(4)));
        assert!(!short.matches(&secret, &id(5)));
        assert!(!short.matches(&[4u8; 32], &id(4)));
        let mut forged = full.to_short_bytes();
        forged[SHORT_BEACON_LEN - 1] ^= 1;
        assert!(
            !Beacon::from_bytes(&forged)
                .unwrap()
                .matches(&secret, &id(4))
        );
    }

    #[test]
    fn knock_binds_secret_server_and_nonce() {
        let secret = [9u8; 32];
        let nonce = [5u8; NONCE_LEN];
        let knock = make_knock(&secret, &id(1), &nonce);
        assert!(verify_knock(&knock, &secret, &id(1), &nonce).is_some());
        assert!(verify_knock(&knock, &[8u8; 32], &id(1), &nonce).is_none());
        assert!(verify_knock(&knock, &secret, &id(2), &nonce).is_none());
        assert!(verify_knock(&knock, &secret, &id(1), &[6u8; NONCE_LEN]).is_none());
        assert!(verify_knock(&knock[1..], &secret, &id(1), &nonce).is_none());
        let other = make_knock(&secret, &id(1), &nonce);
        assert_ne!(knock, other, "client nonces must differ");
    }

    #[test]
    fn bound_knocks_only_verify_with_their_binding() {
        let secret = [9u8; 32];
        let nonce = [5u8; NONCE_LEN];
        let knock = make_bound_knock(&secret, &id(1), &nonce, b"key A");
        assert!(verify_bound_knock(&knock, &secret, &id(1), &nonce, b"key A").is_some());
        // Someone in the middle swapping in their own key.
        assert!(verify_bound_knock(&knock, &secret, &id(1), &nonce, b"key B").is_none());
        // Stripping the binding (downgrade to a plain knock) does not work.
        assert!(verify_knock(&knock, &secret, &id(1), &nonce).is_none());
        // Nor does presenting a plain knock as a bound one.
        let plain = make_knock(&secret, &id(1), &nonce);
        assert!(verify_bound_knock(&plain, &secret, &id(1), &nonce, b"").is_none());
        assert!(verify_bound_knock(&knock, &[8u8; 32], &id(1), &nonce, b"key A").is_none());
    }
}
