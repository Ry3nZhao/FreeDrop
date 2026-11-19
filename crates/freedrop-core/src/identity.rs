//! Long-term device identity (Ed25519).

use std::fs;
use std::io::Write;
use std::path::Path;

use ed25519_dalek::pkcs8::EncodePrivateKey;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use crate::id::{DeviceId, PublicKey};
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
    /// The file holds the raw 32 byte seed. On Unix it is created with mode
    /// `0600`; on Windows it inherits the per-user ACL of the profile folder.
    pub fn load_or_create(path: &Path) -> Result<Self> {
        match fs::read(path) {
            Ok(raw) => {
                let raw = Zeroizing::new(raw);
                let seed: [u8; 32] = raw.as_slice().try_into().map_err(|_| {
                    Error::Storage(format!("{} is not a valid identity key", path.display()))
                })?;
                Ok(Self::from_seed(Zeroizing::new(seed)))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let seed = Zeroizing::new(random_bytes::<32>());
                write_secret_file(path, seed.as_slice())?;
                Ok(Self::from_seed(seed))
            }
            Err(err) => Err(err.into()),
        }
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

fn write_secret_file(path: &Path, contents: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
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
        assert_eq!(fs::read(&path).unwrap().len(), 32);
    }

    #[test]
    fn pkcs8_export_works() {
        let der = Identity::generate().to_pkcs8_der().unwrap();
        assert!(der.len() > 32);
    }
}
