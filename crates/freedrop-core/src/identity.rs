//! Long-term device identity (Ed25519).

use std::path::Path;

use ed25519_dalek::pkcs8::EncodePrivateKey;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use crate::id::{DeviceId, PublicKey};
use crate::keyfile;
use crate::util::random_bytes;
use crate::{Error, Result};

/// The device's long-term signing key.
///
/// The same key authenticates the TLS handshake (through a self-signed
/// certificate) and signs "my devices" membership records.
pub struct Identity {
    signing: SigningKey,
    public: PublicKey,
}

impl Identity {
    /// Create a brand new identity from operating system randomness.
    pub fn generate() -> Self {
        Self::from_seed(Zeroizing::new(random_bytes::<32>()))
    }

    pub fn from_seed(seed: Zeroizing<[u8; 32]>) -> Self {
        let signing = SigningKey::from_bytes(&seed);
        let public = PublicKey(signing.verifying_key().to_bytes());
        Identity { signing, public }
    }

    /// Load the identity stored at `path`, creating it on first use.
    ///
    /// On Windows the seed is encrypted with DPAPI for the current user; on
    /// other platforms it is stored unencrypted in a `0600` file. Both use the
    /// fixed `FDIK` header described in the `keyfile` module. A file that
    /// exists but cannot be read (including the bare seed early builds wrote)
    /// is an error: a new identity is never generated in its place.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        let seed = match keyfile::load(path)? {
            Some(seed) => seed,
            None => keyfile::create(path)?,
        };
        Ok(Self::from_seed(seed))
    }

    pub fn public_key(&self) -> PublicKey {
        self.public
    }

    pub fn device_id(&self) -> DeviceId {
        self.public.device_id()
    }

    pub fn sign(&self, message: &[u8]) -> [u8; 64] {
        self.signing.sign(message).to_bytes()
    }

    /// PKCS#8 encoding of the private key, for TLS stacks.
    pub fn to_pkcs8_der(&self) -> Result<Zeroizing<Vec<u8>>> {
        let doc = self
            .signing
            .to_pkcs8_der()
            .map_err(|e| Error::Crypto(format!("cannot encode private key: {e}")))?;
        Ok(Zeroizing::new(doc.as_bytes().to_vec()))
    }
}

/// Verify an Ed25519 signature made by `key`.
pub fn verify(key: &PublicKey, message: &[u8], signature: &[u8; 64]) -> bool {
    let Ok(verifying) = VerifyingKey::from_bytes(&key.0) else {
        return false;
    };
    verifying
        .verify_strict(message, &Signature::from_bytes(signature))
        .is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_and_verify() {
        let identity = Identity::generate();
        let sig = identity.sign(b"hello");
        assert!(verify(&identity.public_key(), b"hello", &sig));
        assert!(!verify(&identity.public_key(), b"hellp", &sig));
        let other = Identity::generate();
        assert!(!verify(&other.public_key(), b"hello", &sig));
    }

    #[test]
    fn identity_persists() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        let first = Identity::load_or_create(&path).unwrap();
        let second = Identity::load_or_create(&path).unwrap();
        assert_eq!(first.device_id(), second.device_id());
    }

    #[test]
    fn unreadable_key_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        std::fs::write(&path, [1u8; 33]).unwrap();
        assert!(Identity::load_or_create(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [1u8; 33]);
    }

    #[test]
    fn early_bare_seed_keeps_the_identity() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        std::fs::write(&path, [3u8; 32]).unwrap();
        let expected = Identity::from_seed(zeroize::Zeroizing::new([3u8; 32])).device_id();
        assert_eq!(
            Identity::load_or_create(&path).unwrap().device_id(),
            expected
        );
        assert_eq!(
            Identity::load_or_create(&path).unwrap().device_id(),
            expected
        );
        assert_ne!(std::fs::read(&path).unwrap(), [3u8; 32]);
    }

    #[test]
    fn pkcs8_export_works() {
        let der = Identity::generate().to_pkcs8_der().unwrap();
        assert!(der.len() > 32);
    }
}
