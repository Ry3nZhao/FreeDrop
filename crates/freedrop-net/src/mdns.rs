//! mDNS / DNS-SD discovery.
//!
//! Service type: `_freedrop._udp.local.`
//!
//! TXT record keys (all optional except `v`):
//!
//! | key  | meaning                                                         |
//! |------|-----------------------------------------------------------------|
//! | `v`  | highest protocol version spoken                                 |
//! | `id` | device ID (only when visible to everyone)                       |
//! | `n`  | device name (only when visible to everyone)                     |
//! | `k`  | device kind: `windows`, `linux`, `android`, `macos`, `ios`      |
//! | `b`  | base32 beacon (only when visible to paired devices)             |
//! | `p`  | `1` while the device shows a pairing code                       |
//!
//! The service instance name and the host name are random and are replaced
//! whenever the announcement changes, so they do not identify the device.
//!
//! The host name has A and AAAA records for the addresses of each interface.
//! IPv6 link-local addresses are reported with the interface they were seen
//! on, so they can be dialled.
//!
//! # Unicast presence
//!
//! Some networks deliver multicast in one direction only (seen in practice:
//! an access point that stops forwarding group-addressed frames to a Wi-Fi
//! station while still forwarding that station's own multicast to the wired
//! side). The deaf device is then seen by others but sees nobody. To keep
//! discovery mutual, our own records are also sent as a unicast mDNS response
//!
//! - to every instance we resolve, at once and then every
//!   [`PRESENCE_INTERVAL`], and
//! - to whoever asks for the FreeDrop service by multicast: a second socket
//!   on the mDNS port listens for such queries, because the deaf device's
//!   questions do arrive even though the multicast answers never reach it.
//!   Its cache then keeps asking before the records expire, which keeps the
//!   exchange alive for as long as it is there.
//!
//! Every [`PRESENCE_INTERVAL`], and whenever an instance is resolved for the
//! first time, we also multicast our
//! announcement again: a device that cannot hear our questions never answers
//! them, so someone who started after it would not learn about it otherwise.
//!
//! The packet holds exactly what we multicast anyway and only goes to devices
//! that announced or asked for the FreeDrop service themselves. The unicast
//! presence uses IPv4 only; the IPv6 records go out by multicast.
//!
//! Each unicast packet goes to two ports: the mDNS port, where the peer's
//! mDNS responder picks it up like any answer, and [`PRESENCE_PORT`], where
//! FreeDrop itself listens. The second one is needed on macOS, where the
//! system's mDNSResponder owns unicast to port 5353 and the packet would
//! never reach us. What arrives on [`PRESENCE_PORT`] is read here and
//! reported like a resolved instance ("direct" sightings); it expires when
//! it is not repeated within [`HOST_TTL`].

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV6, UdpSocket};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use freedrop_core::backend::{
    AdIdentity, Announcement, Discovery, DiscoveryEvent, PeerAddr, Sighting,
};
use freedrop_core::{DeviceId, DeviceKind, Error, Result};
use mdns_sd::{IfKind, ResolvedService, ScopedIp, ServiceDaemon, ServiceEvent, ServiceInfo};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// DNS-SD service type of FreeDrop.
pub const SERVICE_TYPE: &str = "_freedrop._udp.local.";

const KEY_PREFIX: &str = "mdns:";

/// How often our records are repeated to every resolved instance by unicast.
/// Well under [`HOST_TTL`], so a device that only hears us this way never
/// sees the records expire.
const PRESENCE_INTERVAL: Duration = Duration::from_secs(20);
const MDNS_PORT: u16 = 5353;
/// UDP port on which FreeDrop listens for unicast presence packets itself
/// (see the module documentation). Fixed, because a device that asks by
/// multicast only reveals its address, not any port of its own. Below the
/// usual ephemeral ranges so that it is rarely taken.
pub const PRESENCE_PORT: u16 = 25353;
const MDNS_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 251);
/// A device asking again within this time is not answered twice.
const QUERY_REPLY_GAP: Duration = Duration::from_secs(1);
/// Lifetimes of the records, as mDNS prescribes: short for those that name a
/// host, long for the others.
const HOST_TTL: u32 = 120;
const OTHER_TTL: u32 = 4500;

/// What we currently have registered, in the form needed to repeat it by hand.
#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnRecord {
    fullname: String,
    host: String,
    port: u16,
    txt: Vec<(String, String)>,
}

#[derive(Default)]
struct State {
    /// Full name of the currently registered service instance.
    registered: Option<String>,
    /// Every instance name we ever registered (lower case), to filter our own
    /// announcements out of browse results.
    own: HashSet<String>,
    last: Option<Announcement>,
    /// Instances of other devices currently resolved, to re-check them when
    /// the network changes.
    seen: HashSet<String>,
    /// IPv4 addresses of those instances, for the unicast presence.
    peers: HashMap<String, Vec<Ipv4Addr>>,
    /// Instances heard only on [`PRESENCE_PORT`]: when last heard, and from
    /// where. Also receive our presence.
    direct: HashMap<String, (Instant, Ipv4Addr)>,
    record: Option<OwnRecord>,
    /// The registration behind `record`, to announce it again.
    info: Option<ServiceInfo>,
    closed: bool,
}

/// mDNS implementation of [`Discovery`].
pub struct MdnsDiscovery {
    daemon: ServiceDaemon,
    state: Arc<Mutex<State>>,
    /// Set when the daemon is shared ([`crate::MdnsHub`]): then shutting
    /// down withdraws our records but leaves the daemon running.
    hub: Option<Arc<crate::MdnsHub>>,
}

impl MdnsDiscovery {
    /// Start the mDNS responder on all non-loopback interfaces, IPv4 and
    /// IPv6.
    pub fn new() -> Result<Self> {
        let daemon = ServiceDaemon::new().map_err(discovery_error)?;
        daemon
            .disable_interface(vec![IfKind::LoopbackV4, IfKind::LoopbackV6])
            .map_err(discovery_error)?;
        Ok(MdnsDiscovery {
            daemon,
            state: Arc::default(),
            hub: None,
        })
    }

    /// Use the shared responder of `hub` (see [`crate::hub`]).
    pub fn with_hub(hub: Arc<crate::MdnsHub>) -> Self {
        MdnsDiscovery {
            daemon: hub.daemon().clone(),
            state: Arc::default(),
            hub: Some(hub),
        }
    }
}

fn discovery_error(err: impl std::fmt::Display) -> Error {
    Error::Discovery(err.to_string())
}

pub(crate) fn random_label() -> String {
    let mut raw = [0u8; 8];
    getrandom::fill(&mut raw).expect("operating system RNG is unavailable");
    data_encoding::BASE32_NOPAD
        .encode(&raw)
        .to_ascii_lowercase()
}

/// TXT properties for an announcement.
pub(crate) fn txt_properties(announcement: &Announcement) -> Vec<(&'static str, String)> {
    let mut props = vec![("v", announcement.proto.to_string())];
    match &announcement.identity {
        AdIdentity::Public { id, name, kind } => {
            props.push(("id", id.to_string()));
            props.push(("n", name.clone()));
            props.push(("k", kind.as_str().to_string()));
        }
        AdIdentity::Private { beacon } => {
            props.push((
                "b",
                data_encoding::BASE32_NOPAD
                    .encode(beacon)
                    .to_ascii_lowercase(),
            ));
        }
        AdIdentity::Anonymous => {}
    }
    if announcement.pairing {
        props.push(("p", "1".to_string()));
    }
    props
}

/// Interpret the TXT properties of a resolved service.
pub(crate) fn parse_identity(get: impl Fn(&str) -> Option<String>) -> (AdIdentity, bool, u16) {
    let proto = get("v").and_then(|v| v.parse().ok()).unwrap_or(0);
    let pairing = get("p").as_deref() == Some("1");
    let identity = if let Some(id) = get("id").and_then(|id| id.parse::<DeviceId>().ok()) {
        AdIdentity::Public {
            id,
            name: get("n").unwrap_or_default(),
            kind: get("k").map_or(DeviceKind::Unknown, |k| DeviceKind::parse(&k)),
        }
    } else if let Some(beacon) = get("b").and_then(|b| {
        data_encoding::BASE32_NOPAD
            .decode(b.to_ascii_uppercase().as_bytes())
            .ok()
    }) {
        AdIdentity::Private { beacon }
    } else {
        AdIdentity::Anonymous
    };
    (identity, pairing, proto)
}

fn sighting_from(service: &ResolvedService) -> Option<Sighting> {
    let (identity, pairing, proto) = parse_identity(|key| {
        service
            .txt_properties
            .get_property_val_str(key)
            .map(str::to_string)
    });
    if proto == 0 {
        return None;
    }
    let addrs: Vec<PeerAddr> = service
        .addresses
        .iter()
        .filter_map(|address| socket_addr(address, service.port))
        .map(PeerAddr::Quic)
        .collect();
    if addrs.is_empty() {
        return None;
    }
    Some(Sighting {
        key: format!("{KEY_PREFIX}{}", service.fullname),
        identity,
        pairing,
        proto,
        addrs,
    })
}

/// A resolved address as a dialable socket address: IPv6 link-local ones
/// keep the interface they were seen on.
fn socket_addr(address: &ScopedIp, port: u16) -> Option<SocketAddr> {
    match address {
        ScopedIp::V4(v4) => Some(SocketAddr::new(IpAddr::V4(*v4.addr()), port)),
        ScopedIp::V6(v6) => {
            let ip = *v6.addr();
            let scope = if ip.is_unicast_link_local() {
                v6.scope_id().index
            } else {
                0
            };
            Some(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope)))
        }
        _ => None,
    }
}

fn put_name(out: &mut Vec<u8>, name: &str) {
    for label in name.trim_end_matches('.').split('.') {
        let label = &label.as_bytes()[..label.len().min(63)];
        out.push(label.len() as u8);
        out.extend_from_slice(label);
    }
    out.push(0);
}

const TYPE_A: u16 = 1;
const TYPE_PTR: u16 = 12;
const TYPE_TXT: u16 = 16;
const TYPE_SRV: u16 = 33;
const CLASS_IN: u16 = 1;
const CACHE_FLUSH: u16 = 0x8000;

fn put_record(out: &mut Vec<u8>, name: &str, kind: u16, class: u16, ttl: u32, data: &[u8]) {
    put_name(out, name);
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(&class.to_be_bytes());
    out.extend_from_slice(&ttl.to_be_bytes());
    out.extend_from_slice(&(data.len() as u16).to_be_bytes());
    out.extend_from_slice(data);
}

/// mDNS response header: ID 0, authoritative answer, `answers` records.
fn response_header(answers: u16) -> Vec<u8> {
    let mut out = vec![0, 0, 0x84, 0, 0, 0];
    out.extend_from_slice(&answers.to_be_bytes());
    out.extend_from_slice(&[0; 4]);
    out
}

/// The records of `record` as one mDNS response, with `address` as the
/// address of its host.
fn presence_packet(record: &OwnRecord, address: Ipv4Addr) -> Vec<u8> {
    let mut out = response_header(4);
    let mut target = Vec::new();
    put_name(&mut target, &record.fullname);
    put_record(
        &mut out,
        SERVICE_TYPE,
        TYPE_PTR,
        CLASS_IN,
        OTHER_TTL,
        &target,
    );

    let mut srv = vec![0, 0, 0, 0];
    srv.extend_from_slice(&record.port.to_be_bytes());
    put_name(&mut srv, &record.host);
    let unique = CLASS_IN | CACHE_FLUSH;
    put_record(&mut out, &record.fullname, TYPE_SRV, unique, HOST_TTL, &srv);

    let mut txt = Vec::new();
    for (key, value) in &record.txt {
        let entry = format!("{key}={value}");
        let entry = &entry.as_bytes()[..entry.len().min(255)];
        txt.push(entry.len() as u8);
        txt.extend_from_slice(entry);
    }
    if txt.is_empty() {
        txt.push(0);
    }
    put_record(
        &mut out,
        &record.fullname,
        TYPE_TXT,
        unique,
        OTHER_TTL,
        &txt,
    );
    put_record(
        &mut out,
        &record.host,
        TYPE_A,
        unique,
        HOST_TTL,
        &address.octets(),
    );
    out
}

/// Withdrawal of the instance `fullname`.
fn goodbye_packet(fullname: &str) -> Vec<u8> {
    let mut out = response_header(1);
    let mut target = Vec::new();
    put_name(&mut target, fullname);
    put_record(&mut out, SERVICE_TYPE, TYPE_PTR, CLASS_IN, 0, &target);
    out
}

/// Send a packet built for our address towards `peer` straight to its mDNS
/// port. Failures only cost the shortcut, so they are just logged.
fn send_unicast(peer: Ipv4Addr, build: impl FnOnce(Ipv4Addr) -> Vec<u8>) {
    let send = || -> std::io::Result<()> {
        let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        // Connecting picks the local address to announce.
        socket.connect((peer, MDNS_PORT))?;
        let IpAddr::V4(local) = socket.local_addr()?.ip() else {
            return Ok(());
        };
        let packet = build(local);
        let to_mdns = socket.send(&packet);
        // Connect again rather than `send_to`: macOS refuses `send_to` on a
        // connected socket (EISCONN).
        let to_presence = socket
            .connect((peer, PRESENCE_PORT))
            .and_then(|()| socket.send(&packet));
        to_mdns.and(to_presence).map(drop)
    };
    if let Err(err) = send() {
        debug!("cannot send unicast mDNS to {peer}: {err}");
    }
}

fn all_peers(state: &State) -> HashSet<Ipv4Addr> {
    state
        .peers
        .values()
        .flatten()
        .copied()
        .chain(state.direct.values().map(|(_, ip)| *ip))
        .collect()
}

/// Repeat our current records to `only`, or to every resolved instance.
fn send_presence(state: &Mutex<State>, only: Option<&[Ipv4Addr]>) {
    let (record, peers) = match state.lock() {
        Ok(state) => {
            let Some(record) = state.record.clone() else {
                return;
            };
            let peers = match only {
                Some(only) => only.iter().copied().collect(),
                None => all_peers(&state),
            };
            (record, peers)
        }
        Err(_) => return,
    };
    for peer in peers {
        send_unicast(peer, |local| presence_packet(&record, local));
    }
}

fn send_goodbye(state: &Mutex<State>, fullname: &str) {
    let Ok(peers) = state.lock().map(|state| all_peers(&state)) else {
        return;
    };
    for peer in peers {
        send_unicast(peer, |_| goodbye_packet(fullname));
    }
}

fn local_ipv4() -> Vec<Ipv4Addr> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interface| match interface.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
            _ => None,
        })
        .collect()
}

/// A socket that hears mDNS multicast next to the one of the mDNS daemon.
fn query_listener() -> std::io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(unix)]
    socket.set_reuse_port(true)?;
    socket.set_nonblocking(true)?;
    // Unicast to the mDNS port belongs to the daemon. Bound to the group
    // address this socket cannot receive any; Windows does not allow that
    // bind, but hands unicast to the socket bound first, the daemon's.
    let bind_to = if cfg!(unix) {
        MDNS_GROUP
    } else {
        Ipv4Addr::UNSPECIFIED
    };
    socket.bind(&SocketAddr::from((bind_to, MDNS_PORT)).into())?;
    tokio::net::UdpSocket::from_std(socket.into())
}

/// Whether `packet` is an mDNS query that names the FreeDrop service.
fn asks_for_freedrop(packet: &[u8]) -> bool {
    let mut needle = Vec::new();
    put_name(&mut needle, SERVICE_TYPE);
    let is_query = packet.len() > 12 && packet[2] & 0x80 == 0;
    is_query
        && packet[12..]
            .windows(needle.len())
            .any(|window| window.eq_ignore_ascii_case(&needle))
}

/// Answer multicast queries for the FreeDrop service by unicast.
async fn answer_queries(socket: tokio::net::UdpSocket, state: Arc<Mutex<State>>) {
    let mut joined: HashSet<Ipv4Addr> = HashSet::new();
    let mut answered: HashMap<Ipv4Addr, Instant> = HashMap::new();
    let mut rejoin = tokio::time::interval(PRESENCE_INTERVAL);
    let mut buf = [0u8; 2048];
    loop {
        tokio::select! {
            _ = rejoin.tick() => {
                if state.lock().map_or(true, |state| state.closed) {
                    break;
                }
                // Interfaces come and go; membership is per interface.
                let now = local_ipv4();
                joined.retain(|ip| now.contains(ip));
                for ip in now {
                    if !joined.contains(&ip) && socket.join_multicast_v4(MDNS_GROUP, ip).is_ok() {
                        joined.insert(ip);
                    }
                }
                answered.retain(|_, at| at.elapsed() < QUERY_REPLY_GAP);
            }
            received = socket.recv_from(&mut buf) => {
                let Ok((len, SocketAddr::V4(from))) = received else {
                    continue;
                };
                let from = *from.ip();
                if !asks_for_freedrop(&buf[..len]) || joined.contains(&from) {
                    continue;
                }
                if answered.get(&from).is_some_and(|at| at.elapsed() < QUERY_REPLY_GAP) {
                    continue;
                }
                answered.insert(from, Instant::now());
                send_presence(&state, Some(&[from]));
            }
        }
    }
}

/// A presence or goodbye packet as [`presence_packet`] and
/// [`goodbye_packet`] write them.
#[derive(Debug, PartialEq, Eq)]
struct Presence {
    fullname: String,
    /// `None` for a goodbye.
    record: Option<(u16, HashMap<String, String>)>,
}

/// Read a domain name at `at`, following compression pointers.
fn read_name(packet: &[u8], mut at: usize) -> Option<(String, usize)> {
    let mut labels = Vec::new();
    let mut end = None;
    for _ in 0..32 {
        let len = *packet.get(at)? as usize;
        if len == 0 {
            let mut name = labels.join(".");
            name.push('.');
            return Some((name, end.unwrap_or(at + 1)));
        }
        if len & 0xc0 == 0xc0 {
            let pointer = ((len & 0x3f) << 8) | *packet.get(at + 1)? as usize;
            end.get_or_insert(at + 2);
            at = pointer;
            continue;
        }
        let label = packet.get(at + 1..at + 1 + len)?;
        labels.push(String::from_utf8_lossy(label).into_owned());
        at += 1 + len;
    }
    None
}

fn parse_presence(packet: &[u8]) -> Option<Presence> {
    let header = packet.get(..12)?;
    if header[2] & 0x80 == 0 {
        return None; // a query
    }
    let count = |i: usize| u16::from_be_bytes([header[i], header[i + 1]]) as usize;
    let (questions, records) = (count(4), count(6) + count(8) + count(10));
    let mut at = 12;
    for _ in 0..questions {
        at = read_name(packet, at)?.1 + 4;
    }
    let mut fullname = None;
    let mut goodbye = false;
    let mut port = None;
    let mut txt = HashMap::new();
    for _ in 0..records {
        let (name, next) = read_name(packet, at)?;
        let fixed = packet.get(next..next + 10)?;
        let kind = u16::from_be_bytes([fixed[0], fixed[1]]);
        let ttl = u32::from_be_bytes([fixed[4], fixed[5], fixed[6], fixed[7]]);
        let len = u16::from_be_bytes([fixed[8], fixed[9]]) as usize;
        let data_at = next + 10;
        let data = packet.get(data_at..data_at + len)?;
        match kind {
            TYPE_PTR if name.eq_ignore_ascii_case(SERVICE_TYPE) => {
                fullname = Some(read_name(packet, data_at)?.0);
                goodbye = ttl == 0;
            }
            TYPE_SRV if data.len() >= 7 => port = Some(u16::from_be_bytes([data[4], data[5]])),
            TYPE_TXT => {
                let mut rest = data;
                while let Some((&len, tail)) = rest.split_first() {
                    let entry = tail.get(..len as usize)?;
                    let entry = String::from_utf8_lossy(entry);
                    if let Some((key, value)) = entry.split_once('=') {
                        txt.insert(key.to_ascii_lowercase(), value.to_string());
                    }
                    rest = &tail[len as usize..];
                }
            }
            _ => {}
        }
        at = data_at + len;
    }
    let fullname = fullname?;
    let suffix = format!(".{SERVICE_TYPE}");
    if !fullname.to_ascii_lowercase().ends_with(&suffix) {
        return None;
    }
    let record = if goodbye { None } else { Some((port?, txt)) };
    Some(Presence { fullname, record })
}

/// Whether `ip` is on one of our IPv4 networks (or is ourselves): presence
/// packets, like mDNS, only count from the local link.
fn on_local_network(ip: Ipv4Addr) -> bool {
    ip.is_loopback()
        || if_addrs::get_if_addrs()
            .unwrap_or_default()
            .into_iter()
            .any(|interface| match interface.addr {
                if_addrs::IfAddr::V4(v4) => {
                    let mask = u32::from(v4.netmask);
                    u32::from(v4.ip) & mask == u32::from(ip) & mask
                }
                _ => false,
            })
}

/// Take in a packet that arrived on [`PRESENCE_PORT`] from `from`; returns
/// what to report, if anything. Instances the mDNS responder already
/// resolved are left to it.
fn take_presence(state: &Mutex<State>, packet: &[u8], from: Ipv4Addr) -> Option<DiscoveryEvent> {
    let presence = parse_presence(packet)?;
    let mut state = state.lock().ok()?;
    if state.closed || state.own.contains(&presence.fullname.to_lowercase()) {
        return None;
    }
    let fullname = presence.fullname;
    let key = format!("{KEY_PREFIX}{fullname}");
    let Some((port, txt)) = presence.record else {
        let known = state.direct.remove(&fullname).is_some();
        return (known && !state.seen.contains(&fullname)).then_some(DiscoveryEvent::Lost(key));
    };
    let (identity, pairing, proto) = parse_identity(|name| txt.get(name).cloned());
    if proto == 0 || port == 0 {
        return None;
    }
    let previous = state
        .direct
        .insert(fullname.clone(), (Instant::now(), from));
    if state.seen.contains(&fullname) || previous.is_some_and(|(_, ip)| ip == from) {
        // Nothing new to report. (A changed announcement comes under a new
        // instance name.)
        return None;
    }
    Some(DiscoveryEvent::Found(Sighting {
        key,
        identity,
        pairing,
        proto,
        addrs: vec![PeerAddr::Quic(SocketAddr::new(IpAddr::V4(from), port))],
    }))
}

/// Direct sightings not repeated within [`HOST_TTL`]; they are forgotten.
fn expire_direct(state: &Mutex<State>) -> Vec<DiscoveryEvent> {
    let Ok(mut state) = state.lock() else {
        return Vec::new();
    };
    let ttl = Duration::from_secs(HOST_TTL.into());
    let stale: Vec<String> = state
        .direct
        .iter()
        .filter(|(_, (at, _))| at.elapsed() > ttl)
        .map(|(fullname, _)| fullname.clone())
        .collect();
    stale
        .into_iter()
        .filter_map(|fullname| {
            state.direct.remove(&fullname);
            (!state.seen.contains(&fullname))
                .then(|| DiscoveryEvent::Lost(format!("{KEY_PREFIX}{fullname}")))
        })
        .collect()
}

/// Read presence packets sent to [`PRESENCE_PORT`].
async fn listen_presence(
    socket: tokio::net::UdpSocket,
    state: Arc<Mutex<State>>,
    events: mpsc::Sender<DiscoveryEvent>,
) {
    let mut ticker = tokio::time::interval(PRESENCE_INTERVAL);
    let mut buf = [0u8; 2048];
    loop {
        let mut out = Vec::new();
        tokio::select! {
            _ = ticker.tick() => {
                if state.lock().map_or(true, |state| state.closed) {
                    break;
                }
                out = expire_direct(&state);
            }
            received = socket.recv_from(&mut buf) => {
                let Ok((len, SocketAddr::V4(from))) = received else {
                    continue;
                };
                let from = *from.ip();
                if !on_local_network(from) {
                    continue;
                }
                if let Some(event) = take_presence(&state, &buf[..len], from) {
                    if matches!(event, DiscoveryEvent::Found(_)) {
                        // It may not hear us any other way either.
                        send_presence(&state, Some(&[from]));
                    }
                    out.push(event);
                }
            }
        }
        for event in out {
            if events.send(event).await.is_err() {
                return;
            }
        }
    }
}

#[async_trait]
impl Discovery for MdnsDiscovery {
    fn name(&self) -> &'static str {
        "mdns"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        let presence_events = events.clone();
        let receiver = self.daemon.browse(SERVICE_TYPE).map_err(discovery_error)?;
        let state = self.state.clone();
        let daemon = self.daemon.clone();
        tokio::spawn(async move {
            while let Ok(event) = receiver.recv_async().await {
                let event = match event {
                    ServiceEvent::ServiceResolved(service) => {
                        let own = state.lock().is_ok_and(|state| {
                            state.own.contains(&service.fullname.to_lowercase())
                        });
                        if own {
                            continue;
                        }
                        match sighting_from(&service) {
                            Some(sighting) => {
                                let addrs: Vec<Ipv4Addr> = service
                                    .addresses
                                    .iter()
                                    .filter_map(|address| match address {
                                        ScopedIp::V4(v4) => Some(*v4.addr()),
                                        _ => None,
                                    })
                                    .collect();
                                let news = state.lock().is_ok_and(|mut state| {
                                    state.seen.insert(service.fullname.clone());
                                    state.peers.insert(service.fullname.clone(), addrs.clone())
                                        != Some(addrs.clone())
                                });
                                if news {
                                    send_presence(&state, Some(&addrs));
                                    let info =
                                        state.lock().ok().and_then(|state| state.info.clone());
                                    if let Some(info) = info {
                                        // Registering again only repeats the announcement.
                                        let _ = daemon.register(info);
                                    }
                                }
                                DiscoveryEvent::Found(sighting)
                            }
                            None => continue,
                        }
                    }
                    ServiceEvent::ServiceRemoved(_, fullname) => {
                        let still_direct = state.lock().is_ok_and(|mut state| {
                            state.seen.remove(&fullname);
                            state.peers.remove(&fullname);
                            state.direct.contains_key(&fullname)
                        });
                        if still_direct {
                            // Still heard on the presence port; that path
                            // reports it gone when it falls silent.
                            continue;
                        }
                        DiscoveryEvent::Lost(format!("{KEY_PREFIX}{fullname}"))
                    }
                    _ => continue,
                };
                if events.send(event).await.is_err() {
                    break;
                }
            }
            debug!("mDNS browse loop ended");
        });
        let state = self.state.clone();
        let daemon = self.daemon.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PRESENCE_INTERVAL);
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let info = match state.lock() {
                    Ok(state) if !state.closed => state.info.clone(),
                    _ => break,
                };
                send_presence(&state, None);
                // A device that cannot hear multicast never answers a query,
                // so someone who starts later only learns about it from an
                // announcement it sends unasked. Repeat ours.
                if let Some(info) = info {
                    let _ = daemon.register(info);
                }
            }
        });
        match query_listener() {
            Ok(socket) => {
                tokio::spawn(answer_queries(socket, self.state.clone()));
            }
            Err(err) => {
                warn!("cannot listen for mDNS queries, one-way networks stay one-way: {err}")
            }
        }
        match tokio::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, PRESENCE_PORT)).await {
            Ok(socket) => {
                tokio::spawn(listen_presence(socket, self.state.clone(), presence_events));
            }
            // Typically a second instance on the same machine.
            Err(err) => debug!("cannot listen on the presence port {PRESENCE_PORT}: {err}"),
        }
        Ok(())
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let previous = {
            let mut state = self.state.lock().map_err(discovery_error)?;
            if state.last == announcement {
                return Ok(());
            }
            state.last = announcement.clone();
            state.record = None;
            state.info = None;
            state.registered.take()
        };

        if let Some(announcement) = &announcement {
            let port = announcement
                .endpoints
                .iter()
                .find_map(|endpoint| match endpoint {
                    PeerAddr::Quic(addr) => Some(addr.port()),
                    _ => None,
                })
                .ok_or_else(|| Error::Discovery("no endpoint that mDNS can announce".into()))?;
            let instance = random_label();
            let host = format!("fd-{instance}.local.");
            let props = txt_properties(announcement);
            let info = ServiceInfo::new(SERVICE_TYPE, &instance, &host, (), port, &props[..])
                .map_err(discovery_error)?
                .enable_addr_auto();
            let fullname = info.get_fullname().to_string();
            {
                let mut state = self.state.lock().map_err(discovery_error)?;
                state.own.insert(fullname.to_lowercase());
                state.registered = Some(fullname.clone());
                state.record = Some(OwnRecord {
                    fullname,
                    host,
                    port,
                    txt: props
                        .iter()
                        .map(|(key, value)| (key.to_string(), value.clone()))
                        .collect(),
                });
                state.info = Some(info.clone());
            }
            self.daemon.register(info).map_err(discovery_error)?;
            send_presence(&self.state, None);
        }

        // Withdraw the old instance after the new one is out, so observers
        // never see the device vanish in between.
        if let Some(previous) = previous {
            send_goodbye(&self.state, &previous);
            if let Err(err) = self.daemon.unregister(&previous) {
                warn!("cannot withdraw mDNS announcement: {err}");
            }
        }
        Ok(())
    }

    async fn suspect(&self, key: &str) {
        if let Some(fullname) = key.strip_prefix(KEY_PREFIX) {
            // A direct sighting is only as good as its last packet: forget
            // it, the next presence brings it back if it is still there.
            if let Ok(mut state) = self.state.lock() {
                state.direct.remove(fullname);
            }
            // Re-queries the instance and reports it removed if nobody answers.
            let _ = self
                .daemon
                .verify(fullname.to_string(), Duration::from_secs(3));
        }
    }

    async fn refresh(&self) {
        // Announce under a fresh instance: the registration triggers a new
        // round of announcements on whatever interfaces exist now.
        let (last, seen) = match self.state.lock() {
            Ok(mut state) => (state.last.take(), state.seen.clone()),
            Err(_) => return,
        };
        if let Some(announcement) = last
            && let Err(err) = self.announce(Some(announcement)).await
        {
            warn!("cannot renew the mDNS announcement: {err}");
        }
        // Devices seen on the previous network would otherwise linger until
        // their records expire.
        for fullname in seen {
            let _ = self.daemon.verify(fullname, Duration::from_secs(3));
        }
    }

    async fn shutdown(&self) {
        let registered = self.state.lock().ok().and_then(|mut state| {
            state.last = None;
            state.record = None;
            state.info = None;
            state.closed = true;
            state.registered.take()
        });
        if let Some(fullname) = &registered {
            send_goodbye(&self.state, fullname);
        }
        if let Some(fullname) = registered
            && let Ok(done) = self.daemon.unregister(&fullname)
        {
            // Give the goodbye packet a moment to leave.
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
        if self.hub.is_none()
            && let Ok(done) = self.daemon.shutdown()
        {
            let _ = tokio::time::timeout(Duration::from_millis(500), done.recv_async()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    fn roundtrip(announcement: &Announcement) -> (AdIdentity, bool, u16) {
        let props: HashMap<String, String> = txt_properties(announcement)
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect();
        parse_identity(|key| props.get(key).cloned())
    }

    fn announcement(identity: AdIdentity, pairing: bool) -> Announcement {
        Announcement {
            identity,
            pairing,
            proto: 1,
            endpoints: vec![],
        }
    }

    #[test]
    fn public_announcement_roundtrips() {
        let identity = AdIdentity::Public {
            id: DeviceId::from_public_key(&[3; 32]),
            name: "Wohnzimmer 客厅".into(),
            kind: DeviceKind::Android,
        };
        let (parsed, pairing, proto) = roundtrip(&announcement(identity.clone(), false));
        assert_eq!(parsed, identity);
        assert!(!pairing);
        assert_eq!(proto, 1);
    }

    #[test]
    fn private_announcement_reveals_no_identity() {
        let beacon = vec![7u8; 24];
        let ad = announcement(
            AdIdentity::Private {
                beacon: beacon.clone(),
            },
            true,
        );
        let keys: Vec<&str> = txt_properties(&ad).iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["v", "b", "p"]);
        let (parsed, pairing, _) = roundtrip(&ad);
        assert_eq!(parsed, AdIdentity::Private { beacon });
        assert!(pairing);
    }

    #[test]
    fn anonymous_pairing_announcement() {
        let ad = announcement(AdIdentity::Anonymous, true);
        let keys: Vec<&str> = txt_properties(&ad).iter().map(|(key, _)| *key).collect();
        assert_eq!(keys, ["v", "p"]);
        assert_eq!(roundtrip(&ad), (AdIdentity::Anonymous, true, 1));
    }

    fn own_record() -> OwnRecord {
        OwnRecord {
            fullname: "abcdefgh._freedrop._udp.local.".into(),
            host: "fd-abcdefgh.local.".into(),
            port: 41234,
            txt: vec![("v".into(), "1".into()), ("b".into(), "aaaa".into())],
        }
    }

    #[test]
    fn presence_packets_parse_back() {
        let record = own_record();
        let parsed = parse_presence(&presence_packet(&record, Ipv4Addr::new(10, 0, 0, 5))).unwrap();
        assert_eq!(parsed.fullname, record.fullname);
        let (port, txt) = parsed.record.unwrap();
        assert_eq!(port, 41234);
        assert_eq!(txt.get("v").map(String::as_str), Some("1"));
        assert_eq!(txt.get("b").map(String::as_str), Some("aaaa"));

        let goodbye = parse_presence(&goodbye_packet(&record.fullname)).unwrap();
        assert_eq!(goodbye.fullname, record.fullname);
        assert!(goodbye.record.is_none());
    }

    #[test]
    fn other_packets_are_not_presence() {
        let record = own_record();
        let packet = presence_packet(&record, Ipv4Addr::LOCALHOST);
        // Truncated anywhere: never a panic, never a presence.
        for len in 0..packet.len() {
            assert!(parse_presence(&packet[..len]).is_none(), "{len}");
        }
        // A query naming the same records.
        let mut query = packet.clone();
        query[2] = 0;
        assert!(parse_presence(&query).is_none());
        // Another service type.
        let other = OwnRecord {
            fullname: "x._other._udp.local.".into(),
            ..own_record()
        };
        assert!(parse_presence(&presence_packet(&other, Ipv4Addr::LOCALHOST)).is_none());
    }

    #[test]
    fn compressed_names_are_read() {
        // "a.b." then a pointer to "b." at offset 2.
        let packet = [1, b'a', 1, b'b', 0, 0xc0, 2];
        assert_eq!(read_name(&packet, 0), Some(("a.b.".into(), 5)));
        assert_eq!(read_name(&packet, 5), Some(("b.".into(), 7)));
        // A pointer loop ends.
        assert_eq!(read_name(&[0xc0, 0], 0), None);
    }

    #[test]
    fn direct_sightings_come_and_go() {
        let state = Mutex::new(State::default());
        let record = own_record();
        let from = Ipv4Addr::new(10, 0, 0, 93);
        let packet = presence_packet(&record, from);
        let key = format!("{KEY_PREFIX}{}", record.fullname);

        let Some(DiscoveryEvent::Found(sighting)) = take_presence(&state, &packet, from) else {
            panic!("not found");
        };
        assert_eq!(sighting.key, key);
        assert_eq!(
            sighting.addrs,
            [PeerAddr::Quic("10.0.0.93:41234".parse().unwrap())]
        );
        assert!(all_peers(&state.lock().unwrap()).contains(&from));
        // Repeats are quiet.
        assert!(take_presence(&state, &packet, from).is_none());

        // Expiry.
        state
            .lock()
            .unwrap()
            .direct
            .get_mut(&record.fullname)
            .unwrap()
            .0 = Instant::now() - Duration::from_secs(HOST_TTL as u64 + 1);
        let lost = expire_direct(&state);
        assert!(matches!(&lost[..], [DiscoveryEvent::Lost(k)] if *k == key));
        assert!(!all_peers(&state.lock().unwrap()).contains(&from));

        // Goodbye.
        assert!(take_presence(&state, &packet, from).is_some());
        let lost = take_presence(&state, &goodbye_packet(&record.fullname), from);
        assert!(matches!(lost, Some(DiscoveryEvent::Lost(k)) if k == key));
        assert!(take_presence(&state, &goodbye_packet(&record.fullname), from).is_none());
    }

    #[test]
    fn direct_sightings_leave_resolved_and_own_instances_alone() {
        let state = Mutex::new(State::default());
        let record = own_record();
        let from = Ipv4Addr::new(10, 0, 0, 93);
        let packet = presence_packet(&record, from);

        state
            .lock()
            .unwrap()
            .own
            .insert(record.fullname.to_lowercase());
        assert!(take_presence(&state, &packet, from).is_none());

        let state = Mutex::new(State::default());
        state.lock().unwrap().seen.insert(record.fullname.clone());
        assert!(take_presence(&state, &packet, from).is_none());
        state
            .lock()
            .unwrap()
            .direct
            .get_mut(&record.fullname)
            .unwrap()
            .0 = Instant::now() - Duration::from_secs(HOST_TTL as u64 + 1);
        assert!(expire_direct(&state).is_empty());
    }

    #[test]
    fn garbage_txt_is_tolerated() {
        let props: HashMap<&str, &str> = HashMap::from([
            ("v", "1"),
            ("id", "not an id"),
            ("b", "!!!"),
            ("k", "fridge"),
        ]);
        let (identity, pairing, proto) =
            parse_identity(|key| props.get(key).map(|v| v.to_string()));
        assert_eq!(identity, AdIdentity::Anonymous);
        assert!(!pairing);
        assert_eq!(proto, 1);
    }
}
