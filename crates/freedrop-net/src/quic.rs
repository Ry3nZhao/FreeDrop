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

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6, UdpSocket};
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
    /// Address families the socket can reach: (IPv4, IPv6).
    families: (bool, bool),
    provider: Arc<CryptoProvider>,
    certificate: CertificateDer<'static>,
    private_key: PrivatePkcs8KeyDer<'static>,
    gate: SharedGate,
    incoming: Mutex<mpsc::Receiver<Arc<dyn Connection>>>,
}

impl QuicTransport {
    /// Bind a UDP socket and start listening. Use port 0 for an ephemeral
    /// port. Must be called from within a Tokio runtime.
    ///
    /// `[::]` asks for a dual-stack socket that serves IPv4 and IPv6 alike;
    /// where the system cannot provide one (IPv6 switched off, dual-stack
    /// sockets not allowed) it falls back to `0.0.0.0`. Any other address is
    /// bound as it is and serves only its own address family.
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
                algorithms: ed25519_only(provider.signature_verification_algorithms),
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

        let (socket, dual_stack) = bind_socket(addr)?;
        let runtime = quinn::default_runtime()
            .ok_or_else(|| Error::Transport("no async runtime found".into()))?;
        let endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            Some(server),
            socket,
            runtime,
        )?;
        let local = endpoint.local_addr()?;
        let families = (local.is_ipv4() || dual_stack, local.is_ipv6());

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
            families,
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
                algorithms: ed25519_only(self.provider.signature_verification_algorithms),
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

/// The UDP socket for [`QuicTransport::bind`], and whether it is dual-stack.
fn bind_socket(addr: SocketAddr) -> std::io::Result<(UdpSocket, bool)> {
    use socket2::{Domain, Protocol, Socket, Type};
    if addr.ip() != IpAddr::V6(Ipv6Addr::UNSPECIFIED) {
        return Ok((UdpSocket::bind(addr)?, false));
    }
    let dual_stack = || -> std::io::Result<UdpSocket> {
        let socket = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP))?;
        // Windows defaults to IPv6 only, Linux follows a sysctl; say it.
        socket.set_only_v6(false)?;
        socket.bind(&addr.into())?;
        Ok(socket.into())
    };
    match dual_stack() {
        Ok(socket) => Ok((socket, true)),
        Err(err) => {
            debug!("no dual-stack socket ({err}), using IPv4 only");
            let v4 = SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), addr.port());
            Ok((UdpSocket::bind(v4)?, false))
        }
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

/// The provider's verification algorithms cut down to Ed25519, the only
/// scheme device keys use. The certificate check already insists on an
/// Ed25519 key; this keeps the handshake signature check from even
/// considering anything else.
fn ed25519_only(all: WebPkiSupportedAlgorithms) -> WebPkiSupportedAlgorithms {
    static ED25519: std::sync::OnceLock<
        Vec<(
            SignatureScheme,
            &'static [&'static dyn rustls::pki_types::SignatureVerificationAlgorithm],
        )>,
    > = std::sync::OnceLock::new();
    let mapping = ED25519.get_or_init(|| {
        all.mapping
            .iter()
            .filter(|(scheme, _)| *scheme == SignatureScheme::ED25519)
            .copied()
            .collect()
    });
    WebPkiSupportedAlgorithms {
        all: all.all,
        mapping,
    }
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

/// Addresses and netmasks of the non-loopback interfaces, and which of them
/// have an IPv6 link-local address.
struct LocalNets {
    nets: Vec<(IpAddr, IpAddr)>,
    /// Indexes of the interfaces that have an IPv6 link-local address.
    link_local_scopes: Vec<u32>,
}

impl LocalNets {
    fn get() -> Self {
        let mut local = LocalNets {
            nets: Vec::new(),
            link_local_scopes: Vec::new(),
        };
        for interface in if_addrs::get_if_addrs().unwrap_or_default() {
            match interface.addr {
                if_addrs::IfAddr::V4(v4) if !v4.ip.is_loopback() => {
                    local.nets.push((v4.ip.into(), v4.netmask.into()));
                }
                if_addrs::IfAddr::V6(v6) if !v6.ip.is_loopback() => {
                    local.nets.push((v6.ip.into(), v6.netmask.into()));
                    if v6.ip.is_unicast_link_local()
                        && let Some(index) = interface.index
                        && !local.link_local_scopes.contains(&index)
                    {
                        local.link_local_scopes.push(index);
                    }
                }
                _ => {}
            }
        }
        local
    }
}

/// An IPv6 link-local address only means something together with the
/// interface it is reached through. One that comes without (from an
/// introduction, which cannot know our interfaces) is tried on every
/// interface that has a link-local address itself.
fn add_scopes(addrs: Vec<SocketAddr>, scopes: &[u32]) -> Vec<SocketAddr> {
    let mut out = Vec::new();
    for addr in addrs {
        let candidates = match addr {
            SocketAddr::V6(v6)
                if v6.ip().is_unicast_link_local() && v6.scope_id() == 0 && !scopes.is_empty() =>
            {
                scopes
                    .iter()
                    .map(|&scope| SocketAddr::V6(SocketAddrV6::new(*v6.ip(), v6.port(), 0, scope)))
                    .collect()
            }
            other => vec![other],
        };
        for candidate in candidates {
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
    }
    out
}

/// Order candidate addresses: same subnet as one of our interfaces first,
/// then other private (IPv6: unique local) addresses, then the rest,
/// loopback and link-local last. IPv4 goes first among equals.
fn rank_addresses(addrs: &mut [SocketAddr], local: &LocalNets) {
    addrs.sort_by_key(|addr| (address_rank(addr.ip(), &local.nets), addr.is_ipv6()));
}

fn same_net(ip: IpAddr, local: IpAddr, mask: IpAddr) -> bool {
    match (ip, local, mask) {
        (IpAddr::V4(ip), IpAddr::V4(local), IpAddr::V4(mask)) => {
            let mask = u32::from(mask);
            mask != 0 && u32::from(local) & mask == u32::from(ip) & mask
        }
        (IpAddr::V6(ip), IpAddr::V6(local), IpAddr::V6(mask)) => {
            let mask = u128::from(mask);
            mask != 0 && u128::from(local) & mask == u128::from(ip) & mask
        }
        _ => false,
    }
}

fn address_rank(ip: IpAddr, nets: &[(IpAddr, IpAddr)]) -> u8 {
    let ip = ip.to_canonical();
    let (link_local, private) = match ip {
        IpAddr::V4(ip) => (ip.is_link_local(), ip.is_private()),
        IpAddr::V6(ip) => (ip.is_unicast_link_local(), ip.is_unique_local()),
    };
    let same_subnet = nets.iter().any(|&(local, mask)| same_net(ip, local, mask));
    if link_local {
        4
    } else if same_subnet {
        0
    } else if private {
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
        let (v4, v6) = self.families;
        let port = self.local.port();
        if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(addr) if v4 && !addr.ip.is_loopback() => {
                    Some(SocketAddr::new(IpAddr::V4(addr.ip), port))
                }
                if_addrs::IfAddr::V6(addr) if v6 && !addr.ip.is_loopback() => {
                    let scope = match interface.index {
                        Some(index) if addr.ip.is_unicast_link_local() => index,
                        _ => 0,
                    };
                    Some(SocketAddr::V6(SocketAddrV6::new(addr.ip, port, 0, scope)))
                }
                _ => None,
            })
            .map(PeerAddr::Quic)
            .collect()
    }

    fn supports(&self, addr: &PeerAddr) -> bool {
        let (v4, v6) = self.families;
        matches!(addr, PeerAddr::Quic(addr) if if addr.is_ipv4() { v4 } else { v6 })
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
        let targets: Vec<SocketAddr> = addrs
            .iter()
            .filter(|addr| self.supports(addr))
            .filter_map(|addr| match addr {
                PeerAddr::Quic(addr) => Some(*addr),
                _ => None,
            })
            .collect();
        let local = LocalNets::get();
        let mut targets = add_scopes(targets, &local.link_local_scopes);
        if targets.is_empty() {
            return Err(Error::Transport("no usable address".into()));
        }
        rank_addresses(&mut targets, &local);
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
        // IPv4 peers of a dual-stack socket show up as `::ffff:a.b.c.d`.
        let addr = self.conn.remote_address();
        SocketAddr::new(addr.ip().to_canonical(), addr.port()).to_string()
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
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            IpAddr::V4(Ipv4Addr::new(255, 255, 255, 0)),
        )];
        let rank = |ip: [u8; 4]| address_rank(IpAddr::V4(Ipv4Addr::from(ip)), &interfaces);
        assert!(rank([192, 168, 1, 77]) < rank([10, 0, 0, 5]));
        assert!(rank([10, 0, 0, 5]) < rank([8, 8, 8, 8]));
        assert!(rank([8, 8, 8, 8]) < rank([127, 0, 0, 1]));
        assert!(rank([127, 0, 0, 1]) < rank([169, 254, 3, 4]));
    }

    #[test]
    fn ipv6_addresses_are_ranked_like_ipv4() {
        let ip = |text: &str| text.parse::<IpAddr>().unwrap();
        let interfaces = [(ip("2001:db8:1:2::10"), ip("ffff:ffff:ffff:ffff::"))];
        let rank = |text: &str| address_rank(ip(text), &interfaces);
        assert_eq!(rank("2001:db8:1:2::77"), 0);
        assert!(rank("fd00::5") < rank("2001:db8:9::1"));
        assert!(rank("2001:db8:9::1") < rank("::1"));
        assert!(rank("::1") < rank("fe80::1"));
        // An IPv4-mapped address is ranked as the IPv4 address it is.
        assert_eq!(rank("::ffff:10.0.0.5"), rank("10.0.0.5"));

        let local = LocalNets {
            nets: interfaces.to_vec(),
            link_local_scopes: vec![],
        };
        let mut addrs: Vec<SocketAddr> = [
            "[fe80::1%3]:1",
            "[fd00::5]:1",
            "10.0.0.5:1",
            "[2001:db8:1:2::77]:1",
        ]
        .iter()
        .map(|text| text.parse().unwrap())
        .collect();
        rank_addresses(&mut addrs, &local);
        let ordered: Vec<String> = addrs.iter().map(ToString::to_string).collect();
        assert_eq!(
            ordered,
            [
                "[2001:db8:1:2::77]:1",
                "10.0.0.5:1",
                "[fd00::5]:1",
                "[fe80::1%3]:1"
            ]
        );
    }

    #[test]
    fn link_local_addresses_without_scope_are_tried_on_every_interface() {
        let addr = |text: &str| text.parse::<SocketAddr>().unwrap();
        let expanded = add_scopes(
            vec![
                addr("[fe80::1]:9"),
                addr("[fe80::2%7]:9"),
                addr("10.0.0.1:9"),
                addr("10.0.0.1:9"),
            ],
            &[3, 5],
        );
        assert_eq!(
            expanded,
            [
                addr("[fe80::1%3]:9"),
                addr("[fe80::1%5]:9"),
                addr("[fe80::2%7]:9"),
                addr("10.0.0.1:9"),
            ]
        );
        // Without a link-local interface there is nothing to add.
        assert_eq!(
            add_scopes(vec![addr("[fe80::1]:9")], &[]),
            [addr("[fe80::1]:9")]
        );
    }

    #[tokio::test]
    async fn a_specific_address_serves_only_its_family() {
        let identity = Identity::generate();
        let v4 = PeerAddr::Quic("10.0.0.1:9".parse().unwrap());
        let v6 = PeerAddr::Quic("[fd00::1]:9".parse().unwrap());
        let only_v6 = QuicTransport::bind(&identity, "[::1]:0".parse().unwrap()).unwrap();
        assert!(only_v6.supports(&v6));
        assert!(!only_v6.supports(&v4));
        only_v6.shutdown().await;
        let only_v4 = QuicTransport::bind(&identity, "127.0.0.1:0".parse().unwrap()).unwrap();
        assert!(only_v4.supports(&v4));
        assert!(!only_v4.supports(&v6));
        only_v4.shutdown().await;
    }

    /// Binding `[::]` on Windows asks the user about the firewall, so this
    /// runs elsewhere only.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn the_ipv6_wildcard_serves_both_families() {
        struct Everyone;
        impl AdmissionGate for Everyone {
            fn admit(&self, _knock: Option<&[u8]>) -> bool {
                true
            }
        }
        let server_identity = Identity::generate();
        let server = QuicTransport::bind(
            &server_identity,
            SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
        )
        .unwrap();
        server.set_gate(Arc::new(Everyone));
        let port = server.local_addr().port();
        let accepting = tokio::spawn({
            let server = server.clone();
            async move {
                for _ in 0..2 {
                    server.accept().await.unwrap();
                }
            }
        });
        for (client_ip, server_ip) in [
            (
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V4(Ipv4Addr::LOCALHOST),
            ),
            (
                IpAddr::V6(Ipv6Addr::LOCALHOST),
                IpAddr::V6(Ipv6Addr::LOCALHOST),
            ),
        ] {
            let target = PeerAddr::Quic(SocketAddr::new(server_ip, port));
            assert!(server.supports(&target));
            let client =
                QuicTransport::bind(&Identity::generate(), SocketAddr::new(client_ip, 0)).unwrap();
            let options = ConnectOptions {
                expected_peer: Some(server_identity.device_id()),
                knock: None,
            };
            let conn = client.connect(&[target], options).await.unwrap();
            assert_eq!(conn.peer_key(), server_identity.public_key());
            conn.close(0, "done");
            client.shutdown().await;
        }
        tokio::time::timeout(Duration::from_secs(5), accepting)
            .await
            .unwrap()
            .unwrap();
        server.shutdown().await;
    }

    struct Gate(bool);
    impl AdmissionGate for Gate {
        fn admit(&self, _knock: Option<&[u8]>) -> bool {
            self.0
        }
    }

    /// A server on loopback behind `gate`, and a client.
    fn loopback_pair(
        server_identity: &Identity,
        gate: bool,
    ) -> (Arc<QuicTransport>, Arc<QuicTransport>) {
        let loopback = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0);
        let server = QuicTransport::bind(server_identity, loopback).unwrap();
        server.set_gate(Arc::new(Gate(gate)));
        let client = QuicTransport::bind(&Identity::generate(), loopback).unwrap();
        (server, client)
    }

    /// Someone in the middle (or a device posing as another one) cannot
    /// complete a handshake for a device ID it has no key for, and the
    /// dialling side does not show its own certificate to it.
    #[tokio::test]
    async fn a_pinned_dial_refuses_any_other_device() {
        let impostor = Identity::generate();
        let (server, client) = loopback_pair(&impostor, true);
        let target = PeerAddr::Quic(server.local_addr());
        let options = ConnectOptions {
            expected_peer: Some(Identity::generate().device_id()),
            knock: None,
        };
        assert!(
            client
                .connect(std::slice::from_ref(&target), options)
                .await
                .is_err()
        );
        // The server never got a connection out of it, so it never saw the
        // client's certificate either.
        assert!(
            tokio::time::timeout(Duration::from_millis(300), server.accept())
                .await
                .is_err()
        );
        // With the right expectation the same server is fine.
        let options = ConnectOptions {
            expected_peer: Some(impostor.device_id()),
            knock: None,
        };
        let conn = client.connect(&[target], options).await.unwrap();
        assert_eq!(conn.peer_key(), impostor.public_key());
        conn.close(0, "done");
        client.shutdown().await;
        server.shutdown().await;
    }

    /// A listener that does not admit the caller hands out no certificate,
    /// even to a caller that would accept any.
    #[tokio::test]
    async fn the_gate_withholds_the_certificate() {
        let (server, client) = loopback_pair(&Identity::generate(), false);
        let options = ConnectOptions {
            expected_peer: None,
            knock: Some(vec![0x42; 24]),
        };
        let target = PeerAddr::Quic(server.local_addr());
        assert!(client.connect(&[target], options).await.is_err());
        client.shutdown().await;
        server.shutdown().await;
    }

    #[test]
    fn only_ed25519_is_offered_and_verified() {
        let provider = rustls::crypto::ring::default_provider();
        let algorithms = ed25519_only(provider.signature_verification_algorithms);
        assert!(
            algorithms
                .mapping
                .iter()
                .all(|(scheme, _)| *scheme == SignatureScheme::ED25519)
        );
        assert!(!algorithms.mapping.is_empty());
    }
}
