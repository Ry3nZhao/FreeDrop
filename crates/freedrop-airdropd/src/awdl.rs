//! AWDL between a radio process and the host's interface: owly-awdl's
//! driver, with its [`Air`] on a `radio_link` stream and its [`Netif`] on
//! channels a platform interface (Wintun on Windows) feeds.

use std::io;

use freedrop_radio_link::{Message, VERSION, read_message, write_message};
use owly_awdl::driver::{Air, Netif, Received};
use owly_awdl::{Frame, Ipv6Packet, MacAddr};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// AWDL's BSSID (the third address of every AWDL frame).
pub const AWDL_BSSID: [u8; 6] = [0x00, 0x25, 0x00, 0xff, 0x94, 0x73];
/// The channel a taken card stays on: 149, a social channel every Apple
/// device visits. 44 where 149 is not allowed.
pub const DEFAULT_CHANNEL: u8 = 149;
/// Frames waiting for the radio process before the driver is told it's full.
const TX_QUEUE: usize = 256;
const RX_QUEUE: usize = 1024;

/// What the service tells a radio before any frame: stay on `channel`,
/// acknowledge frames to `addr`, pass only AWDL's.
pub fn setup(channel: u8, addr: [u8; 6]) -> Vec<Message> {
    vec![
        Message::SetChannel(channel),
        Message::SetAddress(addr),
        Message::SetBssidFilter(AWDL_BSSID),
    ]
}

/// The node's air: a radio process across a `radio_link` stream. Made
/// inside owly's `open`, so its two tasks run on the node's own thread.
pub struct LinkAir {
    rx: mpsc::Receiver<io::Result<Received>>,
    tx: mpsc::Sender<Message>,
}

impl LinkAir {
    pub fn new<R, W>(read: R, write: W, setup: Vec<Message>) -> LinkAir
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (rx_tx, rx) = mpsc::channel(RX_QUEUE);
        let (tx, tx_rx) = mpsc::channel(TX_QUEUE);
        tokio::spawn(reader(read, rx_tx));
        tokio::spawn(writer(write, setup, tx_rx));
        LinkAir { rx, tx }
    }
}

async fn reader<R: AsyncRead + Unpin>(mut read: R, out: mpsc::Sender<io::Result<Received>>) {
    let fail = |e: io::Error| async { out.send(Err(e)).await.ok() };
    match read_message(&mut read).await {
        Ok(Some(Message::Hello(hello))) if hello.version == VERSION => {
            debug!(
                "radio says hello: channel {} at {} MHz",
                hello.channel, hello.width_mhz
            );
        }
        Ok(Some(Message::Hello(hello))) => {
            fail(io::Error::other(format!(
                "the radio speaks radio_link {}, not {VERSION}",
                hello.version
            )))
            .await;
            return;
        }
        Ok(Some(_)) => {
            fail(io::Error::other("the radio did not say hello first")).await;
            return;
        }
        Ok(None) => {
            fail(io::ErrorKind::UnexpectedEof.into()).await;
            return;
        }
        Err(e) => {
            fail(io::Error::other(e)).await;
            return;
        }
    }
    loop {
        let received = match read_message(&mut read).await {
            Ok(Some(Message::Rx(buffer))) => match parse_rx(&buffer) {
                Some(frame) => frame,
                None => continue,
            },
            Ok(Some(_)) => continue,
            Ok(None) => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the radio process hung up",
            )),
            Err(e) => Err(io::Error::other(e)),
        };
        let stop = received.is_err();
        if out.send(received).await.is_err() || stop {
            return;
        }
    }
}

async fn writer<W: AsyncWrite + Unpin>(
    mut write: W,
    setup: Vec<Message>,
    mut queue: mpsc::Receiver<Message>,
) {
    for message in &setup {
        if let Err(e) = write_message(&mut write, message).await {
            warn!("radio setup failed: {e}");
            return;
        }
    }
    while let Some(message) = queue.recv().await {
        if let Err(e) = write_message(&mut write, &message).await {
            // The reader sees the hang-up too and fails the node.
            debug!("radio write failed: {e}");
            return;
        }
    }
}

impl Air for LinkAir {
    async fn recv(&mut self) -> io::Result<Received> {
        match self.rx.recv().await {
            Some(received) => received,
            None => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn send(&mut self, frame: Frame) -> Result<(), Frame> {
        let message = Message::Tx(radiotap::tx(&frame.bytes, frame.no_ack));
        match self.tx.try_send(message) {
            Ok(()) => Ok(()),
            Err(mpsc::error::TrySendError::Full(_)) => Err(frame),
            // The radio is gone; the reader reports it.
            Err(mpsc::error::TrySendError::Closed(_)) => Ok(()),
        }
    }
}

/// A received radiotap buffer as owly takes it: the 802.11 frame without
/// FCS, with the signal strength. `None` for a frame that failed its FCS.
fn parse_rx(buffer: &[u8]) -> Option<io::Result<Received>> {
    let info = radiotap::parse(buffer)?;
    if info.bad_fcs {
        return None;
    }
    let mut frame = &buffer[info.len..];
    if info.has_fcs {
        frame = frame.get(..frame.len().checked_sub(4)?)?;
    }
    Some(Ok(Received {
        bytes: frame.to_vec(),
        rssi: info.rssi,
    }))
}

/// The host's interface: packets from its IP stack come in on a channel,
/// packets for it go out through `deliver`.
pub struct ChannelNetif<D: FnMut(Vec<u8>)> {
    outbound: mpsc::Receiver<Vec<u8>>,
    deliver: D,
}

impl<D: FnMut(Vec<u8>)> ChannelNetif<D> {
    pub fn new(outbound: mpsc::Receiver<Vec<u8>>, deliver: D) -> Self {
        ChannelNetif { outbound, deliver }
    }
}

impl<D: FnMut(Vec<u8>)> Netif for ChannelNetif<D> {
    async fn recv(&mut self) -> io::Result<Ipv6Packet> {
        loop {
            let Some(data) = self.outbound.recv().await else {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "the AWDL interface went away",
                ));
            };
            // Only link-local unicast and multicast reach a peer; the rest
            // (IPv4, global addresses) has nowhere to go on this link.
            if let Some(packet) = Ipv6Packet::from_ip(data) {
                return Ok(packet);
            }
        }
    }

    fn deliver(&mut self, packet: Ipv6Packet) {
        (self.deliver)(packet.data);
    }
}

/// A random locally administered unicast address, new each time the card
/// is taken, so the AWDL address does not follow the computer around.
pub fn random_address() -> MacAddr {
    let mut addr = [0u8; 6];
    getrandom::fill(&mut addr).expect("system randomness");
    addr[0] = (addr[0] & 0xfc) | 0x02;
    MacAddr(addr)
}

pub mod radiotap {
    //! The few radiotap fields a radio reports and the one we set.

    const TSFT: u32 = 0;
    const FLAGS: u32 = 1;
    const RATE: u32 = 2;
    const CHANNEL: u32 = 3;
    const FHSS: u32 = 4;
    const DBM_ANTSIGNAL: u32 = 5;
    const TX_FLAGS: u32 = 15;
    const EXT: u32 = 31;
    const F_FCS: u8 = 0x10;
    const F_BADFCS: u8 = 0x40;
    const TX_F_NOACK: u16 = 0x0008;

    #[derive(Debug, Default, PartialEq, Eq)]
    pub struct Info {
        pub len: usize,
        pub has_fcs: bool,
        pub bad_fcs: bool,
        pub rssi: Option<i8>,
    }

    pub fn parse(buffer: &[u8]) -> Option<Info> {
        if buffer.len() < 8 || buffer[0] != 0 {
            return None;
        }
        let len = u16::from_le_bytes([buffer[2], buffer[3]]) as usize;
        if len < 8 || len > buffer.len() {
            return None;
        }
        let header = &buffer[..len];
        let word = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(header.get(at..at + 4)?.try_into().ok()?))
        };
        let present = word(4)?;
        // Skip any further present words.
        let mut at = 8;
        let mut last = present;
        while last & (1 << EXT) != 0 {
            last = word(at)?;
            at += 4;
        }
        let mut info = Info {
            len,
            ..Info::default()
        };
        // Fields in bit order, each aligned to its natural size.
        for (bit, align, size) in [
            (TSFT, 8, 8),
            (FLAGS, 1, 1),
            (RATE, 1, 1),
            (CHANNEL, 2, 4),
            (FHSS, 1, 2),
            (DBM_ANTSIGNAL, 1, 1),
        ] {
            if present & (1 << bit) == 0 {
                continue;
            }
            at = at.div_ceil(align) * align;
            let field = header.get(at..at + size)?;
            match bit {
                FLAGS => {
                    info.has_fcs = field[0] & F_FCS != 0;
                    info.bad_fcs = field[0] & F_BADFCS != 0;
                }
                DBM_ANTSIGNAL => info.rssi = Some(field[0] as i8),
                _ => {}
            }
            at += size;
        }
        Some(info)
    }

    /// An 802.11 frame (no FCS) to send: radiotap with only TX flags, so
    /// the radio picks rate and power, and sends once when `no_ack`.
    pub fn tx(frame: &[u8], no_ack: bool) -> Vec<u8> {
        if !no_ack {
            return freedrop_radio_link::radiotap::wrap(frame);
        }
        let mut out = Vec::with_capacity(10 + frame.len());
        out.extend_from_slice(&[0, 0, 10, 0]);
        out.extend_from_slice(&(1u32 << TX_FLAGS).to_le_bytes());
        out.extend_from_slice(&TX_F_NOACK.to_le_bytes());
        out.extend_from_slice(frame);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use freedrop_radio_link::Hello;
    use owly_awdl::driver::{self, Running};
    use owly_awdl::{Channel, Config, PeerInfo, Presence, RadioConstraints};
    use std::time::Duration;
    use tokio::sync::watch;

    #[test]
    fn radiotap_fields() {
        // present: flags + dBm antsignal; flags = FCS at end.
        let mut buffer = vec![0, 0, 10, 0];
        buffer.extend_from_slice(&((1u32 << 1) | (1 << 5)).to_le_bytes());
        buffer.extend_from_slice(&[0x10, (-52i8) as u8]);
        buffer.extend_from_slice(b"frame!");
        buffer.extend_from_slice(&[1, 2, 3, 4]);
        let Some(Ok(received)) = parse_rx(&buffer) else {
            panic!()
        };
        assert_eq!(received.bytes, b"frame!");
        assert_eq!(received.rssi, Some(-52));

        // TSFT forces 8-byte alignment of what follows it.
        let mut buffer = vec![0, 0, 18, 0];
        buffer.extend_from_slice(&((1u32 << 0) | (1 << 5)).to_le_bytes());
        buffer.extend_from_slice(&[0; 8]);
        buffer.extend_from_slice(&[(-70i8) as u8, 0]);
        let info = radiotap::parse(&buffer).unwrap();
        assert_eq!(info.rssi, Some(-70));

        let mut bad = vec![0, 0, 9, 0];
        bad.extend_from_slice(&(1u32 << 1).to_le_bytes());
        bad.push(0x40);
        bad.extend_from_slice(b"x");
        assert!(parse_rx(&bad).is_none());

        let tx = radiotap::tx(b"abc", true);
        assert_eq!(radiotap::parse(&tx).unwrap().len, 10);
        assert_eq!(&tx[10..], b"abc");
    }

    /// One node: its radio process is the far end of a duplex stream.
    struct Side {
        _running: Running,
        peers: watch::Receiver<Vec<PeerInfo>>,
        host_tx: mpsc::Sender<Vec<u8>>,
        delivered: std::sync::mpsc::Receiver<Vec<u8>>,
        addr: MacAddr,
        radio: tokio::io::DuplexStream,
    }

    fn side(n: u8) -> Side {
        let addr = MacAddr([0x02, 0, 0, 0, 0, n]);
        let cfg = Config::new(
            addr,
            &format!("node{n}"),
            RadioConstraints {
                channel: Channel(6),
                presence: Presence::Fixed,
            },
        );
        let (service_end, radio) = tokio::io::duplex(1 << 20);
        let (host_tx, outbound) = mpsc::channel(64);
        let (delivered_tx, delivered) = std::sync::mpsc::channel();
        let (peers_tx, peers) = watch::channel(Vec::new());
        let running = driver::spawn(
            cfg,
            move || {
                let (read, write) = tokio::io::split(service_end);
                Ok((
                    LinkAir::new(read, write, setup(6, addr.0)),
                    ChannelNetif::new(outbound, move |p| {
                        let _ = delivered_tx.send(p);
                    }),
                ))
            },
            peers_tx,
        )
        .unwrap();
        Side {
            _running: running,
            peers,
            host_tx,
            delivered,
            addr,
            radio,
        }
    }

    /// The air between two radios: every TX of one is an RX of the other.
    async fn radio(
        mut mine: tokio::io::DuplexStream,
        to_other: mpsc::UnboundedSender<Vec<u8>>,
        mut from_other: mpsc::UnboundedReceiver<Vec<u8>>,
        setup_seen: mpsc::UnboundedSender<Message>,
    ) {
        let hello = Message::Hello(Hello {
            version: VERSION,
            channel: 6,
            width_mhz: 20,
        });
        write_message(&mut mine, &hello).await.unwrap();
        let (mut read, mut write) = tokio::io::split(mine);
        tokio::spawn(async move {
            while let Some(frame) = from_other.recv().await {
                let rx = Message::Rx(freedrop_radio_link::radiotap::wrap(&frame));
                if write_message(&mut write, &rx).await.is_err() {
                    return;
                }
            }
        });
        while let Ok(Some(message)) = read_message(&mut read).await {
            match message {
                Message::Tx(buffer) => {
                    let info = radiotap::parse(&buffer).unwrap();
                    let _ = to_other.send(buffer[info.len..].to_vec());
                }
                other => {
                    let _ = setup_seen.send(other);
                }
            }
        }
    }

    fn ping(src: MacAddr, dst: MacAddr) -> Vec<u8> {
        let mut p = vec![0x60, 0, 0, 0, 0, 8, 58, 64];
        p.extend_from_slice(&src.link_local().octets());
        p.extend_from_slice(&dst.link_local().octets());
        p.extend_from_slice(&[128, 0, 0, 0, 0, 1, 0, 1]);
        p
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn two_nodes_find_each_other_and_carry_packets() {
        let a = side(1);
        let b = side(2);
        let (a_to_b, b_from_a) = mpsc::unbounded_channel();
        let (b_to_a, a_from_b) = mpsc::unbounded_channel();
        let (seen_tx, mut seen) = mpsc::unbounded_channel();
        tokio::spawn(radio(a.radio, a_to_b, a_from_b, seen_tx.clone()));
        tokio::spawn(radio(b.radio, b_to_a, b_from_a, seen_tx));

        let mut setups = Vec::new();
        for _ in 0..6 {
            setups.push(seen.recv().await.unwrap());
        }
        assert!(setups.contains(&Message::SetChannel(6)));
        assert!(setups.contains(&Message::SetBssidFilter(AWDL_BSSID)));

        let mut peers = a.peers.clone();
        tokio::time::timeout(Duration::from_secs(10), async {
            while !peers.borrow().iter().any(|p| p.mac == b.addr) {
                peers.changed().await.unwrap();
            }
        })
        .await
        .expect("a sees b");
        assert!(
            b.peers.borrow().iter().any(|p| p.mac == a.addr) || {
                let mut peers = b.peers.clone();
                tokio::time::timeout(Duration::from_secs(10), async {
                    while !peers.borrow().iter().any(|p| p.mac == a.addr) {
                        peers.changed().await.unwrap();
                    }
                })
                .await
                .is_ok()
            }
        );

        let packet = ping(a.addr, b.addr);
        let delivered = b.delivered;
        let got = tokio::task::spawn_blocking(move || {
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            loop {
                let _ = a.host_tx.try_send(ping(a.addr, b.addr));
                if let Ok(p) = delivered.recv_timeout(Duration::from_millis(200)) {
                    return Some(p);
                }
                if std::time::Instant::now() > deadline {
                    return None;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(got, Some(packet));
        drop(a._running);
    }
}
