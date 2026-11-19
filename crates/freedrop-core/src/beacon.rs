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

use crate::id::DeviceId;
use crate::util::{ct_eq, hkdf32, hmac256, random_bytes};

pub const NONCE_LEN: usize = 8;
pub const TAG_LEN: usize = 16;
/// Encoded beacon size: nonce followed by tag.
pub const BEACON_LEN: usize = NONCE_LEN + TAG_LEN;
/// Encoded knock size: client nonce followed by tag.
pub const KNOCK_LEN: usize = NONCE_LEN + TAG_LEN;

/// Rotating, unlinkable stand-in for a device's identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Beacon {
    pub nonce: [u8; NONCE_LEN],
    pub tag: [u8; TAG_LEN],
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
        }
    }

    /// Does this beacon belong to `device` under `secret`?
    pub fn matches(&self, secret: &[u8; 32], device: &DeviceId) -> bool {
        ct_eq(&beacon_tag(secret, device, &self.nonce), &self.tag)
    }

    pub fn to_bytes(&self) -> [u8; BEACON_LEN] {
        let mut out = [0u8; BEACON_LEN];
        out[..NONCE_LEN].copy_from_slice(&self.nonce);
        out[NONCE_LEN..].copy_from_slice(&self.tag);
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != BEACON_LEN {
            return None;
        }
        let mut nonce = [0u8; NONCE_LEN];
        let mut tag = [0u8; TAG_LEN];
        nonce.copy_from_slice(&bytes[..NONCE_LEN]);
        tag.copy_from_slice(&bytes[NONCE_LEN..]);
        Some(Beacon { nonce, tag })
    }
}

fn knock_tag(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
    client_nonce: &[u8; NONCE_LEN],
) -> [u8; TAG_LEN] {
    let key = hkdf32(secret, server.as_bytes(), b"freedrop/knock/v1");
    let mac = hmac256(&key, &[server_nonce, client_nonce]);
    let mut tag = [0u8; TAG_LEN];
    tag.copy_from_slice(&mac[..TAG_LEN]);
    tag
}

/// Build a knock for connecting to `server`, whose current beacon carries
/// `server_nonce`.
pub fn make_knock(
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
) -> [u8; KNOCK_LEN] {
    let client_nonce: [u8; NONCE_LEN] = random_bytes();
    let tag = knock_tag(secret, server, server_nonce, &client_nonce);
    let mut out = [0u8; KNOCK_LEN];
    out[..NONCE_LEN].copy_from_slice(&client_nonce);
    out[NONCE_LEN..].copy_from_slice(&tag);
    out
}

/// Server side check. On success returns the client nonce so the caller can
/// reject replays.
pub fn verify_knock(
    knock: &[u8],
    secret: &[u8; 32],
    server: &DeviceId,
    server_nonce: &[u8; NONCE_LEN],
) -> Option<[u8; NONCE_LEN]> {
    if knock.len() != KNOCK_LEN {
        return None;
    }
    let mut client_nonce = [0u8; NONCE_LEN];
    client_nonce.copy_from_slice(&knock[..NONCE_LEN]);
    let expected = knock_tag(secret, server, server_nonce, &client_nonce);
    ct_eq(&expected, &knock[NONCE_LEN..]).then_some(client_nonce)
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
}
