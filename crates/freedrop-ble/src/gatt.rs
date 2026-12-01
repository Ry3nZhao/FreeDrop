//! Introductions over GATT: asking a device seen in an advertisement how to
//! reach it over a network.
//!
//! Every device that advertises also runs a GATT server with one service and
//! one characteristic. Whoever wants to connect to it writes a request to the
//! characteristic and reads the response back from it:
//!
//! ```text
//! written   = target_len(1) || target(target_len) || request
//! read      = 0x00 || response            the device asked for
//!           | 0x01                        some other device
//! ```
//!
//! `request` and `response` are the messages of [`freedrop_core::intro`].
//! `target` is the advertisement payload of the device the asker means, as it
//! was received. It is there because the address a device answers GATT
//! connections on is not always the address its advertisement came from
//! (Windows sends the two from different advertising sets), so an asker may
//! have to try several nearby devices and must be able to tell them apart.
//! A device that is not the target answers with a single byte and does not
//! look at the request, so a knock is never spent on the wrong device.
//!
//! The exchange is deliberately stateless beyond one write and one read per
//! connection; platforms only supply the plumbing ([`GattClient`] to ask,
//! [`Exchanges`] to answer).

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use freedrop_core::backend::{Introducer, IntroductionHandler, MAX_INTRODUCTION_LEN, PeerAddr};
use freedrop_core::{Error, Result};
use tracing::debug;

use crate::TRANSPORT;
use crate::tracker::{ScanState, format_address, lock};

/// The FreeDrop GATT service: 6f3d1f00-8c1e-4b6a-9d3e-2a7c5e41fd01.
pub const SERVICE_UUID: u128 = 0x6f3d1f00_8c1e_4b6a_9d3e_2a7c5e41fd01;
/// Its only characteristic, written and then read:
/// 6f3d1f00-8c1e-4b6a-9d3e-2a7c5e41fd02.
pub const CHARACTERISTIC_UUID: u128 = 0x6f3d1f00_8c1e_4b6a_9d3e_2a7c5e41fd02;

/// Longest value written to the characteristic.
pub const MAX_WRITTEN_LEN: usize = 1 + 255 + MAX_INTRODUCTION_LEN;

const ANSWER_MINE: u8 = 0;
const ANSWER_SOMEONE_ELSE: u8 = 1;

/// Devices tried for one introduction, at most.
const MAX_CANDIDATES: usize = 4;
/// Clients remembered between their write and their read.
const MAX_CLIENTS: usize = 16;
/// How long a client may take between its write and its read.
const CLIENT_PATIENCE: Duration = Duration::from_secs(30);

/// What is written to the characteristic of the device advertising `target`.
pub fn wrap_request(target: &[u8], request: &[u8]) -> Vec<u8> {
    let target = &target[..target.len().min(255)];
    let mut out = Vec::with_capacity(1 + target.len() + request.len());
    out.push(target.len() as u8);
    out.extend_from_slice(target);
    out.extend_from_slice(request);
    out
}

/// What a device advertising `own` gives back for `written`.
pub fn answer(
    own: Option<&[u8]>,
    handler: Option<&dyn IntroductionHandler>,
    written: &[u8],
) -> Vec<u8> {
    let parts = written.split_first().and_then(|(&len, rest)| {
        (rest.len() >= usize::from(len)).then(|| rest.split_at(usize::from(len)))
    });
    match (parts, own, handler) {
        (Some((target, request)), Some(own), Some(handler)) if target == own => {
            let mut out = vec![ANSWER_MINE];
            out.extend_from_slice(&handler.answer(request));
            out
        }
        _ => vec![ANSWER_SOMEONE_ELSE],
    }
}

/// The response inside what was read back, or `None` if the device says it
/// is not the one that was asked for.
pub fn unwrap_response(read: &[u8]) -> Result<Option<Vec<u8>>> {
    match read.split_first() {
        Some((&ANSWER_MINE, response)) => Ok(Some(response.to_vec())),
        Some((&ANSWER_SOMEONE_ELSE, _)) => Ok(None),
        _ => Err(Error::Protocol("unusable answer to an introduction".into())),
    }
}

struct Client {
    written: Vec<u8>,
    /// Computed at the first read, then served to the reads that follow it
    /// (a long value is read in pieces).
    answer: Option<Vec<u8>>,
    touched: Instant,
}

/// Server side state: what each connected client wrote and is owed.
///
/// The platform's GATT server calls [`Exchanges::written`] and
/// [`Exchanges::read`] for the write and read requests it receives, naming
/// the client by any string that is stable for one connection.
pub struct Exchanges {
    scan: Arc<ScanState>,
    handler: Mutex<Option<Arc<dyn IntroductionHandler>>>,
    clients: Mutex<HashMap<String, Client>>,
}

impl Exchanges {
    pub(crate) fn new(scan: Arc<ScanState>) -> Self {
        Exchanges {
            scan,
            handler: Mutex::new(None),
            clients: Mutex::new(HashMap::new()),
        }
    }

    pub(crate) fn set_handler(&self, handler: Arc<dyn IntroductionHandler>) {
        *lock(&self.handler) = Some(handler);
    }

    /// `client` wrote `bytes` at `offset` of the characteristic value.
    /// Returns whether the write is acceptable.
    pub fn written(&self, client: &str, offset: usize, bytes: &[u8]) -> bool {
        let now = Instant::now();
        let mut clients = lock(&self.clients);
        clients.retain(|_, client| now.duration_since(client.touched) < CLIENT_PATIENCE);
        if offset == 0 {
            if !clients.contains_key(client) && clients.len() >= MAX_CLIENTS {
                return false;
            }
            clients.insert(
                client.to_string(),
                Client {
                    written: Vec::new(),
                    answer: None,
                    touched: now,
                },
            );
        }
        let Some(entry) = clients.get_mut(client) else {
            return false;
        };
        // Pieces of a long write arrive in order.
        if offset != entry.written.len() || offset + bytes.len() > MAX_WRITTEN_LEN {
            clients.remove(client);
            return false;
        }
        entry.written.extend_from_slice(bytes);
        entry.answer = None;
        entry.touched = now;
        true
    }

    /// `client` reads the characteristic value from `offset`.
    pub fn read(&self, client: &str, offset: usize) -> Vec<u8> {
        // Take the request out first: answering calls into the node and
        // must not happen under the lock.
        let pending = {
            let mut clients = lock(&self.clients);
            match clients.get_mut(client) {
                Some(entry) if entry.answer.is_none() => Some(std::mem::take(&mut entry.written)),
                Some(_) => None,
                None => return vec![ANSWER_SOMEONE_ELSE],
            }
        };
        if let Some(written) = pending {
            let own = lock(&self.scan.own).clone();
            let handler = lock(&self.handler).clone();
            let answer = answer(own.as_deref(), handler.as_deref(), &written);
            debug!("answered an introduction request from {client}");
            if let Some(entry) = lock(&self.clients).get_mut(client) {
                entry.answer = Some(answer);
                entry.touched = Instant::now();
            }
        }
        let clients = lock(&self.clients);
        let answer = clients
            .get(client)
            .and_then(|entry| entry.answer.as_deref())
            .unwrap_or(&[ANSWER_SOMEONE_ELSE]);
        answer[offset.min(answer.len())..].to_vec()
    }

    /// `client` disconnected.
    pub fn gone(&self, client: &str) {
        lock(&self.clients).remove(client);
    }
}

/// The client half the platform supplies. All methods block.
pub trait GattClient: Send + Sync + 'static {
    /// Connect to `address`, write `written` to the FreeDrop characteristic,
    /// read the characteristic back and disconnect. Must give up on its own
    /// after a few seconds.
    fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String>;

    /// Whether advertisements from `address` accept connections, if known.
    fn connectable(&self, address: u64) -> Option<bool>;

    /// Addresses recently seen advertising [`SERVICE_UUID`], nearest first.
    fn servers(&self) -> Vec<u64>;
}

/// [`Introducer`] over Bluetooth LE.
pub struct BleIntroducer {
    scan: Arc<ScanState>,
    exchanges: Arc<Exchanges>,
    client: Arc<dyn GattClient>,
}

impl BleIntroducer {
    pub(crate) fn new(
        scan: Arc<ScanState>,
        exchanges: Arc<Exchanges>,
        client: Arc<dyn GattClient>,
    ) -> Self {
        BleIntroducer {
            scan,
            exchanges,
            client,
        }
    }

    /// Where to look for the device that advertised from `address`: there,
    /// unless its advertisement is known not to accept connections, then at
    /// the devices advertising the service.
    fn candidates(&self, address: u64) -> Vec<u64> {
        let mut candidates = Vec::new();
        if self.client.connectable(address) != Some(false) {
            candidates.push(address);
        }
        for server in self.client.servers() {
            if !candidates.contains(&server) {
                candidates.push(server);
            }
        }
        candidates.truncate(MAX_CANDIDATES);
        candidates
    }
}

fn parse_address(addr: &PeerAddr) -> Option<u64> {
    match addr {
        PeerAddr::Other { transport, address } if transport == TRANSPORT => {
            u64::from_str_radix(address, 16).ok()
        }
        _ => None,
    }
}

#[async_trait]
impl Introducer for BleIntroducer {
    fn name(&self) -> &'static str {
        TRANSPORT
    }

    fn supports(&self, addr: &PeerAddr) -> bool {
        parse_address(addr).is_some()
    }

    fn set_handler(&self, handler: Arc<dyn IntroductionHandler>) {
        self.exchanges.set_handler(handler);
    }

    async fn ask(&self, addr: &PeerAddr, request: &[u8]) -> Result<Vec<u8>> {
        let address = parse_address(addr)
            .ok_or_else(|| Error::Transport("not a Bluetooth address".into()))?;
        let target = lock(&self.scan.tracker)
            .payload_from(address)
            .ok_or_else(|| Error::Transport("the device is no longer advertising".into()))?;
        let written = wrap_request(&target, request);
        let mut last = Error::Transport("no nearby device accepts Bluetooth connections".into());
        for candidate in self.candidates(address) {
            let client = self.client.clone();
            let bytes = written.clone();
            let outcome = tokio::task::spawn_blocking(move || client.exchange(candidate, &bytes))
                .await
                .unwrap_or_else(|err| Err(err.to_string()));
            match outcome
                .map_err(Error::Transport)
                .and_then(|read| unwrap_response(&read))
            {
                Ok(Some(response)) => return Ok(response),
                Ok(None) => {
                    debug!("{} is another device", format_address(candidate));
                    last = Error::Transport("the device does not answer over Bluetooth".into());
                }
                Err(err) => {
                    debug!("exchange with {} failed: {err}", format_address(candidate));
                    last = err;
                }
            }
        }
        Err(last)
    }

    async fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::advert::Advert;

    struct Echo;

    impl IntroductionHandler for Echo {
        fn answer(&self, request: &[u8]) -> Vec<u8> {
            request.iter().rev().copied().collect()
        }
    }

    fn payload(seed: u8) -> Vec<u8> {
        let mut bytes = vec![crate::advert::MAGIC, 0x30, 1];
        bytes.extend_from_slice(&[seed; 20]);
        Advert::decode(&bytes).expect("valid advert").encode()
    }

    fn exchanges(own: Option<Vec<u8>>) -> Arc<Exchanges> {
        let scan = Arc::new(ScanState::default());
        *lock(&scan.own) = own;
        let exchanges = Arc::new(Exchanges::new(scan));
        exchanges.set_handler(Arc::new(Echo));
        exchanges
    }

    #[test]
    fn only_the_target_looks_at_the_request() {
        let me = payload(1);
        let written = wrap_request(&me, b"abc");
        assert_eq!(
            unwrap_response(&answer(Some(&me), Some(&Echo), &written)).unwrap(),
            Some(b"cba".to_vec())
        );
        for (own, handler) in [
            (Some(payload(2)), Some(&Echo as &dyn IntroductionHandler)),
            (None, Some(&Echo as &dyn IntroductionHandler)),
            (Some(me.clone()), None),
        ] {
            let read = answer(own.as_deref(), handler, &written);
            assert_eq!(unwrap_response(&read).unwrap(), None);
        }
        assert_eq!(
            unwrap_response(&answer(Some(&me), Some(&Echo), &[])).unwrap(),
            None
        );
        assert_eq!(
            unwrap_response(&answer(Some(&me), Some(&Echo), &[200, 1])).unwrap(),
            None
        );
        assert!(unwrap_response(&[]).is_err());
        assert!(unwrap_response(&[9]).is_err());
    }

    #[test]
    fn writes_and_reads_may_come_in_pieces() {
        let me = payload(1);
        let server = exchanges(Some(me.clone()));
        let written = wrap_request(&me, b"0123456789");
        let (first, second) = written.split_at(7);
        assert!(server.written("a", 0, first));
        assert!(server.written("a", first.len(), second));
        let whole = server.read("a", 0);
        assert_eq!(
            unwrap_response(&whole).unwrap(),
            Some(b"9876543210".to_vec())
        );
        assert_eq!(server.read("a", 4), whole[4..]);
        assert_eq!(server.read("a", 400), Vec::<u8>::new());
    }

    #[test]
    fn bad_writes_and_unknown_clients_get_nothing() {
        let me = payload(1);
        let server = exchanges(Some(me.clone()));
        // Out of order, without a beginning, too long.
        assert!(!server.written("a", 3, b"xyz"));
        assert!(server.written("a", 0, b"xy"));
        assert!(!server.written("a", 5, b"z"));
        assert!(server.written("b", 0, &[0; 100]));
        assert!(!server.written("b", 100, &vec![0; MAX_WRITTEN_LEN]));
        assert_eq!(server.read("nobody", 0), vec![ANSWER_SOMEONE_ELSE]);
        // A new write replaces what the client wrote before.
        assert!(server.written("c", 0, b"junk"));
        assert!(server.written("c", 0, &wrap_request(&me, b"ok")));
        assert_eq!(
            unwrap_response(&server.read("c", 0)).unwrap(),
            Some(b"ko".to_vec())
        );
        server.gone("c");
        assert_eq!(server.read("c", 0), vec![ANSWER_SOMEONE_ELSE]);
    }

    #[test]
    fn the_number_of_waiting_clients_is_bounded() {
        let server = exchanges(Some(payload(1)));
        for n in 0..MAX_CLIENTS {
            assert!(server.written(&n.to_string(), 0, b"x"));
        }
        assert!(!server.written("one too many", 0, b"x"));
        assert!(server.written("0", 0, b"again"));
    }

    /// A neighbourhood of GATT servers reachable by address.
    struct Air {
        servers: Vec<(u64, Arc<Exchanges>)>,
        deaf: Vec<u64>,
        asked: Mutex<Vec<u64>>,
    }

    impl GattClient for Air {
        fn exchange(&self, address: u64, written: &[u8]) -> std::result::Result<Vec<u8>, String> {
            lock(&self.asked).push(address);
            let (_, server) = self
                .servers
                .iter()
                .find(|(at, _)| *at == address)
                .ok_or("connection failed")?;
            assert!(server.written("asker", 0, written));
            Ok(server.read("asker", 0))
        }

        fn connectable(&self, address: u64) -> Option<bool> {
            self.deaf.contains(&address).then_some(false)
        }

        fn servers(&self) -> Vec<u64> {
            self.servers.iter().map(|(at, _)| *at).collect()
        }
    }

    fn ble(address: u64) -> PeerAddr {
        PeerAddr::Other {
            transport: TRANSPORT.into(),
            address: format_address(address),
        }
    }

    #[tokio::test]
    async fn the_right_device_is_found_among_several() {
        let wanted = payload(7);
        // The wanted device advertises from 0x10 (not connectable) and
        // serves GATT at 0x30; another FreeDrop device serves at 0x20.
        let air = Arc::new(Air {
            servers: vec![
                (0x20, exchanges(Some(payload(8)))),
                (0x30, exchanges(Some(wanted.clone()))),
            ],
            deaf: vec![0x10],
            asked: Mutex::new(Vec::new()),
        });
        let scan = Arc::new(ScanState::default());
        lock(&scan.tracker).observe(&wanted, 0x10, Instant::now());
        let introducer = BleIntroducer::new(scan.clone(), exchanges(None), air.clone());

        assert!(introducer.supports(&ble(0x10)));
        assert!(!introducer.supports(&PeerAddr::Quic("127.0.0.1:1".parse().unwrap())));
        assert_eq!(introducer.ask(&ble(0x10), b"abc").await.unwrap(), b"cba");
        assert_eq!(*lock(&air.asked), vec![0x20, 0x30]);

        // Nothing was heard from this address: nobody is bothered.
        lock(&air.asked).clear();
        assert!(introducer.ask(&ble(0x99), b"abc").await.is_err());
        assert!(lock(&air.asked).is_empty());
    }

    #[tokio::test]
    async fn a_connectable_advertiser_is_asked_first() {
        let wanted = payload(7);
        let air = Arc::new(Air {
            servers: vec![(0x10, exchanges(Some(wanted.clone())))],
            deaf: Vec::new(),
            asked: Mutex::new(Vec::new()),
        });
        let scan = Arc::new(ScanState::default());
        lock(&scan.tracker).observe(&wanted, 0x10, Instant::now());
        let introducer = BleIntroducer::new(scan, exchanges(None), air.clone());
        assert_eq!(introducer.ask(&ble(0x10), b"xy").await.unwrap(), b"yx");
        assert_eq!(*lock(&air.asked), vec![0x10]);
    }
}
