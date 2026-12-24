//! 小米互传 (Xiaomi Lyra): file sharing with Xiaomi phones signed in to the
//! same Xiaomi account. See `docs/INTEROP.md` section 6.3.
//!
//! Signing in is a one-time QR scan ([`account::QrLogin`]), after which this
//! computer has its own device certificate from Xiaomi
//! ([`account::Account`]). Phones prove they belong to the same account with
//! theirs, which is what makes this route level A.
//!
//! Built so far: the account (sign-in, certificate, checking a phone's
//! certificate, signing out). The transfer itself (mDNS discovery of
//! `_lyra-mdns._udp`, KCP over UDP, the certificate handshake and the file
//! stream) comes next; until then the module reports itself unavailable,
//! with the reason.

pub mod account;
pub mod auth;
pub mod discovery;
pub mod express;
mod http;
pub mod link;
pub mod pb;
pub mod session;
pub mod wire;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;

use self::account::Account;
use crate::{
    Error, ExternalHost, ExternalProtocol, ModuleContext, OutgoingOffer, Presence, ProtocolId,
    ProtocolState, Result, SendOutcome, TransferCtl,
};

/// The module. Its state directory holds the account (see
/// [`account`] for the files).
pub struct Xiaomi {
    dir: PathBuf,
    host: tokio::sync::Mutex<Option<Arc<dyn ExternalHost>>>,
}

impl Xiaomi {
    pub fn new(ctx: ModuleContext) -> Self {
        Self {
            dir: ctx.state_dir,
            host: tokio::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl ExternalProtocol for Xiaomi {
    fn id(&self) -> ProtocolId {
        ProtocolId::Xiaomi
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> freedrop_core::Result<()> {
        let reason = match Account::load(&self.dir) {
            Ok(None) => "sign in with a Xiaomi account first".to_owned(),
            Ok(Some(account)) => format!(
                "signed in (account {}); transfers with Xiaomi phones are not built yet",
                mask(&account.uid)
            ),
            Err(err) => format!("the saved Xiaomi sign-in cannot be used: {err}"),
        };
        *self.host.lock().await = Some(host);
        Err(Error::Unsupported(reason).into())
    }

    async fn set_presence(&self, _presence: Presence) {}

    async fn set_browsing(&self, _on: bool) {}

    async fn send(
        &self,
        peer: &str,
        _offer: OutgoingOffer,
        _ctl: Arc<dyn TransferCtl>,
    ) -> freedrop_core::Result<SendOutcome> {
        Err(Error::UnknownPeer(peer.to_owned()).into())
    }

    async fn shutdown(&self) {
        if let Some(host) = self.host.lock().await.take() {
            host.state(ProtocolId::Xiaomi, ProtocolState::Off);
        }
    }
}

/// Where the module keeps the account under FreeDrop's data directory (the
/// same place [`crate::switch::standard_modules`] gives it).
pub fn account_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("interop").join(ProtocolId::Xiaomi.as_str())
}

/// A sign-in from the settings page: the QR code, then waiting for the
/// phone, then the device certificate.
pub struct Login {
    qr: tokio::sync::Mutex<Option<account::QrLogin>>,
    cancel: CancellationToken,
    dir: PathBuf,
    endpoints: account::Endpoints,
    /// The QR code image (PNG).
    pub image: Vec<u8>,
    pub expires_in: std::time::Duration,
}

impl Login {
    /// Ask Xiaomi for a QR code. `locale` like `zh-CN`.
    pub async fn begin(dir: PathBuf, region: account::Region, locale: &str) -> Result<Self> {
        let endpoints = account::Endpoints::default();
        let qr = account::QrLogin::begin(endpoints.clone(), region, locale).await?;
        Ok(Self {
            image: qr.image.clone(),
            expires_in: qr.expires_in,
            qr: tokio::sync::Mutex::new(Some(qr)),
            cancel: CancellationToken::new(),
            dir,
            endpoints,
        })
    }

    /// Wait for the phone's confirmation and register this computer.
    pub async fn finish(&self) -> Result<Account> {
        let qr = self
            .qr
            .lock()
            .await
            .take()
            .ok_or_else(|| Error::Protocol("this sign-in is already used".into()))?;
        let credentials = qr.wait(self.cancel.clone()).await?;
        Account::register(&self.dir, &self.endpoints, &credentials).await
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }
}

/// `12****89`: enough to recognise one's own account.
pub fn mask(uid: &str) -> String {
    let chars: Vec<char> = uid.chars().collect();
    if chars.len() <= 4 {
        return "*".repeat(chars.len());
    }
    let head: String = chars[..2].iter().collect();
    let tail: String = chars[chars.len() - 2..].iter().collect();
    format!("{head}{}{tail}", "*".repeat(chars.len() - 4))
}

#[cfg(test)]
mod tests;
