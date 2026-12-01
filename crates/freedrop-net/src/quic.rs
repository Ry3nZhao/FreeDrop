//! QUIC transport.
//!
//! Every connection is TLS 1.3 with mutual authentication. Both sides present
//! a self-signed certificate generated from their long-term Ed25519 device
//! key; nothing in the certificate is trusted except the public key, whose
//! fingerprint is the device ID. The dialling side pins the device ID it
//! expects, the listening side learns who called from the client certificate.
//!
//! The server name indication doubles as the pre-authentication "knock" (see
//! `freedrop_core::beacon`): the listener consults its admission gate while
//! processing the ClientHello and sends no certificate - and thereby no
//! stable identifier - to callers that are not admitted.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use freedrop_core::backend::{
    AdmissionGate, BiStream, ConnectOptions, Connection, PeerAddr, Transport, transport_error,
};
use freedrop_core::{DeviceId, Error, Identity, PublicKey, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::{ClientHello, ParsedCertificate, ResolvesServerCert};
use rustls::sign::CertifiedKey;
use rustls::{DigitallySignedStruct, DistinguishedName, SignatureScheme};
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinSet;
use tracing::debug;

/// ALPN protocol identifier.
pub const ALPN: &[u8] = b"freedrop/1";

/// Server name used when no knock is sent.
const SNI_PLAIN: &str = "peer.freedrop";
/// Server names carrying a knock look like `k<base32>.freedrop`.
const SNI_SUFFIX: &str = ".freedrop";
/// Delay between connection attempts to successive candidate addresses.
const STAGGER: Duration = Duration::from_millis(250);

/// DER prefix of an Ed25519 SubjectPublicKeyInfo; the 32 key bytes follow.
const ED25519_SPKI_PREFIX: [u8; 12] = [
    0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
];

type SharedGate = Arc<RwLock<Option<Arc<dyn AdmissionGate>>>>;

/// QUIC implementation of [`Transport`].
pub struct QuicTransport {
    endpoint: quinn::Endpoint,
    local: SocketAddr,
    provider: Arc<CryptoProvider>,
    certificate: CertificateDer<'static>,
    private_key: PrivatePkcs8KeyDer<'static>,
    gate: SharedGate,
    incoming: Mutex<mpsc::Receiver<Arc<dyn Connection>>>,
}

impl QuicTransport {
    /// Bind a UDP socket and start listening. Use port 0 for an ephemeral
    /// port. Must be called from within a Tokio runtime.
    pub fn bind(identity: &Identity, addr: SocketAddr) -> Result<Arc<Self>> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let pkcs8 = identity.to_pkcs8_der()?;
        let private_key = PrivatePkcs8KeyDer::from(pkcs8.to_vec());
        let certificate = self_signed_certificate(&private_key)?;
        let gate: SharedGate = Arc::default();

        let signing_key = provider
            .key_provider
            .load_private_key(PrivateKeyDer::Pkcs8(private_key.clone_key()))
            .map_err(transport_error)?;
        let certified = Arc::new(CertifiedKey::new(vec![certificate.clone()], signing_key));
        let mut tls = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(transport_error)?
            .with_client_cert_verifier(Arc::new(AnyDevice {
                algorithms: provider.signature_verification_algorithms,
            }))
            .with_cert_resolver(Arc::new(GatedResolver {
                certified,
                gate: gate.clone(),
            }));
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(
            QuicServerConfig::try_from(tls).map_err(transport_error)?,
        ));
        server.transport_config(Arc::new(transport_config()));

        let endpoint = quinn::Endpoint::server(server, addr)?;
        let local = endpoint.local_addr()?;

        // Run handshakes concurrently so one slow peer cannot stall others.
        let (tx, rx) = mpsc::channel::<Arc<dyn Connection>>(32);
        let acceptor = endpoint.clone();
        tokio::spawn(async move {
            while let Some(incoming) = acceptor.accept().await {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let remote = incoming.remote_address();
                    match incoming.await {
                        Ok(conn) => match QuicConnection::new(conn) {
                            Ok(conn) => {
                                let _ = tx.send(Arc::new(conn)).await;
                            }
                            Err(err) => debug!("rejecting connection from {remote}: {err}"),
                        },
                        Err(err) => debug!("handshake with {remote} failed: {err}"),
                    }
                });
            }
        });

        Ok(Arc::new(QuicTransport {
            endpoint,
            local,
            provider,
            certificate,
            private_key,
            gate,
            incoming: Mutex::new(rx),
        }))
    }

    /// The bound socket address.
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    fn client_config(&self, expected: Option<DeviceId>) -> Result<quinn::ClientConfig> {
        let mut tls = rustls::ClientConfig::builder_with_provider(self.provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(transport_error)?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinnedDevice {
                expected,
                algorithms: self.provider.signature_verification_algorithms,
            }))
            .with_client_auth_cert(
                vec![self.certificate.clone()],
                PrivateKeyDer::Pkcs8(self.private_key.clone_key()),
            )
            .map_err(transport_error)?;
        tls.alpn_protocols = vec![ALPN.to_vec()];
        let mut client = quinn::ClientConfig::new(Arc::new(
            QuicClientConfig::try_from(tls).map_err(transport_error)?,
        ));
        client.transport_config(Arc::new(transport_config()));
        Ok(client)
    }
}

fn transport_config() -> quinn::TransportConfig {
    let mut config = quinn::TransportConfig::default();
    config
        .max_idle_timeout(Some(quinn::VarInt::from_u32(30_000).into()))
        // Keeps the connection alive while a request waits for the user.
        .keep_alive_interval(Some(Duration::from_secs(5)))
        .max_concurrent_bidi_streams(quinn::VarInt::from_u32(64))
        .max_concurrent_uni_streams(quinn::VarInt::from_u32(0))
        // Generous windows: this is a LAN bulk-transfer protocol.
        .stream_receive_window(quinn::VarInt::from_u32(16 * 1024 * 1024))
        .receive_window(quinn::VarInt::from_u32(64 * 1024 * 1024))
        .send_window(64 * 1024 * 1024);
    config
}

fn self_signed_certificate(key: &PrivatePkcs8KeyDer<'_>) -> Result<CertificateDer<'static>> {
    let key_pair = rcgen::KeyPair::from_pkcs8_der_and_sign_algo(key, &rcgen::PKCS_ED25519)
        .map_err(|e| Error::Crypto(format!("cannot use device key for TLS: {e}")))?;
    let params = rcgen::CertificateParams::new(vec!["freedrop".to_string()])
        .map_err(|e| Error::Crypto(format!("cannot build certificate: {e}")))?;
    let certificate = params
        .self_signed(&key_pair)
        .map_err(|e| Error::Crypto(format!("cannot sign certificate: {e}")))?;
    Ok(certificate.der().clone())
}

/// Extract the Ed25519 public key from a certificate, properly parsing the
/// X.509 structure (the same parser later verifies the handshake signature
/// against this very key).
fn ed25519_key(certificate: &CertificateDer<'_>) -> std::result::Result<[u8; 32], rustls::Error> {
    let parsed = ParsedCertificate::try_from(certificate)?;
    let spki = parsed.subject_public_key_info();
    let der: &[u8] = spki.as_ref();
    if der.len() != ED25519_SPKI_PREFIX.len() + 32
        || der[..ED25519_SPKI_PREFIX.len()] != ED25519_SPKI_PREFIX
    {
        return Err(rustls::Error::General(
            "peer certificate does not carry an Ed25519 key".into(),
        ));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&der[ED25519_SPKI_PREFIX.len()..]);
    Ok(key)
}

fn knock_to_sni(knock: Option<&[u8]>) -> String {
    match knock {
        Some(knock) => format!(
            "k{}{SNI_SUFFIX}",
            data_encoding::BASE32_NOPAD
                .encode(knock)
                .to_ascii_lowercase()
        ),
        None => SNI_PLAIN.to_string(),
    }
}

fn sni_to_knock(server_name: &str) -> Option<Vec<u8>> {
    let label = server_name.strip_suffix(SNI_SUFFIX)?.strip_prefix('k')?;
    if label.len() > 120 {
        return None;
    }
    data_encoding::BASE32_NOPAD
        .decode(label.to_ascii_uppercase().as_bytes())
        .ok()
}

/// Hands out the server certificate only to admitted callers.
struct GatedResolver {
    certified: Arc<CertifiedKey>,
    gate: SharedGate,
}

impl std::fmt::Debug for GatedResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GatedResolver")
    }
}

impl ResolvesServerCert for GatedResolver {
    fn resolve(&self, client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let knock = client_hello.server_name().and_then(sni_to_knock);
        let gate = self.gate.read().ok()?.clone()?;
        gate.admit(knock.as_deref()).then(|| self.certified.clone())
    }
}

/// Client side verifier: accepts exactly the expected device (or, when
/// joining a pairing with an anonymous host, any device).
#[derive(Debug)]
struct PinnedDevice {
    expected: Option<DeviceId>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl ServerCertVerifier for PinnedDevice {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let key = ed25519_key(end_entity)?;
        if let Some(expected) = self.expected
            && DeviceId::from_public_key(&key) != expected
        {
            return Err(rustls::Error::General(
                "the peer is not the expected device".into(),
            ));
        }
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not supported".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Server side verifier: any device with a well-formed Ed25519 certificate
/// may connect; who it is gets decided by the application.
#[derive(Debug)]
struct AnyDevice {
    algorithms: WebPkiSupportedAlgorithms,
}

impl ClientCertVerifier for AnyDevice {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> std::result::Result<ClientCertVerified, rustls::Error> {
        ed25519_key(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not supported".into()))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ED25519]
    }
}

/// Order candidate addresses: same subnet as one of our interfaces first,
/// then other private addresses, loopback and link-local last.
fn rank_addresses(addrs: &mut [SocketAddr]) {
    let interfaces: Vec<(Ipv4Addr, Ipv4Addr)> = if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.addr {
            if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some((v4.ip, v4.netmask)),
            _ => None,
        })
        .collect();
    addrs.sort_by_key(|addr| address_rank(addr.ip(), &interfaces));
}

fn address_rank(ip: IpAddr, interfaces: &[(Ipv4Addr, Ipv4Addr)]) -> u8 {
    let IpAddr::V4(ip) = ip else { return 5 };
    let same_subnet = interfaces.iter().any(|(local, mask)| {
        let mask = u32::from(*mask);
        mask != 0 && u32::from(*local) & mask == u32::from(ip) & mask
    });
    if ip.is_link_local() {
        4
    } else if same_subnet {
        0
    } else if ip.is_private() {
        1
    } else if ip.is_loopback() {
        3
    } else {
        2
    }
}

#[async_trait]
impl Transport for QuicTransport {
    fn name(&self) -> &'static str {
        "quic"
    }

    fn local_endpoints(&self) -> Vec<PeerAddr> {
        vec![PeerAddr::Quic(self.local)]
    }

    fn reachable_endpoints(&self) -> Vec<PeerAddr> {
        if !self.local.ip().is_unspecified() {
            return vec![PeerAddr::Quic(self.local)];
        }
        // Bound to every interface: one endpoint per interface address.
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => Some(PeerAddr::Quic(
                    SocketAddr::new(IpAddr::V4(v4.ip), self.local.port()),
                )),
                _ => None,
            })
            .collect()
    }

    fn supports(&self, addr: &PeerAddr) -> bool {
        // The socket is IPv4; see README for the IPv6 status.
        matches!(addr, PeerAddr::Quic(addr) if addr.is_ipv4() == self.local.is_ipv4())
    }

    fn set_gate(&self, gate: Arc<dyn AdmissionGate>) {
        if let Ok(mut slot) = self.gate.write() {
            *slot = Some(gate);
        }
    }

    async fn connect(
        &self,
        addrs: &[PeerAddr],
        options: ConnectOptions,
    ) -> Result<Arc<dyn Connection>> {
        let mut targets: Vec<SocketAddr> = addrs
            .iter()
            .filter(|addr| self.supports(addr))
            .filter_map(|addr| match addr {
                PeerAddr::Quic(addr) => Some(*addr),
                _ => None,
            })
            .collect();
        targets.dedup();
        if targets.is_empty() {
            return Err(Error::Transport("no usable address".into()));
        }
        rank_addresses(&mut targets);
        let client = self.client_config(options.expected_peer)?;
        let server_name = knock_to_sni(options.knock.as_deref());

        // Try the candidates in order with a small head start each; the
        // first completed handshake wins.
        let mut attempts = JoinSet::new();
        for (index, addr) in targets.into_iter().enumerate() {
            let endpoint = self.endpoint.clone();
            let client = client.clone();
            let server_name = server_name.clone();
            attempts.spawn(async move {
                tokio::time::sleep(STAGGER * index as u32).await;
                let connecting = endpoint
                    .connect_with(client, addr, &server_name)
                    .map_err(transport_error)?;
                let conn = connecting
                    .await
                    .map_err(|e| Error::Transport(format!("{addr}: {e}")))?;
                QuicConnection::new(conn)
            });
        }
        let mut last = Error::Transport("connection failed".into());
        while let Some(joined) = attempts.join_next().await {
            match joined {
                Ok(Ok(conn)) => return Ok(Arc::new(conn)),
                Ok(Err(err)) => {
                    debug!("connection attempt failed: {err}");
                    last = err;
                }
                Err(_) => {}
            }
        }
        Err(last)
    }

    async fn accept(&self) -> Option<Arc<dyn Connection>> {
        self.incoming.lock().await.recv().await
    }

    async fn shutdown(&self) {
        self.endpoint.close(quinn::VarInt::from_u32(0), b"shutdown");
        let _ = tokio::time::timeout(Duration::from_secs(1), self.endpoint.wait_idle()).await;
    }
}

/// One QUIC connection.
struct QuicConnection {
    conn: quinn::Connection,
    peer: PublicKey,
}

impl QuicConnection {
    fn new(conn: quinn::Connection) -> Result<Self> {
        let certificates = conn
            .peer_identity()
            .and_then(|identity| identity.downcast::<Vec<CertificateDer<'static>>>().ok())
            .ok_or_else(|| Error::Transport("peer presented no certificate".into()))?;
        let end_entity = certificates
            .first()
            .ok_or_else(|| Error::Transport("peer presented no certificate".into()))?;
        let key = ed25519_key(end_entity).map_err(transport_error)?;
        Ok(QuicConnection {
            conn,
            peer: PublicKey(key),
        })
    }
}

#[async_trait]
impl Connection for QuicConnection {
    fn peer_key(&self) -> PublicKey {
        self.peer
    }

    fn remote(&self) -> String {
        self.conn.remote_address().to_string()
    }

    async fn open_stream(&self) -> Result<BiStream> {
        let (send, recv) = self.conn.open_bi().await.map_err(transport_error)?;
        Ok(BiStream {
            send: Box::new(send),
            recv: Box::new(recv),
        })
    }

    async fn accept_stream(&self) -> Result<BiStream> {
        let (send, recv) = self.conn.accept_bi().await.map_err(transport_error)?;
        Ok(BiStream {
            send: Box::new(send),
            recv: Box::new(recv),
        })
    }

    fn close(&self, code: u32, reason: &str) {
        self.conn
            .close(quinn::VarInt::from_u32(code), reason.as_bytes());
    }

    fn peer_close_code(&self) -> Option<u32> {
        match self.conn.close_reason()? {
            quinn::ConnectionError::ApplicationClosed(close) => {
                u32::try_from(close.error_code.into_inner()).ok()
            }
            _ => None,
        }
    }

    async fn closed(&self) {
        self.conn.closed().await;
    }

    fn is_closed(&self) -> bool {
        self.conn.close_reason().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certificate_carries_the_device_key() {
        let identity = Identity::generate();
        let pkcs8 = identity.to_pkcs8_der().unwrap();
        let certificate =
            self_signed_certificate(&PrivatePkcs8KeyDer::from(pkcs8.to_vec())).unwrap();
        let key = ed25519_key(&certificate).unwrap();
        assert_eq!(PublicKey(key), identity.public_key());
        assert_eq!(DeviceId::from_public_key(&key), identity.device_id());
    }

    #[test]
    fn non_ed25519_certificates_are_rejected() {
        let key_pair = rcgen::KeyPair::generate().unwrap(); // ECDSA P-256
        let certificate = rcgen::CertificateParams::new(vec!["x".to_string()])
            .unwrap()
            .self_signed(&key_pair)
            .unwrap();
        assert!(ed25519_key(certificate.der()).is_err());
        assert!(ed25519_key(&CertificateDer::from(vec![1u8, 2, 3])).is_err());
    }

    #[test]
    fn knock_survives_the_server_name() {
        let knock = [0xA5u8; 24];
        let name = knock_to_sni(Some(&knock));
        assert!(name.len() < 64);
        assert!(
            ServerName::try_from(name.clone()).is_ok(),
            "{name} must be a valid DNS name"
        );
        assert_eq!(sni_to_knock(&name).as_deref(), Some(&knock[..]));
        assert_eq!(sni_to_knock(&knock_to_sni(None)), None);
        assert_eq!(sni_to_knock("kzzz!.freedrop"), None);
        assert_eq!(sni_to_knock("example.com"), None);
    }

    #[test]
    fn same_subnet_addresses_come_first() {
        let interfaces = [(
            Ipv4Addr::new(192, 168, 1, 10),
            Ipv4Addr::new(255, 255, 255, 0),
        )];
        let rank = |ip: [u8; 4]| address_rank(IpAddr::V4(Ipv4Addr::from(ip)), &interfaces);
        assert!(rank([192, 168, 1, 77]) < rank([10, 0, 0, 5]));
        assert!(rank([10, 0, 0, 5]) < rank([8, 8, 8, 8]));
        assert!(rank([8, 8, 8, 8]) < rank([127, 0, 0, 1]));
        assert!(rank([127, 0, 0, 1]) < rank([169, 254, 3, 4]));
    }
}
