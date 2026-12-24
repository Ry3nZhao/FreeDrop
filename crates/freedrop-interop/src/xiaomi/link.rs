//! The reliable link under Lyra: KCP in message mode over one UDP socket,
//! with the settings HyperClix uses (conversation `0x12345678`, windows of
//! 4096, no-delay mode with a 10 ms interval, fast resend after 2, no
//! congestion window).
//!
//! A background task owns the KCP state: it feeds datagrams in, ticks the
//! clock and writes what KCP emits. Whole messages come out of [`KcpLink::recv`].

use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::{Error, Result};

pub const CONV: u32 = 0x1234_5678;
const TICK: Duration = Duration::from_millis(10);
/// A peer that answers nothing for this long is gone.
const DEAD_AFTER: Duration = Duration::from_secs(30);
/// How long a dropped link keeps sending what is left.
const LINGER: Duration = Duration::from_secs(2);

/// Where KCP's output goes until the task sends it.
#[derive(Clone, Default)]
struct Outbox(Arc<Mutex<Vec<Vec<u8>>>>);

impl io::Write for Outbox {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().push(buf.to_vec());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn kcp_error(err: kcp::Error) -> Error {
    Error::Protocol(format!("KCP: {err}"))
}

pub struct KcpLink {
    peer: SocketAddr,
    local: SocketAddr,
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    /// Messages handed to [`Self::send`] that KCP has not had acknowledged.
    pending: Arc<AtomicUsize>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for KcpLink {
    /// Closing the queue lets the task send what is left and the last
    /// acknowledgements (for at most [`LINGER`]) before it stops.
    fn drop(&mut self) {
        let task = std::mem::replace(&mut self.task, tokio::spawn(async {}));
        tokio::spawn(async move {
            if tokio::time::timeout(LINGER + Duration::from_secs(1), &mut Box::pin(task))
                .await
                .is_err()
            {
                tracing::debug!("Lyra: link task did not stop");
            }
        });
    }
}

impl KcpLink {
    /// Talk to `peer` over `socket` (bound, not necessarily connected).
    pub fn new(socket: UdpSocket, peer: SocketAddr) -> Self {
        Self::with_first(socket, peer, None)
    }

    /// As [`Self::new`], for a socket on which `first` already arrived
    /// from `peer`.
    pub fn with_first(socket: UdpSocket, peer: SocketAddr, first: Option<Vec<u8>>) -> Self {
        let (outgoing, outgoing_rx) = mpsc::unbounded_channel();
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let local = socket
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        let pending = Arc::new(AtomicUsize::new(0));
        let task = tokio::spawn(drive(
            socket,
            peer,
            first,
            outgoing_rx,
            incoming_tx,
            pending.clone(),
        ));
        Self {
            peer,
            local,
            outgoing,
            pending,
            incoming: tokio::sync::Mutex::new(incoming),
            task,
        }
    }

    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    pub fn local(&self) -> SocketAddr {
        self.local
    }

    pub fn send(&self, message: Vec<u8>) -> Result<()> {
        self.pending.fetch_add(1 << 20, Ordering::SeqCst);
        self.outgoing
            .send(message)
            .map_err(|_| Error::Protocol("the link is closed".into()))
    }

    /// Wait (at most `timeout`) until everything sent was acknowledged.
    pub async fn drain(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.pending.load(Ordering::SeqCst) != 0 && Instant::now() < deadline {
            tokio::time::sleep(TICK).await;
        }
    }

    /// The next whole message.
    pub async fn recv(&self) -> Result<Vec<u8>> {
        self.incoming
            .lock()
            .await
            .recv()
            .await
            .unwrap_or_else(|| Err(Error::Protocol("the link is closed".into())))
    }
}

async fn drive(
    socket: UdpSocket,
    peer: SocketAddr,
    mut first: Option<Vec<u8>>,
    mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>,
    incoming: mpsc::UnboundedSender<Result<Vec<u8>>>,
    pending: Arc<AtomicUsize>,
) {
    // High bits: messages queued for the task; low bits: KCP's unacknowledged count.
    let mut unacked = 0usize;
    let mut closing: Option<Instant> = None;
    let outbox = Outbox::default();
    let mut kcp = kcp::Kcp::new(CONV, outbox.clone());
    kcp.set_wndsize(4096, 4096);
    kcp.set_nodelay(true, 10, 2, true);
    let started = Instant::now();
    let mut last_heard = Instant::now();
    let mut buf = vec![0u8; 65_536];
    let mut tick = tokio::time::interval(TICK);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let fail = |err: Error| {
        let _ = incoming.send(Err(err));
    };
    loop {
        let received = match first.take() {
            Some(packet) => {
                let n = packet.len().min(buf.len());
                buf[..n].copy_from_slice(&packet[..n]);
                Some(Ok((n, peer)))
            }
            None => None,
        };
        tokio::select! {
            biased;
            received = async {
                match received {
                    Some(r) => r,
                    None => socket.recv_from(&mut buf).await,
                }
            } => match received {
                Ok((n, from)) if from == peer => {
                    last_heard = Instant::now();
                    if let Err(err) = kcp.input(&buf[..n]) {
                        tracing::debug!("Lyra: ignoring a datagram: {err}");
                        continue;
                    }
                    while let Ok(size) = kcp.peeksize() {
                        let mut message = vec![0u8; size];
                        match kcp.recv(&mut message) {
                            Ok(n) => {
                                message.truncate(n);
                                if incoming.send(Ok(message)).is_err() {
                                    return;
                                }
                            }
                            Err(_) => break,
                        }
                    }
                }
                Ok(_) => {}
                // Windows reports an ICMP "port unreachable" for an earlier
                // datagram this way; KCP retries or gives up on its own.
                Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {}
                Err(err) => return fail(err.into()),
            },
            message = outgoing.recv(), if closing.is_none() => match message {
                Some(message) => {
                    pending.fetch_sub(1 << 20, Ordering::SeqCst);
                    if let Err(err) = kcp.send(&message) {
                        return fail(kcp_error(err));
                    }
                }
                None => closing = Some(Instant::now()),
            },
            _ = tick.tick() => {
                if last_heard.elapsed() > DEAD_AFTER && kcp.wait_snd() > 0 {
                    return fail(Error::Protocol("the phone stopped answering".into()));
                }
            }
        }
        if let Err(err) = kcp.update(started.elapsed().as_millis() as u32) {
            return fail(kcp_error(err));
        }
        let waiting = kcp.wait_snd();
        if waiting != unacked {
            if waiting > unacked {
                pending.fetch_add(waiting - unacked, Ordering::SeqCst);
            } else {
                pending.fetch_sub(unacked - waiting, Ordering::SeqCst);
            }
            unacked = waiting;
        }
        let packets = std::mem::take(&mut *outbox.0.lock().unwrap());
        for packet in packets {
            if let Err(err) = socket.send_to(&packet, peer).await {
                return fail(err.into());
            }
        }
        if let Some(since) = closing
            && (kcp.wait_snd() == 0 || since.elapsed() > LINGER)
        {
            // Send the acknowledgements still waiting for the next interval.
            let _ = kcp.flush();
            let packets = std::mem::take(&mut *outbox.0.lock().unwrap());
            for packet in packets {
                let _ = socket.send_to(&packet, peer).await;
            }
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn pair() -> (KcpLink, KcpLink) {
        let a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let (aa, ba) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        (KcpLink::new(a, ba), KcpLink::new(b, aa))
    }

    #[tokio::test]
    async fn messages_arrive_whole_and_in_order() {
        let (a, b) = pair().await;
        let big: Vec<u8> = (0..100_000u32).map(|i| (i % 251) as u8).collect();
        a.send(b"hello".to_vec()).unwrap();
        a.send(big.clone()).unwrap();
        for i in 0..200u32 {
            a.send(i.to_be_bytes().to_vec()).unwrap();
        }
        assert_eq!(b.recv().await.unwrap(), b"hello");
        assert_eq!(b.recv().await.unwrap(), big);
        for i in 0..200u32 {
            assert_eq!(b.recv().await.unwrap(), i.to_be_bytes());
        }
        b.send(b"back".to_vec()).unwrap();
        assert_eq!(a.recv().await.unwrap(), b"back");
    }
}
