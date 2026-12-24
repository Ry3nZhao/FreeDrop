//! 小米互传 (Xiaomi Lyra): file sharing with Xiaomi phones. See
//! `docs/INTEROP.md` section 6.3.
//!
//! Two modes, chosen by the phone's visibility setting:
//!
//! * **Everyone** (built, [`lan`], [`session`], [`express`]): no account;
//!   an ephemeral key agreement encrypts the session but proves nothing
//!   about who the phone is (level D).
//! * **Same account** (built, [`session`]): after a one-time QR sign-in
//!   ([`account::QrLogin`]) this computer has its own device certificate
//!   ([`account::Account`]); phones prove they belong to the same account
//!   with theirs ([`auth`]), which makes the route level A. The handshake is
//!   written but not yet used by the session.

pub mod account;
pub mod auth;
pub mod discovery;
pub mod express;
mod http;
pub mod lan;
pub mod link;
pub mod pb;
pub mod session;
pub mod wire;

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use freedrop_net::MdnsHub;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use self::account::Account;
use self::lan::Shared;
use crate::{
    Error, ExternalHost, ExternalProtocol, ModuleContext, OutgoingOffer, Presence, ProtocolId,
    ProtocolState, Result, SendOutcome, TransferCtl, Visibility,
};

#[derive(Clone, Debug)]
pub struct XiaomiConfig {
    /// Address to take phones' connections on.
    pub bind: IpAddr,
    /// Browse and announce on mDNS (off in tests).
    pub mdns: bool,
}

impl Default for XiaomiConfig {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            mdns: true,
        }
    }
}

type Running = (Arc<Shared>, Vec<JoinHandle<()>>);

/// The module. Its state directory holds the account (see
/// [`account`] for the files) and the identifier we announce.
pub struct Xiaomi {
    ctx: ModuleContext,
    config: XiaomiConfig,
    hub: Option<Arc<MdnsHub>>,
    visibility: Arc<Mutex<Visibility>>,
    running: Mutex<Option<Running>>,
    /// Stands in for the account in the state directory (tests).
    account: Mutex<Option<Arc<Account>>>,
}

impl Xiaomi {
    pub fn new(ctx: ModuleContext) -> Self {
        Self::build(ctx, XiaomiConfig::default(), None)
    }

    /// Use the process's shared mDNS responder.
    pub fn with_hub(ctx: ModuleContext, config: XiaomiConfig, hub: Arc<MdnsHub>) -> Self {
        Self::build(ctx, config, Some(hub))
    }

    pub fn build(ctx: ModuleContext, config: XiaomiConfig, hub: Option<Arc<MdnsHub>>) -> Self {
        Self {
            visibility: Arc::new(Mutex::new(Visibility::new(&ctx))),
            ctx,
            config,
            hub,
            running: Mutex::new(None),
            account: Mutex::new(None),
        }
    }

    /// Run as this account instead of the one in the state directory.
    #[cfg(test)]
    pub(crate) fn signed_in_as(&self, account: Account) {
        *self.account.lock().unwrap() = Some(Arc::new(account));
    }

    fn shared(&self) -> Result<Arc<Shared>> {
        self.running
            .lock()
            .unwrap()
            .as_ref()
            .map(|r| r.0.clone())
            .ok_or(Error::NotRunning)
    }

    /// The UDP port phones connect to (changes after each transfer).
    pub fn port(&self) -> Option<u16> {
        self.shared().ok().map(|s| *s.port.lock().unwrap())
    }
}

#[async_trait]
impl ExternalProtocol for Xiaomi {
    fn id(&self) -> ProtocolId {
        ProtocolId::Xiaomi
    }

    async fn start(&self, host: Arc<dyn ExternalHost>) -> freedrop_core::Result<()> {
        if self.running.lock().unwrap().is_some() {
            return Ok(());
        }
        host.state(ProtocolId::Xiaomi, ProtocolState::Starting);
        let mdns = match (&self.hub, self.config.mdns) {
            (_, false) => None,
            (Some(hub), true) => Some((hub.clone(), false)),
            (None, true) => match MdnsHub::new() {
                Ok(hub) => Some((hub, true)),
                Err(err) => {
                    let reason = format!("mDNS is not available: {err}");
                    host.state(
                        ProtocolId::Xiaomi,
                        ProtocolState::Unavailable {
                            reason: reason.clone(),
                        },
                    );
                    return Err(Error::Unsupported(reason).into());
                }
            },
        };
        let given = self.account.lock().unwrap().clone();
        let account = match given {
            Some(account) => Some(account),
            None => match Account::load(&self.ctx.state_dir) {
                Ok(account) => account.map(Arc::new),
                Err(err) => {
                    tracing::warn!("Xiaomi: the saved account cannot be used: {err}");
                    None
                }
            },
        };
        let signed_in = account.is_some();
        let shared = Arc::new(Shared {
            host: host.clone(),
            visibility: self.visibility.clone(),
            peers: Mutex::new(Default::default()),
            owns_mdns: mdns.as_ref().is_some_and(|(_, own)| *own),
            mdns: mdns.map(|(hub, _)| hub),
            registered: Mutex::new(None),
            ident: lan::ident_for(&self.ctx, account.as_deref()),
            account,
            account_dir: self.ctx.state_dir.clone(),
            verified: Mutex::new(Default::default()),
            port: Mutex::new(0),
            stop: CancellationToken::new(),
        });
        let mut tasks = vec![tokio::spawn(lan::listen_loop(
            shared.clone(),
            self.config.bind,
        ))];
        if let Some(hub) = shared.mdns.clone() {
            tasks.push(tokio::spawn(lan::browse_loop(shared.clone(), hub)));
        }
        *self.running.lock().unwrap() = Some((shared, tasks));
        // Signed in, phones of the account are proven by certificate; phones
        // visible to everyone stay unverified either way (the radar marks them).
        host.state(
            ProtocolId::Xiaomi,
            if signed_in {
                ProtocolState::Ready
            } else {
                ProtocolState::Degraded {
                    reason:
                        "not signed in: only phones visible to everyone, without identity checks"
                            .into(),
                }
            },
        );
        Ok(())
    }

    async fn set_presence(&self, presence: Presence) {
        self.visibility.lock().unwrap().apply(&presence);
        if let Ok(shared) = self.shared() {
            shared.update_registration().await;
        }
    }

    async fn set_browsing(&self, on: bool) {
        self.visibility.lock().unwrap().browsing = on;
    }

    async fn send(
        &self,
        peer: &str,
        offer: OutgoingOffer,
        ctl: Arc<dyn TransferCtl>,
    ) -> freedrop_core::Result<SendOutcome> {
        let shared = self.shared()?;
        let phone = shared
            .peers
            .lock()
            .unwrap()
            .get(peer)
            .cloned()
            .ok_or_else(|| Error::UnknownPeer(peer.to_owned()))?;
        Ok(lan::send(&shared, phone, offer, ctl).await?)
    }

    async fn shutdown(&self) {
        let running = self.running.lock().unwrap().take();
        let Some((shared, tasks)) = running else {
            return;
        };
        shared.stop.cancel();
        shared.update_registration().await;
        if let Some(hub) = &shared.mdns
            && shared.owns_mdns
        {
            hub.shutdown().await;
        }
        for task in tasks {
            task.abort();
        }
        shared.host.state(ProtocolId::Xiaomi, ProtocolState::Off);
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
