//! LocalSend's TLS: a long-lived self-signed certificate whose SHA-256 is
//! the device's fingerprint.
//!
//! * As a client FreeDrop pins the server certificate to the fingerprint the
//!   device announced (or, when adding a device by address, records the one
//!   it presents: trust on first use), and presents its own certificate.
//! * As a server FreeDrop asks for a client certificate without requiring
//!   one. When the sender presents one, its fingerprint identifies the
//!   sender; when it does not, the sender is unauthenticated.

use std::path::Path;
use std::sync::{Arc, Mutex};

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme,
};
use sha2::{Digest, Sha256};

use crate::{Error, Result};

fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// SHA-256 of a certificate, upper-case hex (as LocalSend writes it).
pub fn fingerprint(der: &[u8]) -> String {
    data_encoding::HEXUPPER.encode(&Sha256::digest(der))
}

/// Fingerprints are compared without regard to case.
pub fn same_fingerprint(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

/// This device's LocalSend certificate.
#[derive(Clone)]
pub struct Identity {
    cert: CertificateDer<'static>,
    key: Arc<PrivatePkcs8KeyDer<'static>>,
    pub fingerprint: String,
}

impl Identity {
    /// Load `cert.der` / `key.der` from `dir`, or create them.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        let cert_path = dir.join("cert.der");
        let key_path = dir.join("key.der");
        if let (Ok(cert), Ok(key)) = (std::fs::read(&cert_path), std::fs::read(&key_path)) {
            return Ok(Self::from_der(cert, key));
        }
        let fresh = Self::generate()?;
        std::fs::create_dir_all(dir)?;
        write_private(&key_path, fresh.key.secret_pkcs8_der())?;
        std::fs::write(&cert_path, fresh.cert.as_ref())?;
        Ok(fresh)
    }

    /// A new certificate that is not saved anywhere.
    pub fn generate() -> Result<Self> {
        let certified = rcgen::generate_simple_self_signed(vec!["localsend".to_owned()])
            .map_err(|e| Error::Tls(e.to_string()))?;
        Ok(Self::from_der(
            certified.cert.der().to_vec(),
            certified.signing_key.serialize_der(),
        ))
    }

    fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Self {
        let fingerprint = fingerprint(&cert);
        Self {
            cert: CertificateDer::from(cert),
            key: Arc::new(PrivatePkcs8KeyDer::from(key)),
            fingerprint,
        }
    }

    fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }

    pub fn server_config(&self) -> Result<Arc<ServerConfig>> {
        let mut config = ServerConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Tls(e.to_string()))?
            .with_client_cert_verifier(Arc::new(AnyClientCert))
            .with_single_cert(vec![self.cert.clone()], self.key())
            .map_err(|e| Error::Tls(e.to_string()))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Arc::new(config))
    }

    /// A client configuration that only accepts a server whose certificate
    /// has fingerprint `expected`; with `None` any certificate is accepted
    /// and its fingerprint recorded in the returned [`PinResult`].
    pub fn client_config(&self, expected: Option<&str>) -> Result<(Arc<ClientConfig>, PinResult)> {
        let pin = Arc::new(Pin {
            expected: expected.map(str::to_owned),
            seen: Mutex::new(None),
            provider: provider(),
        });
        let mut config = ClientConfig::builder_with_provider(provider())
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Tls(e.to_string()))?
            .dangerous()
            .with_custom_certificate_verifier(pin.clone())
            .with_client_auth_cert(vec![self.cert.clone()], self.key())
            .map_err(|e| Error::Tls(e.to_string()))?;
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok((Arc::new(config), PinResult(pin)))
    }
}

/// What the server presented during a client handshake.
#[derive(Clone)]
pub struct PinResult(Arc<Pin>);

impl PinResult {
    /// Fingerprint of the server certificate seen, if the handshake got that far.
    pub fn seen(&self) -> Option<String> {
        self.0.seen.lock().unwrap().clone()
    }

    /// The handshake failed because the certificate did not match.
    pub fn mismatched(&self) -> bool {
        match (&self.0.expected, self.seen()) {
            (Some(expected), Some(seen)) => !same_fingerprint(expected, &seen),
            _ => false,
        }
    }
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    f.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    // The data directory sits in the user's profile, whose ACL keeps other
    // users out. (Not DPAPI-wrapped yet: see docs/INTEROP.md section 12.)
    std::fs::write(path, bytes)
}

#[derive(Debug)]
struct Pin {
    expected: Option<String>,
    seen: Mutex<Option<String>>,
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for Pin {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let seen = fingerprint(end_entity.as_ref());
        *self.seen.lock().unwrap() = Some(seen.clone());
        match &self.expected {
            Some(expected) if !same_fingerprint(expected, &seen) => {
                Err(rustls::Error::InvalidCertificate(
                    rustls::CertificateError::ApplicationVerificationFailure,
                ))
            }
            _ => Ok(ServerCertVerified::assertion()),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

/// Asks for a client certificate, accepts any (self-signed) one and none.
/// The handshake still proves possession of the key, so the certificate's
/// fingerprint identifies the client.
#[derive(Debug)]
struct AnyClientCert;

impl ClientCertVerifier for AnyClientCert {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        false
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}
