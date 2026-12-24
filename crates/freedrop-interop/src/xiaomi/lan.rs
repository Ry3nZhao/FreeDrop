// SPDX-License-Identifier: GPL-3.0-only
//! The LAN side of the Xiaomi adapter: find phones on mDNS, announce
//! ourselves while discoverable, take the phone's connection on our UDP
//! port, and run [`session`](super::session) and [`express`](super::express)
//! for each transfer. Signed in, phones of the same account are proven by
//! certificate and reported as verified; others only reach us, and we them,
//! while visible to everyone.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use freedrop_core::DeviceKind;
use freedrop_core::model::{ItemKind, TransferItem};
use freedrop_net::MdnsHub;
use mdns_sd::{ScopedIp, ServiceEvent, ServiceInfo};
use tokio::net::UdpSocket;
use tokio_util::sync::CancellationToken;

use super::account::Account;
use super::discovery::{self, Advert};
use super::express::{self, OutgoingFile};
use super::link::{CONV, KcpLink};
use super::session::{self, Control, Identity, Session};
use crate::{
    Error, ExternalHost, ExternalIncoming, ExternalPeer, ModuleContext, OutgoingItem,
    OutgoingOffer, PeerAuth, PeerCaps, ProtocolId, Result, SendOutcome, TransferCtl, Visibility,
};

pub const CAPS: PeerCaps = PeerCaps {
    files: true,
    folders: false,
    text: false,
    links: false,
};

#[derive(Clone, Debug)]
pub struct Phone {
    pub peer: ExternalPeer,
    pub addr: SocketAddr,
    pub medium: u64,
}

pub(crate) struct Shared {
    pub host: Arc<dyn ExternalHost>,
    pub visibility: Arc<Mutex<Visibility>>,
    pub peers: Mutex<HashMap<String, Phone>>,
    pub mdns: Option<Arc<MdnsHub>>,
    pub owns_mdns: bool,
    pub registered: Mutex<Option<String>>,
    pub ident: [u8; 4],
    /// Signed in: the account, and the directory of its paired devices.
    pub account: Option<Arc<Account>>,
    pub account_dir: PathBuf,
    /// Keys of phones proven to be of the same account.
    pub verified: Mutex<HashSet<String>>,
    pub port: Mutex<u16>,
    pub stop: CancellationToken,
}

fn key_of(ident: &str) -> String {
    format!("lyra:{ident}")
}

impl Shared {
    fn discoverable(&self) -> bool {
        self.visibility.lock().unwrap().discoverable
    }

    pub fn identity(&self) -> Identity {
        Identity::new(&self.visibility.lock().unwrap().name)
    }

    fn signed_in(&self) -> Option<(&Account, &std::path::Path)> {
        self.account
            .as_deref()
            .map(|a| (a, self.account_dir.as_path()))
    }

    /// How sure we are of the phone behind `key`.
    fn auth_of(&self, key: &str) -> PeerAuth {
        if self.verified.lock().unwrap().contains(key) {
            PeerAuth::Verified
        } else {
            PeerAuth::None
        }
    }

    /// A session proved the phone behind `peer`: keep its certificate for
    /// later and show it as verified.
    fn proven(&self, mut peer: ExternalPeer, proof: &super::auth::Peer) {
        if let Err(err) = session::save_peer(&self.account_dir, proof) {
            tracing::warn!("Xiaomi: cannot keep the phone's certificate: {err}");
        }
        let new = self.verified.lock().unwrap().insert(peer.key.clone());
        if new {
            peer.auth = PeerAuth::Verified;
            if let Some(phone) = self.peers.lock().unwrap().get_mut(&peer.key) {
                phone.peer.auth = PeerAuth::Verified;
            }
            self.host.peer_found(peer);
        }
    }

    /// Announce on mDNS while discoverable, withdraw otherwise.
    pub async fn update_registration(&self) {
        let Some(hub) = &self.mdns else { return };
        let old = self.registered.lock().unwrap().take();
        if let Some(fullname) = old {
            hub.unregister(&fullname).await;
        }
        let port = *self.port.lock().unwrap();
        if !self.discoverable() || self.stop.is_cancelled() || port == 0 {
            return;
        }
        let name = self.visibility.lock().unwrap().name.clone();
        let instance: String = self.ident.iter().map(|b| format!("{b:02X}")).collect();
        let host = format!("fd-lyra-{}.local.", instance.to_ascii_lowercase());
        let txt = discovery::announce(self.ident, port, &name);
        let txt: Vec<(&str, &str)> = txt.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match ServiceInfo::new(discovery::SERVICE, &instance, &host, (), port, &txt[..]) {
            Ok(service) => match hub.register(service.enable_addr_auto()) {
                Ok(fullname) => *self.registered.lock().unwrap() = Some(fullname),
                Err(err) => tracing::warn!("Xiaomi: cannot advertise: {err}"),
            },
            Err(err) => tracing::warn!("Xiaomi: cannot advertise: {err}"),
        }
    }

    /// The key of the phone at `ip`, reporting an unnamed one if it was
    /// never seen on mDNS.
    fn key_for(&self, ip: IpAddr, device_type: Option<u64>) -> String {
        let found = self
            .peers
            .lock()
            .unwrap()
            .values()
            .find(|p| p.addr.ip() == ip)
            .map(|p| p.peer.key.clone());
        found.unwrap_or_else(|| {
            let key = format!("lyra-ip:{ip}");
            self.host.peer_found(ExternalPeer {
                protocol: ProtocolId::Xiaomi,
                key: key.clone(),
                name: if device_type == Some(2) {
                    "Xiaomi tablet".into()
                } else {
                    "Xiaomi phone".into()
                },
                kind: DeviceKind::Android,
                model: None,
                caps: CAPS,
                auth: PeerAuth::None,
            });
            key
        })
    }
}

pub fn peer_from(advert: &Advert) -> ExternalPeer {
    let name = if !advert.name.is_empty() {
        advert.name.clone()
    } else if advert.is_tablet() {
        "Xiaomi tablet".into()
    } else {
        "Xiaomi phone".into()
    };
    ExternalPeer {
        protocol: ProtocolId::Xiaomi,
        key: key_of(&advert.ident),
        name,
        kind: DeviceKind::Android,
        model: None,
        caps: CAPS,
        auth: PeerAuth::None,
    }
}

fn phone_from(shared: &Shared, service: &mdns_sd::ResolvedService) -> Option<(Phone, bool)> {
    let app = service.txt_properties.get_property_val("AppData")??;
    let medium = service.txt_properties.get_property_val("MediumType")??;
    let advert = discovery::parse(app, medium)?;
    let ours: String = shared.ident.iter().map(|b| format!("{b:02x}")).collect();
    let instance = service.fullname.split('.').next()?.to_ascii_lowercase();
    if advert.ident == ours || instance != advert.ident || advert.device_type == discovery::OUR_TYPE
    {
        return None;
    }
    let addr = service.addresses.iter().find_map(|a| match a {
        ScopedIp::V4(v4) => Some(SocketAddr::new(IpAddr::V4(*v4.addr()), advert.port)),
        _ => None,
    })?;
    let mut peer = peer_from(&advert);
    peer.auth = shared.auth_of(&peer.key);
    Some((
        Phone {
            peer,
            addr,
            medium: advert.medium,
        },
        advert.sharing,
    ))
}

pub(crate) async fn browse_loop(shared: Arc<Shared>, hub: Arc<MdnsHub>) {
    let mut receiver = match hub.subscribe(discovery::SERVICE) {
        Ok(r) => r,
        Err(err) => {
            tracing::warn!("Xiaomi: cannot browse: {err}");
            return;
        }
    };
    let mut names: HashMap<String, String> = HashMap::new();
    loop {
        let event = tokio::select! {
            _ = shared.stop.cancelled() => break,
            e = receiver.recv() => match e { Some(e) => e, None => break },
        };
        match event {
            ServiceEvent::ServiceResolved(service) => {
                let Some((phone, sharing)) = phone_from(&shared, &service) else {
                    continue;
                };
                let key = phone.peer.key.clone();
                // A phone not visible to everyone may still be one of the
                // account's; trying is the only way to tell.
                if !sharing && shared.account.is_none() {
                    names.remove(&service.fullname);
                    if shared.peers.lock().unwrap().remove(&key).is_some() {
                        shared.host.peer_lost(ProtocolId::Xiaomi, &key);
                    }
                    continue;
                }
                names.insert(service.fullname.clone(), key.clone());
                let changed = shared
                    .peers
                    .lock()
                    .unwrap()
                    .insert(key, phone.clone())
                    .is_none_or(|old| old.peer != phone.peer || old.addr != phone.addr);
                if changed {
                    shared.host.peer_found(phone.peer);
                }
            }
            ServiceEvent::ServiceRemoved(_, fullname) => {
                if let Some(key) = names.remove(&fullname) {
                    shared.peers.lock().unwrap().remove(&key);
                    shared.host.peer_lost(ProtocolId::Xiaomi, &key);
                }
            }
            _ => {}
        }
    }
}

/// The first datagram of a phone's connection: a KCP push with sequence 0
/// carrying a physical frame.
fn opens_session(packet: &[u8], from: SocketAddr) -> bool {
    if packet.len() < 28 || from.port() < 1024 {
        return false;
    }
    let le = |i: usize| u32::from_le_bytes(packet[i..i + 4].try_into().unwrap());
    let len = le(20) as usize;
    (le(0), packet[4], packet[5], le(12), le(16)) == (CONV, 81, 0, 0, 0)
        && (4..=1400).contains(&len)
        && 24 + len <= packet.len()
        && packet[24..26] == [9, 4]
}

/// Take phones' connections, one transfer at a time, on a fresh port each.
pub(crate) async fn listen_loop(shared: Arc<Shared>, bind: IpAddr) {
    while !shared.stop.is_cancelled() {
        let socket = match UdpSocket::bind((bind, 0)).await {
            Ok(s) => s,
            Err(err) => {
                tracing::warn!("Xiaomi: cannot listen: {err}");
                return;
            }
        };
        *shared.port.lock().unwrap() = socket.local_addr().map(|a| a.port()).unwrap_or(0);
        shared.update_registration().await;
        let mut buf = vec![0u8; 2048];
        let (first, from) = loop {
            let received = tokio::select! {
                _ = shared.stop.cancelled() => return,
                r = socket.recv_from(&mut buf) => r,
            };
            match received {
                Ok((n, from)) if shared.discoverable() && opens_session(&buf[..n], from) => {
                    break (buf[..n].to_vec(), from);
                }
                Ok(_) => {}
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionReset => {}
                Err(err) => {
                    tracing::debug!("Xiaomi: listening failed: {err}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        };
        let link = KcpLink::with_first(socket, from, Some(first));
        let run = receive(&shared, link);
        tokio::select! {
            _ = shared.stop.cancelled() => return,
            result = run => if let Err(err) = result {
                tracing::info!("Xiaomi: receiving from {from}: {err}");
            },
        }
    }
}

async fn receive(shared: &Shared, link: KcpLink) -> Result<()> {
    let control = Control::new(link);
    let (phone, local) = (control.peer().ip(), control.local().ip());
    let mut session = Session::new(control);
    session
        .accept_service(
            &shared.identity(),
            shared.ident,
            shared.signed_in(),
            shared.discoverable(),
        )
        .await?;
    let lane = express::accept_lane(&session).await?;
    let key = shared.key_for(phone, session.peer_type);
    if let Some(proof) = &session.peer {
        let peer = shared
            .peers
            .lock()
            .unwrap()
            .get(&key)
            .map(|p| p.peer.clone());
        if let Some(peer) = peer {
            shared.proven(peer, proof);
        } else {
            let _ = session::save_peer(&shared.account_dir, proof);
            shared.verified.lock().unwrap().insert(key.clone());
        }
    }
    let auth = shared.auth_of(&key);
    let host = shared.host.clone();
    express::receive_on(&lane, local, phone, |files| async move {
        let items = files
            .iter()
            .map(|f| TransferItem {
                name: f.name.clone(),
                size: f.size,
                kind: ItemKind::File,
                file_count: 1,
            })
            .collect();
        host.incoming(ExternalIncoming {
            protocol: ProtocolId::Xiaomi,
            key,
            items,
            text_preview: None,
            thumbnail: None,
            auth,
            verification_code: None,
            identity_changed: false,
        })
        .await
    })
    .await?;
    Ok(())
}

pub(crate) async fn send(
    shared: &Shared,
    phone: Phone,
    offer: OutgoingOffer,
    ctl: Arc<dyn TransferCtl>,
) -> Result<SendOutcome> {
    let mut files = Vec::new();
    for item in offer.items {
        match item {
            OutgoingItem::File {
                path,
                name,
                size,
                mime,
            } => files.push(OutgoingFile {
                path,
                name,
                size,
                mime: mime.unwrap_or_else(|| "application/octet-stream".into()),
            }),
            _ => {
                return Err(Error::Unsupported(
                    "Xiaomi phones take only files this way".into(),
                ));
            }
        }
    }
    let cancel = ctl.cancelled();
    let identity = shared.identity();
    let run = async {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        let mut session = Session::new(Control::new(KcpLink::new(socket, phone.addr)));
        session
            .negotiate(&identity, phone.medium, shared.account.as_deref())
            .await
            .map_err(|err| {
                match err {
                Error::Protocol(reason) if reason.contains("trust_mode") => Error::Unsupported(
                    "this phone is not visible to everyone and not signed in to your Xiaomi account"
                        .into(),
                ),
                other => other,
            }
            })?;
        if let Some(proof) = &session.peer {
            shared.proven(phone.peer.clone(), proof);
        }
        session.open_service(&identity).await?;
        session.acknowledge()?;
        let proxy = express::open_proxy(&session).await?;
        express::send_on(
            &proxy,
            phone.addr.ip(),
            &identity.name,
            &identity.app_id,
            &files,
            ctl.clone(),
        )
        .await
    };
    tokio::select! {
        outcome = run => outcome,
        _ = cancel.cancelled() => Ok(SendOutcome::Cancelled),
    }
}

/// The identifier in our announcement. Signed in, it is the short ID of
/// our device certificate, which phones of the account check it against.
pub fn ident_for(ctx: &ModuleContext, account: Option<&Account>) -> [u8; 4] {
    if let Some(account) = account
        && let Ok(bytes) = data_encoding::HEXUPPER_PERMISSIVE.decode(account.short_id().as_bytes())
        && let Ok(ident) = <[u8; 4]>::try_from(bytes.as_slice())
    {
        return ident;
    }
    load_ident(ctx)
}

/// The identifier in our announcement when signed out, kept across restarts.
pub fn load_ident(ctx: &ModuleContext) -> [u8; 4] {
    let path = ctx.state_dir.join("lyra-ident");
    if let Ok(raw) = std::fs::read(&path)
        && let Ok(ident) = <[u8; 4]>::try_from(raw.as_slice())
    {
        return ident;
    }
    let ident = crate::random_bytes::<4>();
    let _ = std::fs::create_dir_all(&ctx.state_dir);
    let _ = std::fs::write(&path, ident);
    ident
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::xiaomi::express::tests::{Ctl, Received, Sink, files, phone_lane, phone_proxy};
    use crate::xiaomi::session::MEDIUM_LAN;
    use crate::xiaomi::{Xiaomi, XiaomiConfig};
    use crate::{ExternalProtocol, Presence};
    use async_trait::async_trait;
    use freedrop_core::external::{IncomingSink, ProtocolState};

    #[derive(Default)]
    struct Host {
        peers: Mutex<Vec<ExternalPeer>>,
        states: Mutex<Vec<ProtocolState>>,
        auths: Mutex<Vec<PeerAuth>>,
        got: Received,
    }

    #[async_trait]
    impl ExternalHost for Host {
        fn peer_found(&self, peer: ExternalPeer) {
            self.peers.lock().unwrap().push(peer);
        }
        fn peer_lost(&self, _: ProtocolId, _: &str) {}
        fn state(&self, _: ProtocolId, state: ProtocolState) {
            self.states.lock().unwrap().push(state);
        }
        async fn incoming(&self, request: ExternalIncoming) -> Option<Box<dyn IncomingSink>> {
            assert_eq!(request.protocol, ProtocolId::Xiaomi);
            self.auths.lock().unwrap().push(request.auth);
            assert_eq!(request.items.len(), 3);
            Some(Box::new(Sink {
                got: self.got.clone(),
                cancel: CancellationToken::new(),
            }))
        }
    }

    #[tokio::test]
    async fn the_adapter_receives_and_sends() {
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let outgoing: Vec<OutgoingFile> = files.iter().map(|f| f.0.clone()).collect();
        let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let ctx = ModuleContext {
            device_name: "PC".into(),
            device_kind: DeviceKind::Windows,
            state_dir: dir.path().join("state"),
        };
        let xiaomi = Xiaomi::build(
            ctx,
            XiaomiConfig {
                bind: localhost,
                mdns: false,
            },
            None,
        );
        let host = Arc::new(Host::default());
        xiaomi.start(host.clone()).await.unwrap();
        assert!(matches!(
            host.states.lock().unwrap().last(),
            Some(ProtocolState::Degraded { .. })
        ));
        xiaomi
            .set_presence(Presence::Everyone {
                name: "FreeDrop PC".into(),
                kind: DeviceKind::Windows,
                until: None,
            })
            .await;
        let mut port = 0;
        while port == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            port = xiaomi.port().unwrap();
        }

        // A phone sends three files to us.
        let phone = Identity::new("Xiaomi 14");
        let socket = UdpSocket::bind((localhost, 0)).await.unwrap();
        let mut session = Session::new(Control::new(KcpLink::new(
            socket,
            SocketAddr::new(localhost, port),
        )));
        session.negotiate(&phone, MEDIUM_LAN, None).await.unwrap();
        session.open_service(&phone).await.unwrap();
        session.acknowledge().unwrap();
        let lane = phone_lane(&session).await;
        let outcome = express::send_on(
            &lane,
            localhost,
            "Xiaomi 14",
            "x",
            &outgoing,
            Arc::new(Ctl::default()),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SendOutcome::Done);
        assert_eq!(host.got.0.lock().unwrap().len(), 3);
        assert_eq!(*host.auths.lock().unwrap(), [PeerAuth::None]);
        assert_eq!(host.peers.lock().unwrap()[0].key, "lyra-ip:127.0.0.1");
        drop((lane, session));

        // We send them back to a phone listening on its own port.
        let socket = UdpSocket::bind((localhost, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let shared = xiaomi.shared().unwrap();
        let key = "lyra:abcd0102".to_string();
        shared.peers.lock().unwrap().insert(
            key.clone(),
            Phone {
                peer: peer_from(
                    &discovery::parse(
                        discovery::announce([0xab, 0xcd, 1, 2], addr.port(), "Xiaomi 14")[0]
                            .1
                            .as_bytes(),
                        b"128",
                    )
                    .unwrap(),
                ),
                addr,
                medium: MEDIUM_LAN,
            },
        );
        let got = Received::default();
        let listen = async {
            let mut buf = vec![0u8; 2048];
            let (n, from) = socket.recv_from(&mut buf).await.unwrap();
            let link = KcpLink::with_first(socket, from, Some(buf[..n].to_vec()));
            let mut session = Session::new(Control::new(link));
            session
                .accept_service(&phone, [0xab, 0xcd, 1, 2], None, true)
                .await
                .unwrap();
            let proxy = phone_proxy(&session).await;
            let sink = got.clone();
            express::receive_on(&proxy, localhost, localhost, |_| async move {
                Some(Box::new(Sink {
                    got: sink,
                    cancel: CancellationToken::new(),
                }) as Box<dyn IncomingSink>)
            })
            .await
            .unwrap()
        };
        let offer = OutgoingOffer {
            items: outgoing
                .iter()
                .map(|f| OutgoingItem::File {
                    path: f.path.clone(),
                    name: f.name.clone(),
                    size: f.size,
                    mime: None,
                })
                .collect(),
            thumbnail: None,
        };
        let (accepted, outcome) =
            tokio::join!(listen, xiaomi.send(&key, offer, Arc::new(Ctl::default())));
        assert!(accepted);
        assert_eq!(outcome.unwrap(), SendOutcome::Done);
        let received = got.0.lock().unwrap().clone();
        assert_eq!(received[1].1, files[1].1);
        xiaomi.shutdown().await;
    }

    #[tokio::test]
    async fn phones_of_the_same_account_are_verified() {
        use crate::xiaomi::account::tests::{authority, device};
        let dir = tempfile::tempdir().unwrap();
        let files = files(dir.path());
        let outgoing: Vec<OutgoingFile> = files.iter().map(|f| f.0.clone()).collect();
        let localhost = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let ca = authority();
        let pc_account = device(&ca, "10086", "windows-pc", 4);
        let phone_account = device(&ca, "10086", "phone-1", 1);
        let state = dir.path().join("state");
        let xiaomi = Xiaomi::build(
            ModuleContext {
                device_name: "PC".into(),
                device_kind: DeviceKind::Windows,
                state_dir: state.clone(),
            },
            XiaomiConfig {
                bind: localhost,
                mdns: false,
            },
            None,
        );
        xiaomi.signed_in_as(device(&ca, "10086", "windows-pc", 4));
        let host = Arc::new(Host::default());
        xiaomi.start(host.clone()).await.unwrap();
        assert!(matches!(
            host.states.lock().unwrap().last(),
            Some(ProtocolState::Ready)
        ));
        // We announce the short ID of our certificate.
        let shared = xiaomi.shared().unwrap();
        let ident: String = shared.ident.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(ident, pc_account.short_id());
        xiaomi
            .set_presence(Presence::Everyone {
                name: "FreeDrop PC".into(),
                kind: DeviceKind::Windows,
                until: None,
            })
            .await;
        let mut port = 0;
        while port == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
            port = xiaomi.port().unwrap();
        }

        // The phone sends: both sides prove themselves by certificate.
        let phone = Identity::new("Xiaomi 14");
        let socket = UdpSocket::bind((localhost, 0)).await.unwrap();
        let mut session = Session::new(Control::new(KcpLink::new(
            socket,
            SocketAddr::new(localhost, port),
        )));
        session
            .negotiate(&phone, MEDIUM_LAN, Some(&phone_account))
            .await
            .unwrap();
        assert_eq!(
            session.peer.as_ref().unwrap().short_id,
            pc_account.short_id()
        );
        session.open_service(&phone).await.unwrap();
        session.acknowledge().unwrap();
        let lane = phone_lane(&session).await;
        let outcome = express::send_on(
            &lane,
            localhost,
            "Xiaomi 14",
            "x",
            &outgoing,
            Arc::new(Ctl::default()),
        )
        .await
        .unwrap();
        assert_eq!(outcome, SendOutcome::Done);
        assert_eq!(*host.auths.lock().unwrap(), [PeerAuth::Verified]);
        // Its certificate is kept for the handshake it may open with later.
        assert!(session::load_peer(&state, &pc_account, &phone_account.short_id(), 1).is_some());
        drop((lane, session));

        // We send to the phone, which lets in only its own account.
        let socket = UdpSocket::bind((localhost, 0)).await.unwrap();
        let addr = socket.local_addr().unwrap();
        let phone_ident: [u8; 4] = data_encoding::HEXUPPER
            .decode(phone_account.short_id().as_bytes())
            .unwrap()
            .try_into()
            .unwrap();
        let advert = discovery::parse(
            discovery::announce(phone_ident, addr.port(), "Xiaomi 14")[0]
                .1
                .as_bytes(),
            b"128",
        )
        .unwrap();
        let key = peer_from(&advert).key;
        shared.peers.lock().unwrap().insert(
            key.clone(),
            Phone {
                peer: peer_from(&advert),
                addr,
                medium: MEDIUM_LAN,
            },
        );
        let phone_dir = dir.path().join("phone");
        let got = Received::default();
        let listen = async {
            let mut buf = vec![0u8; 2048];
            let (n, from) = socket.recv_from(&mut buf).await.unwrap();
            let link = KcpLink::with_first(socket, from, Some(buf[..n].to_vec()));
            let mut session = Session::new(Control::new(link));
            session
                .accept_service(
                    &phone,
                    phone_ident,
                    Some((&phone_account, phone_dir.as_path())),
                    false,
                )
                .await
                .unwrap();
            assert!(session.peer.is_some());
            let proxy = phone_proxy(&session).await;
            let sink = got.clone();
            express::receive_on(&proxy, localhost, localhost, |_| async move {
                Some(Box::new(Sink {
                    got: sink,
                    cancel: CancellationToken::new(),
                }) as Box<dyn IncomingSink>)
            })
            .await
            .unwrap()
        };
        let offer = OutgoingOffer {
            items: outgoing
                .iter()
                .map(|f| OutgoingItem::File {
                    path: f.path.clone(),
                    name: f.name.clone(),
                    size: f.size,
                    mime: None,
                })
                .collect(),
            thumbnail: None,
        };
        let (accepted, outcome) =
            tokio::join!(listen, xiaomi.send(&key, offer, Arc::new(Ctl::default())));
        assert!(accepted);
        assert_eq!(outcome.unwrap(), SendOutcome::Done);
        // The radar now shows the phone as verified.
        let verified = host
            .peers
            .lock()
            .unwrap()
            .iter()
            .any(|p| p.key == key && p.auth == PeerAuth::Verified);
        assert!(verified);
        assert_eq!(
            shared.peers.lock().unwrap()[&key].peer.auth,
            PeerAuth::Verified
        );
        xiaomi.shutdown().await;
    }

    #[test]
    fn first_datagrams() {
        let mut packet = CONV.to_le_bytes().to_vec();
        packet.extend_from_slice(&[81, 0, 0, 1, 0, 0, 0, 0]);
        packet.extend_from_slice(&[0; 8]);
        packet.extend_from_slice(&6u32.to_le_bytes());
        packet.extend_from_slice(&[9, 4, 0, 6, 0, 0]);
        let from: SocketAddr = "192.168.1.5:40000".parse().unwrap();
        assert!(opens_session(&packet, from));
        assert!(!opens_session(&packet, "192.168.1.5:53".parse().unwrap()));
        packet[24] = 17;
        assert!(!opens_session(&packet, from));
    }
}
