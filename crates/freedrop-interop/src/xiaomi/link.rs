//! The reliable link under Lyra: KCP in message mode over one UDP socket,
//! with the settings HyperClix uses (conversation `0x12345678`, windows of
//! 4096, no-delay mode with a 10 ms interval, fast resend after 2, no
//! congestion window).
//!
//! A background task owns the KCP state: it feeds datagrams in, ticks the
//! clock and writes what KCP emits. Whole messages come out of [`KcpLink::recv`].

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use crate::{Error, Result};

pub const CONV: u32 = 0x1234_5678;
const TICK: Duration = Duration::from_millis(10);
/// A peer that answers nothing for this long is gone.
const DEAD_AFTER: Duration = Duration::from_secs(30);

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
    outgoing: mpsc::UnboundedSender<Vec<u8>>,
    incoming: tokio::sync::Mutex<mpsc::UnboundedReceiver<Result<Vec<u8>>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for KcpLink {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl KcpLink {
    /// Talk to `peer` over `socket` (bound, not necessarily connected).
    pub fn new(socket: UdpSocket, peer: SocketAddr) -> Self {
        let (outgoing, outgoing_rx) = mpsc::unbounded_channel();
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let task = tokio::spawn(drive(socket, peer, outgoing_rx, incoming_tx));
        Self {
            peer,
            outgoing,
            incoming: tokio::sync::Mutex::new(incoming),
            task,
        }
    }

    pub fn peer(&self) -> SocketAddr {
        self.peer
    }

    pub fn send(&self, message: Vec<u8>) -> Result<()> {
        self.outgoing
            .send(message)
            .map_err(|_| Error::Protocol("the link is closed".into()))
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
    mut outgoing: mpsc::UnboundedReceiver<Vec<u8>>,
    incoming: mpsc::UnboundedSender<Result<Vec<u8>>>,
) {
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
        tokio::select! {
            received = socket.recv_from(&mut buf) => match received {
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
                Err(err) => return fail(err.into()),
            },
            message = outgoing.recv() => match message {
                Some(message) => {
                    if let Err(err) = kcp.send(&message) {
                        return fail(kcp_error(err));
                    }
                }
                None => return,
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
        let packets = std::mem::take(&mut *outbox.0.lock().unwrap());
        for packet in packets {
            if let Err(err) = socket.send_to(&packet, peer).await {
                return fail(err.into());
            }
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
