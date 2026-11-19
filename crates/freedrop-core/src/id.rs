//! Identifiers: public keys, device IDs and transfer IDs.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::util::{base32_decode, base32_encode, random_bytes, sha256};

/// A raw Ed25519 public key: the long-term identity of a device.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PublicKey(#[serde(with = "crate::util::bytes")] pub [u8; 32]);

impl PublicKey {
    /// The device ID is the fingerprint of the public key.
    pub fn device_id(&self) -> DeviceId {
        DeviceId::from_public_key(&self.0)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Debug for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PublicKey({})", self.device_id())
    }
}

/// Stable device identifier: the first 160 bits of
/// `SHA-256("freedrop/device-id/v1" || ed25519_public_key)`.
///
/// Rendered as 32 lower-case base32 characters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId([u8; DeviceId::LEN]);

impl DeviceId {
    pub const LEN: usize = 20;

    pub fn from_public_key(key: &[u8; 32]) -> Self {
        let digest = sha256(&[b"freedrop/device-id/v1", key]);
        let mut id = [0u8; Self::LEN];
        id.copy_from_slice(&digest[..Self::LEN]);
        DeviceId(id)
    }

    pub fn from_bytes(bytes: [u8; Self::LEN]) -> Self {
        DeviceId(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Short prefix that is convenient in logs and terminals.
    pub fn short(&self) -> String {
        self.to_string()[..8].to_string()
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&base32_encode(&self.0))
    }
}

impl fmt::Debug for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "DeviceId({self})")
    }
}

impl FromStr for DeviceId {
    type Err = crate::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = base32_decode(s.trim())
            .ok_or_else(|| crate::Error::InvalidInput("device id is not valid base32".into()))?;
        let bytes: [u8; Self::LEN] = raw
            .try_into()
            .map_err(|_| crate::Error::InvalidInput("device id has the wrong length".into()))?;
        Ok(DeviceId(bytes))
    }
}

impl Serialize for DeviceId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DeviceId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// Random 128-bit transfer identifier, rendered as 32 hex characters.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferId([u8; 16]);

impl TransferId {
    pub fn random() -> Self {
        TransferId(random_bytes())
    }

    pub fn from_bytes(bytes: [u8; 16]) -> Self {
        TransferId(bytes)
    }

    pub fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }

    pub fn short(&self) -> String {
        self.to_string()[..8].to_string()
    }
}

impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&data_encoding::HEXLOWER.encode(&self.0))
    }
}

impl fmt::Debug for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TransferId({self})")
    }
}

impl FromStr for TransferId {
    type Err = crate::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let raw = data_encoding::HEXLOWER_PERMISSIVE
            .decode(s.trim().as_bytes())
            .map_err(|_| crate::Error::InvalidInput("transfer id is not valid hex".into()))?;
        let bytes: [u8; 16] = raw
            .try_into()
            .map_err(|_| crate::Error::InvalidInput("transfer id has the wrong length".into()))?;
        Ok(TransferId(bytes))
    }
}

impl Serialize for TransferId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TransferId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_id_text_roundtrip() {
        let id = DeviceId::from_public_key(&[7u8; 32]);
        let text = id.to_string();
        assert_eq!(text.len(), 32);
        assert_eq!(text.parse::<DeviceId>().unwrap(), id);
        assert_eq!(text.to_uppercase().parse::<DeviceId>().unwrap(), id);
        assert!("not-an-id".parse::<DeviceId>().is_err());
    }

    #[test]
    fn device_id_depends_on_key() {
        assert_ne!(
            DeviceId::from_public_key(&[1u8; 32]),
            DeviceId::from_public_key(&[2u8; 32])
        );
    }

    #[test]
    fn transfer_id_roundtrip() {
        let id = TransferId::random();
        assert_eq!(id.to_string().parse::<TransferId>().unwrap(), id);
    }
}
