//! The Xiaomi account this computer signs in with, and the device
//! certificate Xiaomi issues for it. After HyperClix (MIT), rewritten.
//!
//! * [`QrLogin`]: the user scans a QR code with a phone already signed in to
//!   the account. This contacts `account.xiaomi.com`.
//! * [`Account::register`]: asks Xiaomi's device identity service for the
//!   account certificate and, for a key pair made here, a device
//!   certificate. This contacts `idm.api.io.mi.com` (or the region's host).
//!   The private key never leaves this computer.
//!
//! Stored under the module's state directory, all only readable by this
//! user (Windows DPAPI for the secrets):
//!
//! | file | what |
//! |------|------|
//! | `credentials.bin` | user ID, session security and service token (secret) |
//! | `device-key.bin` | the device's P-256 private key, PKCS#8 (secret) |
//! | `device.json` | the device ID and type |
//! | `cert2.pem` | the account certificate |
//! | `cert3.pem` | this device's certificate |

use std::path::{Path, PathBuf};
use std::time::Duration;

use data_encoding::{BASE64, BASE64URL_NOPAD, HEXUPPER};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;
use x509_parser::prelude::{FromDer, X509Certificate};
use zeroize::Zeroizing;

use super::http::{self, Http};
use crate::{Error, Result, random_bytes};

/// The PC identity: Xiaomi's phones offer files to it like to a phone.
pub const PC_DEVICE_TYPE: u32 = 4;
const SID: &str = "miconnect";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(25);

/// Where the account lives; it decides the device identity host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Region {
    /// Mainland China.
    #[default]
    Cn,
    /// Singapore and the rest of the world.
    Sg,
    /// Europe.
    De,
    Ru,
    /// India.
    I2,
    Us,
}

impl Region {
    pub fn idm_origin(self) -> &'static str {
        match self {
            Self::Cn => "https://idm.api.io.mi.com",
            Self::Sg => "https://sg-idm.api.io.mi.com",
            Self::De => "https://de-idm.api.io.mi.com",
            Self::Ru => "https://ru-idm.api.io.mi.com",
            Self::I2 => "https://i2-idm.api.io.mi.com",
            Self::Us => "https://us-idm.api.io.mi.com",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "cn" => Some(Self::Cn),
            "sg" | "global" => Some(Self::Sg),
            "de" | "eu" => Some(Self::De),
            "ru" => Some(Self::Ru),
            "i2" | "in" => Some(Self::I2),
            "us" => Some(Self::Us),
            _ => None,
        }
    }
}

/// The servers to talk to; tests point them at a local server.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub account: String,
    /// Replaces the region's device identity host.
    pub idm: Option<String>,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            account: "https://account.xiaomi.com".into(),
            idm: None,
        }
    }
}

impl Endpoints {
    fn idm(&self, region: Region) -> &str {
        self.idm.as_deref().unwrap_or(region.idm_origin())
    }
}

/// What a completed sign-in gives.
#[derive(Clone, Serialize, Deserialize)]
pub struct Credentials {
    pub user_id: String,
    pub c_user_id: String,
    /// Base64 session key for signed requests.
    pub security: String,
    pub service_token: String,
    #[serde(default)]
    pub region: Region,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("user_id", &self.user_id)
            .field("region", &self.region)
            .finish_non_exhaustive()
    }
}

impl Credentials {
    fn cookie(&self) -> String {
        format!(
            "serviceToken={}; cUserId={}",
            self.service_token, self.c_user_id
        )
    }
}

fn field<'a>(value: &'a serde_json::Value, key: &str) -> Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| Error::Protocol(format!("Xiaomi account reply without {key}")))
}

fn code_ok(value: &serde_json::Value, what: &str) -> Result<()> {
    match value["code"].as_i64() {
        Some(0) => Ok(()),
        code => Err(Error::Protocol(format!(
            "{what} failed (code {})",
            code.map(|c| c.to_string())
                .unwrap_or_else(|| "missing".into())
        ))),
    }
}

/// A QR sign-in in progress.
pub struct QrLogin {
    /// The QR code as an image (PNG) to show.
    pub image: Vec<u8>,
    /// What the QR code encodes, when the server says.
    pub login_url: Option<String>,
    pub expires_in: Duration,
    http: Http,
    endpoints: Endpoints,
    region: Region,
    polling_url: String,
    deadline: tokio::time::Instant,
}

impl QrLogin {
    /// Ask Xiaomi for a QR code. `locale` like `zh_CN`.
    pub async fn begin(endpoints: Endpoints, region: Region, locale: &str) -> Result<Self> {
        Self::begin_with(Http::new()?, endpoints, region, locale).await
    }

    pub(crate) async fn begin_with(
        http: Http,
        endpoints: Endpoints,
        region: Region,
        locale: &str,
    ) -> Result<Self> {
        let url = format!(
            "{}/pass/serviceLogin?{}",
            endpoints.account,
            http::query(&[("sid", SID), ("_json", "true")])
        );
        let initial = http::json(&http.get(&url, REQUEST_TIMEOUT).await?.body)?;
        let mut params: Vec<(&str, String)> = Vec::new();
        for key in ["sid", "qs", "callback", "serviceParam", "_sign"] {
            params.push((key, field(&initial, key)?.to_owned()));
        }
        params.push(("_qrsize", "400".into()));
        params.push(("_locale", locale.replace('-', "_")));
        params.push(("_hasLogo", "false".into()));
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let url = format!(
            "{}/longPolling/loginUrl?{}",
            endpoints.account,
            http::query(&pairs)
        );
        let qr = http::json(&http.get(&url, REQUEST_TIMEOUT).await?.body)?;
        code_ok(&qr, "requesting a QR code")?;
        let image = http.get(field(&qr, "qr")?, REQUEST_TIMEOUT).await?;
        if image.status != 200 || image.body.is_empty() {
            return Err(Error::Protocol("the QR code image did not load".into()));
        }
        let expires_in = Duration::from_secs(qr["timeout"].as_u64().unwrap_or(300));
        Ok(Self {
            image: image.body.to_vec(),
            login_url: qr["loginUrl"].as_str().map(str::to_owned),
            expires_in,
            polling_url: field(&qr, "lp")?.to_owned(),
            http,
            endpoints,
            region,
            deadline: tokio::time::Instant::now() + expires_in,
        })
    }

    /// Wait until the user confirms on the phone, the code expires or
    /// `cancel` fires.
    pub async fn wait(self, cancel: CancellationToken) -> Result<Credentials> {
        let authorized = loop {
            let remaining = self
                .deadline
                .saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(Error::Protocol("the QR code expired".into()));
            }
            let poll = self
                .http
                .get(&self.polling_url, remaining.min(Duration::from_secs(50)));
            let reply = tokio::select! {
                r = poll => r,
                _ = cancel.cancelled() => return Err(Error::Cancelled),
            };
            match reply {
                Ok(reply) if reply.status == 200 => break http::json(&reply.body)?,
                Ok(_) => tokio::time::sleep(Duration::from_secs(1)).await,
                // A long poll that runs out just starts again.
                Err(Error::Protocol(msg)) if msg.contains("timed out") => {}
                Err(err) => return Err(err),
            }
        };
        code_ok(&authorized, "signing in")?;
        let user_id = match &authorized["userId"] {
            serde_json::Value::String(s) => s.clone(),
            serde_json::Value::Number(n) => n.to_string(),
            _ => {
                return Err(Error::Protocol(
                    "Xiaomi account reply without userId".into(),
                ));
            }
        };
        let security = field(&authorized, "ssecurity")?.to_owned();
        let c_user_id = authorized["cUserId"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        // Following the callback sets the service token cookie.
        let location = field(&authorized, "location")?;
        self.http.get(location, REQUEST_TIMEOUT).await?;
        let service_token = self
            .http
            .cookie(&format!("{SID}_serviceToken"))
            .or_else(|| self.http.cookie("serviceToken"))
            .ok_or_else(|| Error::Protocol("signing in gave no service token".into()))?;
        let _ = &self.endpoints;
        Ok(Credentials {
            user_id,
            c_user_id,
            security,
            service_token,
            region: self.region,
        })
    }
}

pub(crate) fn aes_gcm(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32 byte key"));
    let iv = random_bytes::<12>();
    let mut out = data.to_vec();
    let tag = key
        .seal_in_place_separate_tag(Nonce::assume_unique_for_key(iv), Aad::empty(), &mut out)
        .map_err(|_| Error::Protocol("encryption failed".into()))?;
    Ok([&iv[..], &out, tag.as_ref()].concat())
}

pub(crate) fn aes_gcm_open(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < 28 {
        return Err(Error::Protocol("truncated encrypted reply".into()));
    }
    let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("32 byte key"));
    let nonce = Nonce::try_assume_unique_for_key(&data[..12]).expect("12 bytes");
    let mut buf = data[12..].to_vec();
    let plain = key
        .open_in_place(nonce, Aad::empty(), &mut buf)
        .map_err(|_| Error::Protocol("the encrypted reply does not decrypt".into()))?;
    Ok(plain.to_vec())
}

fn epoch_minutes() -> u32 {
    (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / 60) as u32
}

/// A request to the device identity service: the body is AES-256-GCM
/// encrypted with a key derived from the session security, and signed.
async fn idm_post(
    http: &Http,
    endpoints: &Endpoints,
    credentials: &Credentials,
    path: &str,
    data: &[u8],
) -> Result<serde_json::Value> {
    let mut nonce = random_bytes::<8>().to_vec();
    nonce.extend_from_slice(&epoch_minutes().to_be_bytes());
    let security = BASE64
        .decode(credentials.security.as_bytes())
        .map_err(|_| Error::Protocol("damaged session key".into()))?;
    let key = Zeroizing::new(
        digest(&SHA256, &[&security[..], &nonce].concat())
            .as_ref()
            .to_vec(),
    );
    let encrypted = BASE64.encode(&aes_gcm(&key, data)?);
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let hash: String = random_bytes::<10>()
        .iter()
        .map(|b| ALPHABET[(*b % 62) as usize] as char)
        .collect();
    let signature = BASE64.encode(
        digest(
            &SHA256,
            format!(
                "POST&{path}&data={encrypted}&rc4_hash__={hash}&{}",
                BASE64.encode(&key)
            )
            .as_bytes(),
        )
        .as_ref(),
    );
    let body = http::query(&[
        ("_nonce", &BASE64.encode(&nonce)),
        ("data", &encrypted),
        ("rc4_hash__", &hash),
        ("signature", &signature),
    ]);
    let cookie = credentials.cookie();
    let reply = http
        .request(
            "POST",
            &format!("{}/app{path}", endpoints.idm(credentials.region)),
            &[
                ("user-agent", "IDM"),
                ("content-type", "application/x-www-form-urlencoded"),
                ("x-xiaomi-protocal-flag", "PROTOCAL-HTTPS"),
                ("miot-encrypt-algorithm", "ENCRYPT-AES"),
                ("sha-algorithm", "HASH-SHA256"),
                ("cookie", &cookie),
            ],
            Some(body),
            REQUEST_TIMEOUT,
        )
        .await?;
    if reply.status != 200 {
        return Err(Error::Protocol(format!(
            "Xiaomi device identity service: HTTP {}",
            reply.status
        )));
    }
    let clear = if reply.body.starts_with(b"{") {
        reply.body.to_vec()
    } else {
        let raw = BASE64
            .decode(reply.body.trim_ascii())
            .map_err(|_| Error::Protocol("unreadable device identity reply".into()))?;
        aes_gcm_open(&key, &raw)?
    };
    let value: serde_json::Value = serde_json::from_slice(&clear)
        .map_err(|_| Error::Protocol("unreadable device identity reply".into()))?;
    code_ok(&value, "the device identity service")?;
    Ok(value["result"].clone())
}

/// `lyra.<account>.<device>.<type>`: who a device certificate is for.
pub(crate) fn device_subject(uid: &str, device_id: &str, device_type: u32) -> String {
    let device = BASE64URL_NOPAD.encode(digest(&SHA256, device_id.as_bytes()).as_ref());
    let account =
        BASE64URL_NOPAD.encode(digest(&SHA256, format!("{device}{uid}").as_bytes()).as_ref());
    format!("lyra.{account}.{device}.{device_type}")
}

fn pem_to_der(pem: &str) -> Result<Vec<u8>> {
    let body: String = pem
        .lines()
        .filter(|l| !l.starts_with("-----"))
        .map(str::trim)
        .collect();
    BASE64
        .decode(body.as_bytes())
        .map_err(|_| Error::Protocol("damaged certificate".into()))
}

fn der_to_pem(der: &[u8]) -> String {
    let b64 = BASE64.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(chunk).unwrap());
        out.push('\n');
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

pub(crate) fn parse(der: &[u8]) -> Result<X509Certificate<'_>> {
    X509Certificate::from_der(der)
        .map(|(_, c)| c)
        .map_err(|_| Error::Protocol("unreadable certificate".into()))
}

fn common_name(cert: &X509Certificate<'_>) -> Result<String> {
    cert.subject()
        .iter_common_name()
        .next()
        .and_then(|cn| cn.as_str().ok())
        .map(str::to_owned)
        .ok_or_else(|| Error::Protocol("certificate without a common name".into()))
}

/// The certificate is current and signed by `issuer`.
fn check_signed(cert: &X509Certificate<'_>, issuer: &X509Certificate<'_>) -> Result<()> {
    if !cert.validity().is_valid() {
        return Err(Error::Protocol(
            "the certificate has expired or is not yet valid".into(),
        ));
    }
    cert.verify_signature(Some(issuer.public_key()))
        .map_err(|_| Error::Protocol("the certificate is not signed by the account".into()))
}

#[derive(Serialize, Deserialize)]
struct DeviceFile {
    device_id: String,
    device_type: u32,
}

/// This computer, registered with a Xiaomi account.
pub struct Account {
    pub uid: String,
    pub region: Region,
    pub device_id: String,
    pub device_type: u32,
    key: Zeroizing<Vec<u8>>,
    cert2: Vec<u8>,
    cert3: Vec<u8>,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("uid", &self.uid)
            .field("device_id", &self.device_id)
            .finish_non_exhaustive()
    }
}

fn path(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

fn io_error(err: std::io::Error) -> Error {
    Error::Io(err)
}

impl Account {
    /// Save `credentials`, get the certificates and store everything in
    /// `dir`. Keeps an existing device ID and key, so renewing does not make
    /// a new device.
    pub async fn register(
        dir: &Path,
        endpoints: &Endpoints,
        credentials: &Credentials,
    ) -> Result<Self> {
        Self::register_with(&Http::new()?, dir, endpoints, credentials).await
    }

    pub(crate) async fn register_with(
        http: &Http,
        dir: &Path,
        endpoints: &Endpoints,
        credentials: &Credentials,
    ) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let secret = Zeroizing::new(serde_json::to_vec(credentials).expect("serializable"));
        freedrop_core::secret::save(&path(dir, "credentials.bin"), &secret).map_err(io_error)?;

        let cert2 = idm_post(
            http,
            endpoints,
            credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/common/lv2Cert",
            b"{}",
        )
        .await?;
        let cert2 = pem_to_der(field(&cert2, "cert")?)?;

        let device = match std::fs::read(path(dir, "device.json")) {
            Ok(raw) => serde_json::from_slice::<DeviceFile>(&raw)
                .map_err(|_| Error::Protocol("damaged device.json".into()))?,
            Err(_) => DeviceFile {
                device_id: format!("{}-{}", std::env::consts::OS, crate::random_hex(16)),
                device_type: PC_DEVICE_TYPE,
            },
        };
        freedrop_core::secret::write_private(
            &path(dir, "device.json"),
            &serde_json::to_vec_pretty(&device).expect("serializable"),
        )
        .map_err(io_error)?;

        let key =
            match freedrop_core::secret::load(&path(dir, "device-key.bin")).map_err(io_error)? {
                Some(key) => rcgen::KeyPair::try_from(key.as_slice())
                    .map_err(|_| Error::Protocol("damaged device key".into()))?,
                None => {
                    let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
                        .map_err(|e| Error::Protocol(e.to_string()))?;
                    freedrop_core::secret::save(&path(dir, "device-key.bin"), &key.serialize_der())
                        .map_err(io_error)?;
                    key
                }
            };
        let subject = device_subject(&credentials.user_id, &device.device_id, device.device_type);
        let mut params = rcgen::CertificateParams::default();
        let mut name = rcgen::DistinguishedName::new();
        // Longer than X.520 allows for a common name; Xiaomi expects it so.
        name.push(
            rcgen::DnType::CommonName,
            rcgen::DnValue::Utf8String(subject),
        );
        params.distinguished_name = name;
        let csr = params
            .serialize_request(&key)
            .and_then(|r| r.pem())
            .map_err(|e| Error::Protocol(e.to_string()))?;
        let mut payload = serde_json::to_vec(&serde_json::json!({
            "did": BASE64URL_NOPAD.encode(digest(&SHA256, device.device_id.as_bytes()).as_ref()),
            "deviceType": device.device_type,
            "csr": csr,
        }))
        .expect("serializable");
        payload.push(b'\n');
        let cert3 = idm_post(
            http,
            endpoints,
            credentials,
            "/appgateway/miot/miconnect_server/MiconnectService/common/lyra/getCert",
            &payload,
        )
        .await?;
        let cert3 = pem_to_der(field(&cert3, "cert")?)?;
        let account = Self {
            uid: credentials.user_id.clone(),
            region: credentials.region,
            device_id: device.device_id,
            device_type: device.device_type,
            key: Zeroizing::new(key.serialize_der()),
            cert2,
            cert3,
        };
        account.validate()?;
        freedrop_core::secret::write_private(
            &path(dir, "cert2.pem"),
            der_to_pem(&account.cert2).as_bytes(),
        )
        .map_err(io_error)?;
        freedrop_core::secret::write_private(
            &path(dir, "cert3.pem"),
            der_to_pem(&account.cert3).as_bytes(),
        )
        .map_err(io_error)?;
        Ok(account)
    }

    /// The stored account, checked; `None` when not signed in.
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let Some(secret) =
            freedrop_core::secret::load(&path(dir, "credentials.bin")).map_err(io_error)?
        else {
            return Ok(None);
        };
        let credentials: Credentials = serde_json::from_slice(&secret)
            .map_err(|_| Error::Protocol("damaged credentials".into()))?;
        let read = |name: &str| std::fs::read(path(dir, name)).ok();
        let (Some(device), Some(cert2), Some(cert3)) =
            (read("device.json"), read("cert2.pem"), read("cert3.pem"))
        else {
            return Ok(None);
        };
        let Some(key) =
            freedrop_core::secret::load(&path(dir, "device-key.bin")).map_err(io_error)?
        else {
            return Ok(None);
        };
        let device: DeviceFile = serde_json::from_slice(&device)
            .map_err(|_| Error::Protocol("damaged device.json".into()))?;
        let account = Self {
            uid: credentials.user_id,
            region: credentials.region,
            device_id: device.device_id,
            device_type: device.device_type,
            key,
            cert2: pem_to_der(&String::from_utf8_lossy(&cert2))?,
            cert3: pem_to_der(&String::from_utf8_lossy(&cert3))?,
        };
        account.validate()?;
        Ok(Some(account))
    }

    /// The saved sign-in, for renewing the certificate.
    pub fn credentials(dir: &Path) -> Result<Option<Credentials>> {
        let Some(secret) =
            freedrop_core::secret::load(&path(dir, "credentials.bin")).map_err(io_error)?
        else {
            return Ok(None);
        };
        serde_json::from_slice(&secret)
            .map(Some)
            .map_err(|_| Error::Protocol("damaged credentials".into()))
    }

    /// Sign out: delete everything stored for the account on this computer.
    pub fn forget(dir: &Path) -> Result<()> {
        for name in [
            "credentials.bin",
            "device-key.bin",
            "device.json",
            "cert2.pem",
            "cert3.pem",
        ] {
            match std::fs::remove_file(path(dir, name)) {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => return Err(err.into()),
            }
        }
        let _ = std::fs::remove_dir_all(dir.join("peer-certificates"));
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        let cert2 = parse(&self.cert2)?;
        let cert3 = parse(&self.cert3)?;
        if !cert2.validity().is_valid() {
            return Err(Error::Protocol(
                "the account certificate has expired".into(),
            ));
        }
        check_signed(&cert3, &cert2)?;
        if common_name(&cert3)? != device_subject(&self.uid, &self.device_id, self.device_type) {
            return Err(Error::Protocol(
                "the device certificate is for another device".into(),
            ));
        }
        let key = rcgen::KeyPair::try_from(self.key.as_slice())
            .map_err(|_| Error::Protocol("damaged device key".into()))?;
        if cert3.public_key().subject_public_key.data.as_ref() != key.public_key_raw() {
            return Err(Error::Protocol(
                "the device certificate does not match the device key".into(),
            ));
        }
        Ok(())
    }

    /// When the device certificate runs out (Unix seconds).
    pub fn expires(&self) -> i64 {
        parse(&self.cert3)
            .map(|c| c.validity().not_after.timestamp())
            .unwrap_or(0)
    }

    pub fn certificate(&self) -> &[u8] {
        &self.cert3
    }

    /// The device's private key, PKCS#8, for the transfer handshake.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn private_key(&self) -> &[u8] {
        &self.key
    }

    /// First 8 hex digits of SHA-256 of the device ID.
    pub fn short_id(&self) -> String {
        self.full_id()[..8].to_owned()
    }

    pub fn full_id(&self) -> String {
        HEXUPPER.encode(digest(&SHA256, self.device_id.as_bytes()).as_ref())
    }

    pub fn account_id(&self) -> String {
        HEXUPPER.encode(digest(&SHA256, self.uid.as_bytes()).as_ref())
    }

    /// Check that `der` is a current device certificate of the same account
    /// for a device of `peer_type`; returns the device's short ID.
    pub fn check_peer(
        &self,
        der: &[u8],
        peer_type: u32,
        expected_short: Option<&str>,
    ) -> Result<String> {
        let cert = parse(der)?;
        let cert2 = parse(&self.cert2)?;
        check_signed(&cert, &cert2)?;
        let cn = common_name(&cert)?;
        let parts: Vec<&str> = cn.split('.').collect();
        let bad = || {
            Error::Protocol("the device's certificate is not a Xiaomi device certificate".into())
        };
        if !(parts.len() == 4 || parts.len() == 5) || parts[0] != "lyra" {
            return Err(bad());
        }
        if parts[3].parse::<u32>().map_err(|_| bad())? != peer_type {
            return Err(Error::Protocol(
                "the device's certificate is for another kind of device".into(),
            ));
        }
        let account = BASE64URL_NOPAD
            .encode(digest(&SHA256, format!("{}{}", parts[2], self.uid).as_bytes()).as_ref());
        if parts[1] != account {
            return Err(Error::Protocol(
                "the device belongs to another Xiaomi account".into(),
            ));
        }
        if parts.len() == 5 && parts[4].parse::<u32>().map_err(|_| bad())? & 1 != 0 {
            return Err(bad());
        }
        let hash = BASE64URL_NOPAD
            .decode(parts[2].as_bytes())
            .map_err(|_| bad())?;
        let short = HEXUPPER.encode(&hash);
        if short.len() < 8 {
            return Err(bad());
        }
        let short = short[..8].to_owned();
        if let Some(expected) = expected_short
            && !expected.eq_ignore_ascii_case(&short)
        {
            return Err(Error::Protocol(
                "the certificate belongs to another device".into(),
            ));
        }
        Ok(short)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// An account certificate authority, as Xiaomi's would be.
    pub(crate) fn authority() -> (rcgen::Issuer<'static, rcgen::KeyPair>, Vec<u8>) {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let der = params.self_signed(&key).unwrap().der().to_vec();
        (rcgen::Issuer::new(params, key), der)
    }

    /// A device of account `uid`, certified by `ca`.
    pub(crate) fn device(
        ca: &(rcgen::Issuer<'static, rcgen::KeyPair>, Vec<u8>),
        uid: &str,
        device_id: &str,
        device_type: u32,
    ) -> Account {
        let key = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.distinguished_name.push(
            rcgen::DnType::CommonName,
            rcgen::DnValue::Utf8String(device_subject(uid, device_id, device_type)),
        );
        let cert3 = params.signed_by(&key, &ca.0).unwrap().der().to_vec();
        Account {
            uid: uid.into(),
            region: Region::Cn,
            device_id: device_id.into(),
            device_type,
            key: Zeroizing::new(key.serialize_der()),
            cert2: ca.1.clone(),
            cert3,
        }
    }

    #[test]
    fn subject_matches_the_documented_form() {
        let s = device_subject("123", "linux-abc", 4);
        let parts: Vec<&str> = s.split('.').collect();
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0], "lyra");
        assert_eq!(parts[3], "4");
        assert_eq!(
            parts[2],
            BASE64URL_NOPAD.encode(digest(&SHA256, b"linux-abc").as_ref())
        );
    }

    #[test]
    fn idm_encryption_round_trip() {
        let key = [7u8; 32];
        let sealed = aes_gcm(&key, b"{\"code\":0}").unwrap();
        assert_eq!(aes_gcm_open(&key, &sealed).unwrap(), b"{\"code\":0}");
        assert!(aes_gcm_open(&[8u8; 32], &sealed).is_err());
    }
}
