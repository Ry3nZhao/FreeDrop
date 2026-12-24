//! Sending: owly's sans-IO sender over our own TLS connections, with the
//! receiver's certificate pinned between `/Discover` and `/Ask`.
//!
//! In "Everyone" mode nobody proves who they are, but a send must at least
//! reach the device the user picked: the certificate seen when the receiver
//! was listed is the only one accepted for the `/Ask` and `/Upload`, so a
//! device that takes over its name or address in between gets nothing
//! (`docs/AIRDROP.md` section 8.2).

use std::io;
use std::net::SocketAddrV6;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freedrop_core::external::{OutgoingItem, OutgoingOffer, SendOutcome, TransferCtl};
use freedrop_core::{Error, Result};
use owly_airdrop::driver::sender::{Payload, prepare};
use owly_airdrop::driver::tls;
use owly_airdrop::proto::archive::compress::Compressor;
use owly_airdrop::proto::mdns::{SUPPORTS_DVZIP, SUPPORTS_MIXED_TYPES, SUPPORTS_PIPELINING};
use owly_airdrop::proto::messages::Offer;
use owly_airdrop::proto::sender::{
    self, Action, Config, Outcome, Receiver, ResponseReader, Transfer,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{
    CryptoProvider, WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature,
};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

use crate::Shared;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const DISCOVER_TIMEOUT: Duration = Duration::from_secs(10);
/// A receiver that takes no data for this long fails the transfer.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// A receiver's certificate, as seen at `/Discover`.
pub(crate) type Pin = CertificateDer<'static>;

/// Accepts the pinned certificate only, or with no pin any certificate,
/// remembering the one it saw.
#[derive(Debug)]
struct Verifier {
    algorithms: WebPkiSupportedAlgorithms,
    pin: Option<Pin>,
    seen: Mutex<Option<Pin>>,
}

impl ServerCertVerifier for Verifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if let Some(pin) = &self.pin
            && pin.as_ref() != end_entity.as_ref()
        {
            return Err(rustls::Error::General(
                "the receiver's certificate changed since it was listed".into(),
            ));
        }
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(end_entity.clone().into_owned());
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// A TLS connection to `addr`, accepting `pin` only if given. Returns the
/// certificate the receiver presented.
async fn connect(addr: SocketAddrV6, pin: Option<Pin>) -> io::Result<(TlsStream<TcpStream>, Pin)> {
    let provider = CryptoProvider::get_default()
        .cloned()
        .ok_or_else(|| io::Error::other("no rustls crypto provider installed"))?;
    let verifier = Arc::new(Verifier {
        algorithms: provider.signature_verification_algorithms,
        pin,
        seen: Mutex::new(None),
    });
    let config = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(tls::VERSIONS)
        .map_err(io::Error::other)?
        .dangerous()
        .with_custom_certificate_verifier(verifier.clone())
        .with_no_client_auth();
    let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    stream.set_nodelay(true)?;
    let tls = timeout(
        CONNECT_TIMEOUT,
        TlsConnector::from(Arc::new(config)).connect(tls::server_name(), stream),
    )
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let seen = verifier
        .seen
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .ok_or_else(|| io::Error::other("the receiver presented no certificate"))?;
    Ok((tls, seen))
}

/// The sender's side of the protocol under the current name.
fn config(shared: &Shared) -> Config {
    let mut config = Config::new(shared.sender_name(), shared.service_id.clone());
    config.model_name = if cfg!(windows) { "Windows" } else { "Linux" }.into();
    config
}

/// `/Discover`: the receiver's name and its certificate, or `None` if it
/// does not want to be listed.
pub(crate) async fn discover(addr: SocketAddrV6) -> io::Result<Option<(Receiver, Pin)>> {
    let (mut tls, cert) = connect(addr, None).await?;
    let response = timeout(DISCOVER_TIMEOUT, async {
        tls.write_all(&sender::discover_request()).await?;
        tls.flush().await?;
        read_response(&mut tls).await
    })
    .await
    .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let _ = tls.shutdown().await;
    Ok(sender::parse_discover_response(&response).map(|receiver| (receiver, cert)))
}

pub(crate) async fn send(
    shared: &Shared,
    addr: SocketAddrV6,
    flags: u32,
    pin: Pin,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let (payload, paths) = payload(offer.items)?;
    let compressor = compressor(flags);
    let (offer, archive, total) = tokio::task::spawn_blocking(move || -> io::Result<_> {
        // Progress comes in compressed bytes; the node counts plain ones.
        let total = paths.iter().map(|p| size_of(p)).sum::<u64>();
        Ok(match payload {
            Payload::Urls(urls) => (Offer::Urls(urls), None, total),
            Payload::Files(paths) => {
                let (offer, file, len) = prepare(&paths, compressor)?;
                (offer, Some((file, len)), total)
            }
        })
    })
    .await
    .map_err(|e| Error::InvalidState(e.to_string()))?
    .map_err(|e| Error::InvalidInput(e.to_string()))?;

    let cancel = ctl.cancelled();
    ctl.waiting();
    let upload = archive.map(|(file, len)| (file, compressor, len));
    let run = run(shared, addr, pin, offer, upload, total, ctl.as_ref());
    let outcome = tokio::select! {
        outcome = run => outcome,
        _ = cancel.cancelled() => return Ok(SendOutcome::Cancelled),
    };
    match outcome {
        Ok(Outcome::Delivered) => {
            ctl.progress(total);
            Ok(SendOutcome::Done)
        }
        Ok(Outcome::Declined) => Ok(SendOutcome::Declined),
        Ok(Outcome::Failed(reason)) => Err(Error::Transport(reason)),
        Err(err) => Err(Error::Transport(err.to_string())),
    }
}

/// `/Ask`, then `/Upload` if accepted, on one connection to the pinned
/// receiver (owly's sender driver, with our connection).
async fn run(
    shared: &Shared,
    addr: SocketAddrV6,
    pin: Pin,
    offer: Offer,
    archive: Option<(std::fs::File, Compressor, u64)>,
    total: u64,
    ctl: &dyn TransferCtl,
) -> io::Result<Outcome> {
    let transfer_id = uuid_v4();
    let body = archive
        .as_ref()
        .map(|(_, compressor, len)| (*compressor, *len));
    let mut transfer = Transfer::new(&config(shared), &transfer_id, &offer, body);
    let mut archive = archive.map(|(file, _, len)| (tokio::fs::File::from_std(file), len));
    let (mut tls, _) = connect(addr, Some(pin)).await?;
    let mut buf = vec![0; 16 << 10];
    let mut timer: Option<Instant> = None;
    let mut eof = false;
    loop {
        while let Some(action) = transfer.poll() {
            match action {
                Action::Transmit(bytes) => {
                    if write(&mut tls, &bytes).await.is_err() {
                        transfer.receive_eof();
                    }
                }
                Action::SetTimer(after) => timer = after.map(|d| Instant::now() + d),
                Action::Accepted => ctl.progress(0),
                Action::SendUpload(head) => {
                    let (file, len) = archive
                        .as_mut()
                        .ok_or_else(|| io::Error::other("upload without an archive"))?;
                    // A refusal mid-way shows in the response that follows.
                    let _ = upload(&mut tls, &head, file, *len, total, ctl).await;
                    transfer.upload_sent();
                }
                Action::Done(outcome) => {
                    let _ = tls.shutdown().await;
                    return Ok(outcome);
                }
            }
        }
        tokio::select! {
            read = tls.read(&mut buf), if !eof => match read {
                Ok(0) | Err(_) => {
                    eof = true;
                    transfer.receive_eof();
                }
                Ok(n) => transfer.receive(&buf[..n]),
            },
            () = sleep_until(timer.unwrap_or_else(Instant::now)), if timer.is_some() => {
                timer = None;
                transfer.timeout();
            }
        }
    }
}

async fn upload(
    tls: &mut TlsStream<TcpStream>,
    head: &[u8],
    file: &mut tokio::fs::File,
    len: u64,
    total: u64,
    ctl: &dyn TransferCtl,
) -> io::Result<()> {
    write(tls, head).await?;
    let mut buf = vec![0; 64 << 10];
    let mut sent = 0u64;
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        write(tls, &buf[..n]).await?;
        sent += n as u64;
        if len > 0 {
            ctl.progress((u128::from(sent) * u128::from(total) / u128::from(len)) as u64);
        }
    }
}

async fn read_response(tls: &mut TlsStream<TcpStream>) -> io::Result<sender::Response> {
    let mut reader = ResponseReader::new();
    let mut buf = vec![0; 16 << 10];
    loop {
        let n = tls.read(&mut buf).await?;
        let result = if n == 0 {
            reader.receive_eof().map(Some)
        } else {
            reader.receive(&buf[..n])
        };
        match result {
            Ok(Some(response)) => return Ok(response),
            Ok(None) => {}
            Err(e) => return Err(io::Error::new(io::ErrorKind::InvalidData, e)),
        }
    }
}

/// Writes and flushes, failing if the receiver stops reading.
async fn write(tls: &mut TlsStream<TcpStream>, bytes: &[u8]) -> io::Result<()> {
    timeout(WRITE_TIMEOUT, async {
        tls.write_all(bytes).await?;
        tls.flush().await
    })
    .await
    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "the receiver stopped reading"))?
}

/// DVZip unless the receiver's TXT flags leave it out; flags with neither
/// pipelining nor mixed types say nothing (as owly's driver decides).
fn compressor(flags: u32) -> Compressor {
    let known = flags & (SUPPORTS_PIPELINING | SUPPORTS_MIXED_TYPES) != 0;
    if known && flags & SUPPORTS_DVZIP == 0 {
        Compressor::Gzip
    } else {
        Compressor::DvZip
    }
}

/// A fresh transfer ID: an uppercase UUID v4.
fn uuid_v4() -> String {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).expect("operating system RNG is unavailable");
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02X}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Files and folders go as one archive; links as a URL share. AirDrop
/// takes no plain text and no mix of the two.
fn payload(items: Vec<OutgoingItem>) -> Result<(Payload, Vec<PathBuf>)> {
    let mut paths = Vec::new();
    let mut urls = Vec::new();
    for item in items {
        match item {
            OutgoingItem::File { path, .. } | OutgoingItem::Folder { path, .. } => paths.push(path),
            OutgoingItem::Link(url) => urls.push(url),
            OutgoingItem::Text(_) => {
                return Err(Error::InvalidInput("AirDrop takes no plain text".into()));
            }
        }
    }
    match (paths.is_empty(), urls.is_empty()) {
        (false, true) => Ok((Payload::Files(paths.clone()), paths)),
        (true, false) => Ok((Payload::Urls(urls), Vec::new())),
        (true, true) => Err(Error::InvalidInput("nothing to send".into())),
        (false, false) => Err(Error::InvalidInput(
            "AirDrop sends files and links separately".into(),
        )),
    }
}

/// Bytes under `path`, links not followed.
fn size_of(path: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    std::fs::read_dir(path)
        .map(|entries| entries.flatten().map(|e| size_of(&e.path())).sum())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_shapes() {
        let file = OutgoingItem::File {
            path: "a.txt".into(),
            name: "a.txt".into(),
            size: 1,
            mime: None,
        };
        assert!(matches!(
            payload(vec![file.clone()]),
            Ok((Payload::Files(_), _))
        ));
        assert!(matches!(
            payload(vec![OutgoingItem::Link("https://x".into())]),
            Ok((Payload::Urls(_), _))
        ));
        assert!(payload(vec![OutgoingItem::Text("hi".into())]).is_err());
        assert!(payload(vec![file, OutgoingItem::Link("https://x".into())]).is_err());
        assert!(payload(Vec::new()).is_err());
    }
}
