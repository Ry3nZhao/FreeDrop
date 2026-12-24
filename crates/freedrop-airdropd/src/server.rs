//! One control connection: requests in, replies and events out, the lease
//! dropped when it closes.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::broadcast;
use tracing::debug;

use crate::protocol::{API, ErrorCode, MAX_LINE, Reply, Request};
use crate::service::{Platform, Service};

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

pub async fn serve<P, S>(service: Arc<Service<P>>, stream: S)
where
    P: Platform,
    S: AsyncRead + AsyncWrite + Unpin,
{
    let id = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
    let (read, mut write) = tokio::io::split(stream);
    // A client cannot grow the line buffer without bound: at most
    // MAX_LINE bytes are read past the last full line.
    let mut lines = BufReader::new(read.take(MAX_LINE as u64));
    let mut events: Option<broadcast::Receiver<crate::protocol::Event>> = None;
    let mut greeted = false;
    // A client may send its last requests and close without reading the
    // answers (FreeDrop's adapter does when switched off): once writing
    // fails, the rest of what it sent is still carried out.
    let mut writable = true;
    loop {
        let mut line = String::new();
        let replies = tokio::select! {
            read = lines.read_line(&mut line) => match read {
                Ok(0) | Err(_) => break,
                Ok(_) if !line.ends_with('\n') => {
                    let _ = write
                        .write_all(Reply::error(ErrorCode::BadRequest, "request too long").to_line().as_bytes())
                        .await;
                    break;
                }
                Ok(_) => {
                    lines.get_mut().set_limit(MAX_LINE as u64);
                    handle(&service, id, &line, &mut greeted, &mut events).await
                }
            },
            event = next_event(&mut events) => match event {
                Some(event) => vec![Reply::Event(event)],
                None => {
                    events = None;
                    continue;
                }
            },
        };
        if !writable {
            continue;
        }
        let out: String = replies.iter().map(Reply::to_line).collect();
        if write.write_all(out.as_bytes()).await.is_err() {
            writable = false;
            events = None;
        }
    }
    debug!("control connection {id} closed");
    service.release(id);
}

async fn next_event(
    events: &mut Option<broadcast::Receiver<crate::protocol::Event>>,
) -> Option<crate::protocol::Event> {
    let Some(rx) = events else {
        return std::future::pending().await;
    };
    loop {
        match rx.recv().await {
            Ok(event) => return Some(event),
            // A slow client misses some; the next radio event says where
            // things stand.
            Err(broadcast::error::RecvError::Lagged(_)) => continue,
            Err(broadcast::error::RecvError::Closed) => return None,
        }
    }
}

async fn handle<P: Platform>(
    service: &Arc<Service<P>>,
    id: u64,
    line: &str,
    greeted: &mut bool,
    events: &mut Option<broadcast::Receiver<crate::protocol::Event>>,
) -> Vec<Reply> {
    let request: Request = match serde_json::from_str(line.trim_end()) {
        Ok(request) => request,
        Err(e) => return vec![Reply::error(ErrorCode::BadRequest, e.to_string())],
    };
    if !*greeted && !matches!(request, Request::Hello { .. }) {
        return vec![Reply::error(ErrorCode::BadRequest, "say hello first")];
    }
    let reply = match request {
        Request::Hello { api } if api != API => Reply::error(
            ErrorCode::BadRequest,
            format!("this service speaks api {API}"),
        ),
        Request::Hello { .. } => {
            *greeted = true;
            service.hello()
        }
        Request::Acquire { lease_ms, .. } => {
            service
                .acquire(id, Duration::from_millis(lease_ms.max(1000)))
                .await
        }
        Request::Release => {
            service.release(id);
            Reply::Ok
        }
        Request::SetMode { mode } => service.set_mode(mode).await,
        Request::RestoreWindowsWifi => service.restore_windows_wifi().await,
        Request::Subscribe => {
            *events = Some(service.subscribe());
            // Where things stand: the radio's state and, while it is up,
            // the interface, which was announced before this client came.
            let mut now = vec![Reply::Event(crate::protocol::Event::Radio {
                state: service.state(),
            })];
            now.extend(service.awdl().map(Reply::Event));
            return now;
        }
    };
    vec![reply]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Event, Mode, RadioState};
    use crate::service::tests::Fake;
    use tokio::io::{DuplexStream, Lines, ReadHalf, WriteHalf};

    struct Client {
        write: WriteHalf<DuplexStream>,
        lines: Lines<BufReader<ReadHalf<DuplexStream>>>,
    }

    impl Client {
        fn new(stream: DuplexStream) -> Self {
            let (read, write) = tokio::io::split(stream);
            Client {
                write,
                lines: BufReader::new(read).lines(),
            }
        }
        async fn send(&mut self, line: &[u8]) {
            self.write.write_all(line).await.unwrap();
            self.write.write_all(b"\n").await.unwrap();
        }
        async fn reply(&mut self) -> Reply {
            let line = self.lines.next_line().await.unwrap().unwrap();
            serde_json::from_str(&line).unwrap()
        }
        async fn ask(&mut self, line: &str) -> Reply {
            self.send(line.as_bytes()).await;
            self.reply().await
        }
    }

    #[tokio::test]
    async fn a_client_session() {
        let fake = Arc::new(Fake::default());
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        let (client, server) = tokio::io::duplex(1 << 16);
        tokio::spawn(serve(service.clone(), server));
        let mut client = Client::new(client);

        let acquire = r#"{"op":"acquire","reason":"send","lease_ms":5000}"#;
        assert!(matches!(
            client.ask(acquire).await,
            Reply::Error {
                code: ErrorCode::BadRequest,
                ..
            }
        ));
        let Reply::Hello { card, .. } = client.ask(r#"{"op":"hello","api":1}"#).await else {
            panic!()
        };
        assert_eq!(card.unwrap().backend, "iwx");
        assert_eq!(
            client.ask(r#"{"op":"subscribe"}"#).await,
            Reply::Event(Event::Radio {
                state: RadioState::Windows
            })
        );
        assert_eq!(client.ask(acquire).await, Reply::Ok);
        let mut events = Vec::new();
        for _ in 0..3 {
            events.push(client.reply().await);
        }
        assert_eq!(
            events,
            [
                Reply::Event(Event::Radio {
                    state: RadioState::Taking
                }),
                Reply::Event(Event::Awdl {
                    interface_index: 42,
                    address: "02:00:00:00:00:01".into()
                }),
                Reply::Event(Event::Radio {
                    state: RadioState::Up
                }),
            ]
        );
        assert!(matches!(
            client.ask(r#"{"op":"reboot"}"#).await,
            Reply::Error {
                code: ErrorCode::BadRequest,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn closing_the_connection_drops_its_lease_and_long_lines_are_cut() {
        let fake = Arc::new(Fake::default());
        let service = Service::start(fake.clone(), Mode::OnDemand).await;
        let (client, server) = tokio::io::duplex(1 << 16);
        let served = tokio::spawn(serve(service.clone(), server));
        let mut client = Client::new(client);
        client.ask(r#"{"op":"hello","api":1}"#).await;
        let acquire = r#"{"op":"acquire","reason":"receive","lease_ms":60000}"#;
        assert_eq!(client.ask(acquire).await, Reply::Ok);
        assert_eq!(service.state(), RadioState::Up);
        assert_eq!(service.lease_count(), 1);
        client
            .write
            .write_all(&vec![b'x'; MAX_LINE * 3])
            .await
            .unwrap();
        let Reply::Error { message, .. } = client.reply().await else {
            panic!()
        };
        assert!(message.contains("too long"));
        served.await.unwrap();
        assert_eq!(service.lease_count(), 0);
    }
}
