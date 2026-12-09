//! DNS-SD through the system's mDNS responder (`dns_sd.h`), for Apple
//! platforms.
//!
//! [`crate::mdns`] speaks mDNS itself, over its own multicast sockets. iOS
//! and iPadOS do not let an application do that without a special
//! entitlement from Apple (`com.apple.developer.networking.multicast`);
//! what every application may use is the system's DNS-SD service, which
//! only needs the "Local Network" permission and the service type listed
//! under `NSBonjourServices` in `Info.plist`. This backend announces and
//! browses exactly the records [`crate::mdns`] does (same service type, same
//! TXT keys, same random instance and host names), so both kinds of devices
//! see each other.
//!
//! How it is built:
//!
//! * Every DNS-SD request delivers its callbacks on one private serial
//!   dispatch queue (`DNSServiceSetDispatchQueue`), and this module makes
//!   every DNS-SD call on that queue, too. Nothing here polls sockets.
//! * The announcement is one shared connection holding an A / AAAA record
//!   for every local address under a random host name, plus the service
//!   registered on that host. Deallocating the connection withdraws all of
//!   it (the responder sends the goodbye packets).
//! * Browsing reports instance names; each one is resolved (host, port, TXT)
//!   once and its host's addresses are then followed with
//!   `DNSServiceGetAddrInfo` for as long as the instance is there.
//!
//! What it does not do: the unicast presence of [`crate::mdns`] for
//! networks that pass multicast in one direction only. The system responder
//! has its own ways of coping, and FreeDrop's presence packets would need
//! the multicast entitlement to be answered anyway.
//!
//! Compiled on macOS, too, where the desktop app keeps using
//! [`crate::mdns`]; there its tests run against the real responder.

// The DNS-SD callbacks have the argument lists `dns_sd.h` gives them.
#![allow(clippy::too_many_arguments)]

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, CString, c_char, c_void};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use async_trait::async_trait;
use dispatch2::{DispatchQueue, DispatchRetained};
use freedrop_core::backend::{
    AdIdentity, Announcement, Discovery, DiscoveryEvent, PeerAddr, Sighting,
};
use freedrop_core::{Error, Result};
use tokio::sync::mpsc;
use tracing::{debug, warn};

use crate::mdns::{parse_identity, random_label, txt_properties};

/// Service type as DNS-SD calls take it (without the domain).
const REG_TYPE: &CStr = c"_freedrop._udp";
const DOMAIN: &CStr = c"local.";
const KEY_PREFIX: &str = "mdns:";
const HOST_TTL: u32 = 120;

// ---------------------------------------------------------------- dns_sd.h

type ServiceRef = *mut c_void;
type RecordRef = *mut c_void;

const NO_ERROR: i32 = 0;
/// `kDNSServiceErr_NoSuchRecord`: an address query found nothing (yet).
const ERR_NO_SUCH_RECORD: i32 = -65554;
/// `kDNSServiceErr_PolicyDenied`: the user did not allow local network access.
const ERR_POLICY_DENIED: i32 = -65570;
const FLAG_MORE_COMING: u32 = 0x1;
const FLAG_ADD: u32 = 0x2;
const FLAG_UNIQUE: u32 = 0x20;
const FLAG_SHARE_CONNECTION: u32 = 0x4000;
const PROTOCOL_IPV4: u32 = 0x01;
const PROTOCOL_IPV6: u32 = 0x02;
const RR_TYPE_A: u16 = 1;
const RR_TYPE_AAAA: u16 = 28;
const RR_CLASS_IN: u16 = 1;
const AF_INET: u8 = 2;
/// `AF_INET6` on Apple systems.
const AF_INET6: u8 = 30;

type RegisterReply = unsafe extern "C" fn(
    ServiceRef,
    u32,
    i32,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
);
type RegisterRecordReply = unsafe extern "C" fn(ServiceRef, RecordRef, u32, i32, *mut c_void);
type BrowseReply = unsafe extern "C" fn(
    ServiceRef,
    u32,
    u32,
    i32,
    *const c_char,
    *const c_char,
    *const c_char,
    *mut c_void,
);
type ResolveReply = unsafe extern "C" fn(
    ServiceRef,
    u32,
    u32,
    i32,
    *const c_char,
    *const c_char,
    u16,
    u16,
    *const u8,
    *mut c_void,
);
type AddrInfoReply =
    unsafe extern "C" fn(ServiceRef, u32, u32, i32, *const c_char, *const u8, u32, *mut c_void);

// The DNS-SD client lives in libSystem, which every program links.
unsafe extern "C" {
    fn DNSServiceCreateConnection(sd: *mut ServiceRef) -> i32;
    fn DNSServiceRegister(
        sd: *mut ServiceRef,
        flags: u32,
        interface: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        host: *const c_char,
        port_be: u16,
        txt_len: u16,
        txt: *const c_void,
        reply: Option<RegisterReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceRegisterRecord(
        sd: ServiceRef,
        record: *mut RecordRef,
        flags: u32,
        interface: u32,
        fullname: *const c_char,
        rrtype: u16,
        rrclass: u16,
        rdlen: u16,
        rdata: *const c_void,
        ttl: u32,
        reply: Option<RegisterRecordReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceBrowse(
        sd: *mut ServiceRef,
        flags: u32,
        interface: u32,
        regtype: *const c_char,
        domain: *const c_char,
        reply: Option<BrowseReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceResolve(
        sd: *mut ServiceRef,
        flags: u32,
        interface: u32,
        name: *const c_char,
        regtype: *const c_char,
        domain: *const c_char,
        reply: Option<ResolveReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceGetAddrInfo(
        sd: *mut ServiceRef,
        flags: u32,
        interface: u32,
        protocol: u32,
        hostname: *const c_char,
        reply: Option<AddrInfoReply>,
        context: *mut c_void,
    ) -> i32;
    fn DNSServiceSetDispatchQueue(sd: ServiceRef, queue: *const DispatchQueue) -> i32;
    fn DNSServiceRefDeallocate(sd: ServiceRef);
}

/// A live DNS-SD request. Only touched on the queue.
struct Request(ServiceRef);

// SAFETY: the pointer is only used on the dispatch queue (see the module
// documentation); the value merely travels with the state between threads.
unsafe impl Send for Request {}

impl Drop for Request {
    fn drop(&mut self) {
        // SAFETY: a request is created once, owned here, and released once,
        // always on the queue that delivers its callbacks.
        unsafe { DNSServiceRefDeallocate(self.0) };
    }
}

fn error_text(code: i32) -> String {
    match code {
        ERR_POLICY_DENIED => "local network access was not allowed".into(),
        -65563 => "the mDNS responder is not running".into(),
        other => format!("DNS-SD error {other}"),
    }
}

// ---------------------------------------------------------------- state

/// Context of the requests that belong to one browsed instance.
struct InstanceContext {
    shared: *const Shared,
    name: String,
}

// SAFETY: see `Request`; `shared` points at the `Shared` that owns this
// context and outlives every request using it.
unsafe impl Send for InstanceContext {}

/// An instance of another device, as far as it is known.
struct Instance {
    context: Box<InstanceContext>,
    /// Interfaces on which the browse reported it.
    interfaces: HashSet<u32>,
    resolve: Option<Request>,
    addr_info: Option<Request>,
    host: Option<String>,
    port: u16,
    identity: Option<(AdIdentity, bool, u16)>,
    addrs: Vec<SocketAddr>,
    reported: bool,
}

#[derive(Default)]
struct State {
    events: Option<mpsc::Sender<DiscoveryEvent>>,
    browse: Option<Request>,
    /// Connection holding our host records and service registration.
    registration: Option<Request>,
    /// Instance names we registered (lower case), to skip them when browsing.
    own: HashSet<String>,
    last: Option<Announcement>,
    instances: HashMap<String, Instance>,
    closed: bool,
    /// Announcing is paused ([`set_suspended`]); `last` is kept for later.
    suspended: bool,
}

/// Every discovery created, for [`set_suspended`].
static ALL: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// Withdraw (`true`) or restore (`false`) the announcements of every DNS-SD
/// discovery in this process, browsing goes on. For iOS, which suspends
/// an application soon after it leaves the screen: the system responder
/// would go on announcing it, and others would see a device that does not
/// answer. Restoring announces under fresh names, with the addresses of
/// the network the device is on by then.
pub fn set_suspended(suspended: bool) {
    let all: Vec<Arc<Shared>> = {
        let mut all = ALL.lock().unwrap_or_else(|p| p.into_inner());
        all.retain(|weak| weak.strong_count() > 0);
        all.iter().filter_map(Weak::upgrade).collect()
    };
    for shared in all {
        let queued = shared.clone();
        shared.queue.exec_async(move || {
            let shared = &*queued;
            let mut state = shared.lock();
            if state.closed || state.suspended == suspended {
                return;
            }
            state.suspended = suspended;
            let old = state.registration.take();
            let last = state.last.clone();
            drop(state);
            if !suspended && let Some(announcement) = last {
                match register(shared, &announcement) {
                    Ok((connection, name)) => {
                        let mut state = shared.lock();
                        state.own.insert(name.to_lowercase());
                        state.registration = Some(connection);
                    }
                    Err(err) => warn!("cannot announce again: {err}"),
                }
            }
            drop(old);
        });
    }
}

struct Shared {
    queue: DispatchRetained<DispatchQueue>,
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn context(&self) -> *mut c_void {
        std::ptr::from_ref(self).cast_mut().cast()
    }

    /// Attach a request just created to the queue, or report why not.
    fn attach(&self, code: i32, sd: ServiceRef, what: &str) -> Option<Request> {
        if code != NO_ERROR || sd.is_null() {
            warn!("DNS-SD {what} failed: {}", error_text(code));
            return None;
        }
        let request = Request(sd);
        // SAFETY: `sd` is a live request and the queue lives as long as `self`.
        let code = unsafe { DNSServiceSetDispatchQueue(sd, &*self.queue) };
        if code != NO_ERROR {
            warn!(
                "DNS-SD {what}: cannot use the dispatch queue: {}",
                error_text(code)
            );
            return None;
        }
        Some(request)
    }
}

/// Send events collected under the lock, after it was released.
fn deliver(events: Option<mpsc::Sender<DiscoveryEvent>>, out: Vec<DiscoveryEvent>) {
    let Some(events) = events else { return };
    for event in out {
        // The dispatch queue is not a thread of the async runtime.
        if events.blocking_send(event).is_err() {
            break;
        }
    }
}

fn key_of(name: &str) -> String {
    format!("{KEY_PREFIX}{name}._freedrop._udp.local.")
}

fn sighting(instance: &Instance) -> Option<Sighting> {
    let (identity, pairing, proto) = instance.identity.clone()?;
    if instance.addrs.is_empty() {
        return None;
    }
    Some(Sighting {
        key: key_of(&instance.context.name),
        identity,
        pairing,
        proto,
        addrs: instance.addrs.iter().copied().map(PeerAddr::Quic).collect(),
    })
}

/// TXT record data: each `key=value` as a length-prefixed string.
fn encode_txt(props: &[(&str, String)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (key, value) in props {
        let mut entry = format!("{key}={value}").into_bytes();
        entry.truncate(255);
        out.push(entry.len() as u8);
        out.extend_from_slice(&entry);
    }
    out
}

fn decode_txt(data: &[u8]) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let mut rest = data;
    while let Some((&len, tail)) = rest.split_first() {
        let len = usize::from(len).min(tail.len());
        let (entry, next) = tail.split_at(len);
        rest = next;
        let entry = String::from_utf8_lossy(entry);
        let (key, value) = entry.split_once('=').unwrap_or((&entry, ""));
        out.entry(key.to_ascii_lowercase())
            .or_insert_with(|| value.to_string());
    }
    out
}

/// A `sockaddr` from the responder as a dialable address with `port`.
///
/// # Safety
///
/// `address` must point at a `sockaddr_in` or `sockaddr_in6` (or be null).
unsafe fn socket_addr(address: *const u8, interface: u32, port: u16) -> Option<SocketAddr> {
    if address.is_null() {
        return None;
    }
    // SAFETY: the caller promises a socket address; its first two bytes
    // are the length and the family on Apple systems.
    let family = unsafe { *address.add(1) };
    match family {
        AF_INET => {
            let mut octets = [0u8; 4];
            // SAFETY: `sockaddr_in` keeps the address at offset 4.
            unsafe { std::ptr::copy_nonoverlapping(address.add(4), octets.as_mut_ptr(), 4) };
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(octets)), port))
        }
        AF_INET6 => {
            let mut octets = [0u8; 16];
            // SAFETY: `sockaddr_in6` keeps the address at offset 8.
            unsafe { std::ptr::copy_nonoverlapping(address.add(8), octets.as_mut_ptr(), 16) };
            let ip = Ipv6Addr::from(octets);
            let scope = if ip.is_unicast_link_local() {
                interface
            } else {
                0
            };
            Some(SocketAddr::V6(SocketAddrV6::new(ip, port, 0, scope)))
        }
        _ => None,
    }
}

/// # Safety
///
/// `text` must be null or a NUL-terminated string.
unsafe fn string(text: *const c_char) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: see above.
    Some(
        unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned(),
    )
}

// ---------------------------------------------------------------- callbacks

unsafe extern "C" fn on_registered(
    _sd: ServiceRef,
    _flags: u32,
    code: i32,
    name: *const c_char,
    _regtype: *const c_char,
    _domain: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: the context of a registration is its `Shared`.
    let shared = unsafe { &*(context as *const Shared) };
    if code != NO_ERROR {
        warn!("DNS-SD registration failed: {}", error_text(code));
        return;
    }
    // SAFETY: the responder passes a NUL-terminated name.
    if let Some(name) = unsafe { string(name) } {
        debug!("DNS-SD: registered {name}");
        // A name conflict may have renamed the instance.
        shared.lock().own.insert(name.to_lowercase());
    }
}

unsafe extern "C" fn on_record(
    _sd: ServiceRef,
    _record: RecordRef,
    _flags: u32,
    code: i32,
    _context: *mut c_void,
) {
    if code != NO_ERROR {
        warn!(
            "DNS-SD: an address record was refused: {}",
            error_text(code)
        );
    }
}

unsafe extern "C" fn on_browse(
    _sd: ServiceRef,
    flags: u32,
    interface: u32,
    code: i32,
    name: *const c_char,
    _regtype: *const c_char,
    _domain: *const c_char,
    context: *mut c_void,
) {
    // SAFETY: the context of the browse is its `Shared`.
    let shared = unsafe { &*(context as *const Shared) };
    if code != NO_ERROR {
        warn!("DNS-SD browse: {}", error_text(code));
        return;
    }
    // SAFETY: the responder passes a NUL-terminated name.
    let Some(name) = (unsafe { string(name) }) else {
        return;
    };
    let mut state = shared.lock();
    if state.closed || state.own.contains(&name.to_lowercase()) {
        return;
    }
    let mut out = Vec::new();
    if flags & FLAG_ADD != 0 {
        let instance = state
            .instances
            .entry(name.clone())
            .or_insert_with(|| Instance {
                context: Box::new(InstanceContext {
                    shared,
                    name: name.clone(),
                }),
                interfaces: HashSet::new(),
                resolve: None,
                addr_info: None,
                host: None,
                port: 0,
                identity: None,
                addrs: Vec::new(),
                reported: false,
            });
        instance.interfaces.insert(interface);
        if instance.resolve.is_none() && instance.identity.is_none() {
            instance.resolve = start_resolve(shared, &instance.context);
        }
    } else if let Some(instance) = state.instances.get_mut(&name) {
        instance.interfaces.remove(&interface);
        if instance.interfaces.is_empty()
            && let Some(instance) = state.instances.remove(&name)
            && instance.reported
        {
            out.push(DiscoveryEvent::Lost(key_of(&name)));
        }
    }
    let events = state.events.clone();
    drop(state);
    deliver(events, out);
}

fn start_resolve(shared: &Shared, context: &InstanceContext) -> Option<Request> {
    let name = CString::new(context.name.as_str()).ok()?;
    let mut sd: ServiceRef = std::ptr::null_mut();
    // SAFETY: all strings are NUL-terminated and outlive the call; the
    // context is boxed and lives as long as the instance, whose drop
    // releases this request first.
    let code = unsafe {
        DNSServiceResolve(
            &mut sd,
            0,
            0,
            name.as_ptr(),
            REG_TYPE.as_ptr(),
            DOMAIN.as_ptr(),
            Some(on_resolved),
            std::ptr::from_ref(context).cast_mut().cast(),
        )
    };
    shared.attach(code, sd, "resolve")
}

unsafe extern "C" fn on_resolved(
    _sd: ServiceRef,
    _flags: u32,
    _interface: u32,
    code: i32,
    _fullname: *const c_char,
    host: *const c_char,
    port_be: u16,
    txt_len: u16,
    txt: *const u8,
    context: *mut c_void,
) {
    // SAFETY: the context of a resolve is the instance's boxed context,
    // whose `shared` outlives it.
    let context = unsafe { &*(context as *const InstanceContext) };
    let shared = unsafe { &*context.shared };
    if code != NO_ERROR {
        warn!("DNS-SD resolve of {}: {}", context.name, error_text(code));
        return;
    }
    let txt = if txt.is_null() {
        &[][..]
    } else {
        // SAFETY: the responder passes `txt_len` bytes of TXT data.
        unsafe { std::slice::from_raw_parts(txt, usize::from(txt_len)) }
    };
    let props = decode_txt(txt);
    let identity = parse_identity(|key| props.get(key).cloned());
    // SAFETY: the responder passes a NUL-terminated host name.
    let host = unsafe { string(host) };

    let mut state = shared.lock();
    let events = state.events.clone();
    let Some(instance) = state.instances.get_mut(&context.name) else {
        return;
    };
    // Instances never change under the same name (a changed announcement
    // gets a new one), so one answer is all that is needed.
    instance.resolve = None;
    if identity.2 == 0 {
        debug!("DNS-SD: {} announces no protocol version", context.name);
        return;
    }
    instance.identity = Some(identity);
    let port = u16::from_be(port_be);
    if instance.host != host || instance.port != port || instance.addr_info.is_none() {
        instance.host = host.clone();
        instance.port = port;
        instance.addrs.clear();
        instance.addr_info = None;
        if let Some(host) = host.and_then(|host| CString::new(host).ok()) {
            let mut sd: ServiceRef = std::ptr::null_mut();
            // SAFETY: as in `start_resolve`.
            let code = unsafe {
                DNSServiceGetAddrInfo(
                    &mut sd,
                    0,
                    0,
                    PROTOCOL_IPV4 | PROTOCOL_IPV6,
                    host.as_ptr(),
                    Some(on_address),
                    std::ptr::from_ref(context).cast_mut().cast(),
                )
            };
            instance.addr_info = shared.attach(code, sd, "address lookup");
        }
    }
    let out: Vec<DiscoveryEvent> = sighting(instance)
        .map(|found| {
            instance.reported = true;
            DiscoveryEvent::Found(found)
        })
        .into_iter()
        .collect();
    drop(state);
    deliver(events, out);
}

unsafe extern "C" fn on_address(
    _sd: ServiceRef,
    flags: u32,
    interface: u32,
    code: i32,
    _host: *const c_char,
    address: *const u8,
    _ttl: u32,
    context: *mut c_void,
) {
    // SAFETY: as in `on_resolved`.
    let context = unsafe { &*(context as *const InstanceContext) };
    let shared = unsafe { &*context.shared };
    if code == ERR_NO_SUCH_RECORD {
        return;
    }
    if code != NO_ERROR {
        warn!(
            "DNS-SD address lookup for {}: {}",
            context.name,
            error_text(code)
        );
        return;
    }
    let mut state = shared.lock();
    let events = state.events.clone();
    let Some(instance) = state.instances.get_mut(&context.name) else {
        return;
    };
    // SAFETY: the responder passes a socket address.
    if let Some(addr) = unsafe { socket_addr(address, interface, instance.port) } {
        if flags & FLAG_ADD != 0 {
            if !instance.addrs.contains(&addr) {
                // IPv4 first: it is what every network routes.
                if addr.is_ipv4() {
                    instance.addrs.insert(0, addr);
                } else {
                    instance.addrs.push(addr);
                }
            }
        } else {
            instance.addrs.retain(|known| *known != addr);
        }
    }
    let mut out = Vec::new();
    if flags & FLAG_MORE_COMING == 0 {
        match sighting(instance) {
            Some(found) => {
                instance.reported = true;
                out.push(DiscoveryEvent::Found(found));
            }
            None if instance.reported && instance.addrs.is_empty() => {
                instance.reported = false;
                out.push(DiscoveryEvent::Lost(key_of(&context.name)));
            }
            None => {}
        }
    }
    drop(state);
    deliver(events, out);
}

// ---------------------------------------------------------------- registration

/// Register `announcement` under a fresh instance and host name. Runs on
/// the queue. Returns the connection that holds it and the instance name.
fn register(shared: &Shared, announcement: &Announcement) -> Result<(Request, String)> {
    let port = announcement
        .endpoints
        .iter()
        .find_map(|endpoint| match endpoint {
            PeerAddr::Quic(addr) => Some(addr.port()),
            _ => None,
        })
        .ok_or_else(|| Error::Discovery("no endpoint that DNS-SD can announce".into()))?;
    let instance = random_label();
    let host = format!("fd-{instance}.local.");
    let txt = encode_txt(&txt_properties(announcement));
    let txt_len = u16::try_from(txt.len())
        .map_err(|_| Error::Discovery("the TXT record is too long".into()))?;

    let mut conn: ServiceRef = std::ptr::null_mut();
    // SAFETY: plain out-parameter call.
    let code = unsafe { DNSServiceCreateConnection(&mut conn) };
    let connection = shared
        .attach(code, conn, "connection")
        .ok_or_else(|| Error::Discovery(error_text(code)))?;

    let host_c = CString::new(host.as_str()).map_err(|e| Error::Discovery(e.to_string()))?;
    let mut records = 0;
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        if interface.is_loopback() {
            continue;
        }
        let (rrtype, rdata): (u16, Vec<u8>) = match interface.ip() {
            IpAddr::V4(ip) => (RR_TYPE_A, ip.octets().to_vec()),
            IpAddr::V6(ip) => (RR_TYPE_AAAA, ip.octets().to_vec()),
        };
        let mut record: RecordRef = std::ptr::null_mut();
        // SAFETY: `connection` is live, the name and data outlive the call;
        // the record belongs to the connection and goes with it.
        let code = unsafe {
            DNSServiceRegisterRecord(
                connection.0,
                &mut record,
                FLAG_SHARE_CONNECTION | FLAG_UNIQUE,
                interface.index.unwrap_or(0),
                host_c.as_ptr(),
                rrtype,
                RR_CLASS_IN,
                rdata.len() as u16,
                rdata.as_ptr().cast(),
                HOST_TTL,
                Some(on_record),
                std::ptr::null_mut(),
            )
        };
        if code == NO_ERROR {
            records += 1;
        } else {
            debug!(
                "DNS-SD: no record for {} on {}: {}",
                interface.ip(),
                interface.name,
                error_text(code)
            );
        }
    }

    let name_c = CString::new(instance.as_str()).map_err(|e| Error::Discovery(e.to_string()))?;
    // A registration on the shared connection: `sd` starts out as the
    // connection and becomes a request that lives and dies with it.
    let mut sd = connection.0;
    // SAFETY: as above; the context is the `Shared` the connection lives in.
    let code = unsafe {
        DNSServiceRegister(
            &mut sd,
            FLAG_SHARE_CONNECTION,
            0,
            name_c.as_ptr(),
            REG_TYPE.as_ptr(),
            std::ptr::null(),
            // Without addresses of our own, the system's host name.
            if records > 0 {
                host_c.as_ptr()
            } else {
                std::ptr::null()
            },
            port.to_be(),
            txt_len,
            txt.as_ptr().cast(),
            Some(on_registered),
            shared.context(),
        )
    };
    if code != NO_ERROR {
        return Err(Error::Discovery(error_text(code)));
    }
    Ok((connection, instance))
}

// ---------------------------------------------------------------- backend

/// Discovery through the system's DNS-SD service; see the module
/// documentation.
pub struct DnsSdDiscovery {
    shared: Arc<Shared>,
}

impl DnsSdDiscovery {
    pub fn new() -> Result<Self> {
        let shared = Arc::new(Shared {
            queue: DispatchQueue::new("app.freedrop.dnssd", None),
            state: Mutex::default(),
        });
        ALL.lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(Arc::downgrade(&shared));
        Ok(DnsSdDiscovery { shared })
    }

    /// Run `work` on the queue and wait for its result.
    fn on_queue<T: Send>(&self, work: impl FnOnce(&Shared) -> T + Send) -> T {
        let shared = &*self.shared;
        let mut result = None;
        let slot = &mut result;
        self.shared
            .queue
            .exec_sync(move || *slot = Some(work(shared)));
        result.expect("dispatch_sync ran the work")
    }

    fn close(&self) {
        let (registration, browse, instances) = self.on_queue(|shared| {
            let mut state = shared.lock();
            state.closed = true;
            state.events = None;
            state.last = None;
            (
                state.registration.take(),
                state.browse.take(),
                std::mem::take(&mut state.instances),
            )
        });
        // Released on the queue: no callback can be running meanwhile, and
        // none comes afterwards.
        self.on_queue(move |_| {
            drop(registration);
            drop(browse);
            drop(instances);
        });
    }
}

impl Drop for DnsSdDiscovery {
    fn drop(&mut self) {
        self.close();
    }
}

#[async_trait]
impl Discovery for DnsSdDiscovery {
    fn name(&self) -> &'static str {
        "dnssd"
    }

    async fn start(&self, events: mpsc::Sender<DiscoveryEvent>) -> Result<()> {
        self.on_queue(|shared| {
            let mut state = shared.lock();
            if state.closed {
                return Err(Error::Discovery("DNS-SD discovery was shut down".into()));
            }
            state.events = Some(events);
            let mut sd: ServiceRef = std::ptr::null_mut();
            // SAFETY: the strings are static; the context is `shared`,
            // which outlives the request (`close` releases it).
            let code = unsafe {
                DNSServiceBrowse(
                    &mut sd,
                    0,
                    0,
                    REG_TYPE.as_ptr(),
                    DOMAIN.as_ptr(),
                    Some(on_browse),
                    shared.context(),
                )
            };
            state.browse = Some(
                shared
                    .attach(code, sd, "browse")
                    .ok_or_else(|| Error::Discovery(error_text(code)))?,
            );
            Ok(())
        })
    }

    async fn announce(&self, announcement: Option<Announcement>) -> Result<()> {
        let old = self.on_queue(move |shared| {
            let mut state = shared.lock();
            if state.closed || state.last == announcement {
                return Ok(None);
            }
            state.last = announcement.clone();
            let old = state.registration.take();
            let suspended = state.suspended;
            drop(state);
            if !suspended && let Some(announcement) = &announcement {
                let (connection, name) = register(shared, announcement)?;
                let mut state = shared.lock();
                state.own.insert(name.to_lowercase());
                state.registration = Some(connection);
            }
            Ok::<_, Error>(old)
        })?;
        // The old one goes after the new one is out, so observers never see
        // the device vanish in between.
        self.on_queue(move |_| drop(old));
        Ok(())
    }

    async fn refresh(&self) {
        // A fresh registration carries the addresses of the current network.
        let last = self.on_queue(|shared| shared.lock().last.take());
        if let Some(announcement) = last
            && let Err(err) = self.announce(Some(announcement)).await
        {
            warn!("cannot renew the DNS-SD announcement: {err}");
        }
    }

    async fn suspect(&self, key: &str) {
        let Some(name) = key
            .strip_prefix(KEY_PREFIX)
            .and_then(|rest| rest.strip_suffix("._freedrop._udp.local."))
            .map(str::to_string)
        else {
            return;
        };
        // Ask again from scratch: the responder re-checks its cache, and a
        // device that is gone drops out of the browse.
        self.on_queue(move |shared| {
            let mut state = shared.lock();
            if let Some(instance) = state.instances.get_mut(&name) {
                instance.addr_info = None;
                instance.identity = None;
                instance.host = None;
                instance.resolve = start_resolve(shared, &instance.context);
            }
        });
    }

    async fn shutdown(&self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freedrop_core::{DeviceId, DeviceKind};

    #[test]
    fn txt_records_round_trip() {
        let props = vec![
            ("v", "1".to_string()),
            ("n", "Ryen's iPhone".to_string()),
            ("p", "1".to_string()),
        ];
        let decoded = decode_txt(&encode_txt(&props));
        assert_eq!(decoded.get("v").map(String::as_str), Some("1"));
        assert_eq!(decoded.get("n").map(String::as_str), Some("Ryen's iPhone"));
        assert_eq!(decoded.get("p").map(String::as_str), Some("1"));
    }

    #[test]
    fn broken_txt_records_are_tolerated() {
        // A length running past the end, an entry without `=`.
        let decoded = decode_txt(&[3, b'a', b'=', b'1', 9, b'v']);
        assert_eq!(decoded.get("a").map(String::as_str), Some("1"));
        assert_eq!(decoded.get("v").map(String::as_str), Some(""));
        assert!(decode_txt(&[]).is_empty());
    }

    #[test]
    fn socket_addresses_are_read() {
        // sockaddr_in: len, family, port, address, padding.
        let v4 = [16u8, AF_INET, 0, 0, 192, 168, 1, 7, 0, 0, 0, 0, 0, 0, 0, 0];
        // SAFETY: a complete sockaddr_in.
        let addr = unsafe { socket_addr(v4.as_ptr(), 4, 9000) };
        assert_eq!(addr, Some("192.168.1.7:9000".parse().unwrap()));
        let mut v6 = [0u8; 28];
        v6[0] = 28;
        v6[1] = AF_INET6;
        v6[8] = 0xfe;
        v6[9] = 0x80;
        v6[23] = 1;
        // SAFETY: a complete sockaddr_in6.
        let addr = unsafe { socket_addr(v6.as_ptr(), 4, 9000) };
        assert_eq!(
            addr,
            Some(SocketAddr::V6(SocketAddrV6::new(
                "fe80::1".parse().unwrap(),
                9000,
                0,
                4
            )))
        );
    }

    async fn wait_for(
        rx: &mut mpsc::Receiver<DiscoveryEvent>,
        mut wanted: impl FnMut(&DiscoveryEvent) -> bool,
    ) -> bool {
        tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while let Some(event) = rx.recv().await {
                if wanted(&event) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false)
    }

    /// Two discoveries in one process see each other through the real
    /// responder: what one announces, the other finds with the same
    /// identity and port.
    #[tokio::test(flavor = "multi_thread")]
    async fn finds_an_announcement_through_the_responder() {
        let mut raw = [0u8; 20];
        getrandom::fill(&mut raw).unwrap();
        let id: DeviceId = data_encoding::BASE32_NOPAD
            .encode(&raw)
            .to_ascii_lowercase()
            .parse()
            .unwrap();
        let announcer = DnsSdDiscovery::new().unwrap();
        let browser = DnsSdDiscovery::new().unwrap();
        let (tx, _rx) = mpsc::channel(16);
        announcer.start(tx).await.unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        browser.start(tx).await.unwrap();
        let port = 40000 + (std::process::id() % 20000) as u16;
        announcer
            .announce(Some(Announcement {
                identity: AdIdentity::Public {
                    id,
                    name: "DNS-SD test".into(),
                    kind: DeviceKind::Ios,
                },
                pairing: true,
                proto: 1,
                endpoints: vec![PeerAddr::Quic(SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                    port,
                ))],
            }))
            .await
            .unwrap();
        let found = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            while let Some(event) = rx.recv().await {
                if let DiscoveryEvent::Found(sighting) = event
                    && matches!(&sighting.identity, AdIdentity::Public { id: seen, .. } if *seen == id)
                {
                    return Some(sighting);
                }
            }
            None
        })
        .await
        .expect("the announcement was found in time")
        .expect("the browse delivered events");
        assert!(found.pairing);
        assert_eq!(found.proto, 1);
        assert!(found.key.starts_with(KEY_PREFIX));
        assert!(
            found
                .addrs
                .iter()
                .all(|addr| matches!(addr, PeerAddr::Quic(a) if a.port() == port)),
            "{:?}",
            found.addrs
        );
        assert!(!found.addrs.is_empty());

        // Suspended (iOS app in the background): withdrawn. Back: announced
        // again under a new name.
        set_suspended(true);
        assert!(
            wait_for(&mut rx, |event| *event
                == DiscoveryEvent::Lost(found.key.clone()))
            .await,
            "the suspension was not noticed"
        );
        set_suspended(false);
        let mut again = None;
        assert!(
            wait_for(&mut rx, |event| match event {
                DiscoveryEvent::Found(sighting)
                    if matches!(&sighting.identity, AdIdentity::Public { id: seen, .. } if *seen == id) =>
                {
                    again = Some(sighting.key.clone());
                    true
                }
                _ => false,
            })
            .await,
            "not announced again after the suspension"
        );
        let again = again.unwrap();
        assert_ne!(again, found.key);

        // Withdrawing it is noticed, too.
        announcer.shutdown().await;
        assert!(
            wait_for(&mut rx, |event| *event
                == DiscoveryEvent::Lost(again.clone()))
            .await,
            "the withdrawal was not noticed"
        );
        browser.shutdown().await;
    }
}
