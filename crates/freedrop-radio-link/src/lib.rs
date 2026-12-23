//! `radio_link`: the pipe protocol between FreeDrop's AWDL service and a
//! user-mode Wi-Fi radio process. See `docs/AIRDROP.md`, section 4.2.
//!
//! The radio processes (from nekodrop and winawdl, GPL-2.0) run on their own
//! and speak this protocol over a named pipe; nothing of theirs is linked
//! into FreeDrop. The protocol is version 3 of `radio/radio_link.h` in
//! raph559/winawdl, which is MIT licensed so that both sides may use it;
//! this crate is a Rust implementation of that definition.
//!
//! Every message is a little-endian header `type: u16, reserved: u16,
//! length: u32` followed by `length` payload bytes, at most
//! [`MAX_PAYLOAD`].

use std::io;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The version this crate speaks.
pub const VERSION: u32 = 3;
/// Largest payload either side sends.
pub const MAX_PAYLOAD: usize = 16384;
/// Pipe name the winawdl radio listens on; nekodrop's radios use the same
/// protocol under their own names, so callers pass the name explicitly.
pub const WINAWDL_PIPE_NAME: &str = r"\\.\pipe\winawdl-radio";

const HEADER_LEN: usize = 8;

const T_HELLO: u16 = 1;
const T_RX: u16 = 2;
const T_TX: u16 = 3;
const T_SET_CHANNEL: u16 = 4;
const T_SET_BSSID_FILTER: u16 = 5;
const T_SET_ADDRESS: u16 = 6;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("radio link I/O: {0}")]
    Io(#[from] io::Error),
    #[error("radio link message of {0} bytes is larger than allowed")]
    TooLarge(usize),
    #[error("malformed radio link message (type {kind}, {len} bytes)")]
    Malformed { kind: u16, len: usize },
    #[error("radio speaks radio_link version {0}, expected {VERSION}")]
    Version(u32),
    #[error("radio did not greet first")]
    NoHello,
    #[error("radio closed the link")]
    Closed,
}

pub type Result<T> = std::result::Result<T, Error>;

/// What the radio reports when a client connects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub version: u32,
    /// Current channel number.
    pub channel: u8,
    /// Bandwidth the radio receives: 20, 40 or 80 MHz.
    pub width_mhz: u8,
}

/// One message on the link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Message {
    /// Radio → client, once on connect.
    Hello(Hello),
    /// Radio → client: radiotap header, then an 802.11 frame.
    Rx(Vec<u8>),
    /// Client → radio: radiotap header, then an 802.11 frame without FCS.
    Tx(Vec<u8>),
    /// Client → radio: tune to this channel number.
    SetChannel(u8),
    /// Client → radio: forward only frames whose third address is this;
    /// all zeros forwards everything.
    SetBssidFilter([u8; 6]),
    /// Client → radio: the address the client's frames come from, which the
    /// radio acknowledges frames for.
    SetAddress([u8; 6]),
    /// A type this version does not know; kept so newer radios still work.
    Unknown { kind: u16, payload: Vec<u8> },
}

impl Message {
    /// The wire form: header and payload.
    pub fn encode(&self) -> Result<Vec<u8>> {
        let (kind, payload): (u16, std::borrow::Cow<'_, [u8]>) = match self {
            Message::Hello(hello) => {
                let mut p = Vec::with_capacity(8);
                p.extend_from_slice(&hello.version.to_le_bytes());
                p.push(hello.channel);
                p.push(hello.width_mhz);
                p.extend_from_slice(&[0, 0]);
                (T_HELLO, p.into())
            }
            Message::Rx(frame) => (T_RX, frame.as_slice().into()),
            Message::Tx(frame) => (T_TX, frame.as_slice().into()),
            Message::SetChannel(channel) => (T_SET_CHANNEL, vec![*channel].into()),
            Message::SetBssidFilter(bssid) => (T_SET_BSSID_FILTER, bssid.as_slice().into()),
            Message::SetAddress(address) => (T_SET_ADDRESS, address.as_slice().into()),
            Message::Unknown { kind, payload } => (*kind, payload.as_slice().into()),
        };
        if payload.len() > MAX_PAYLOAD {
            return Err(Error::TooLarge(payload.len()));
        }
        let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
        out.extend_from_slice(&kind.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&payload);
        Ok(out)
    }

    /// Interpret one payload of the given type.
    pub fn decode(kind: u16, payload: Vec<u8>) -> Result<Message> {
        let malformed = |payload: &[u8]| Error::Malformed {
            kind,
            len: payload.len(),
        };
        Ok(match kind {
            T_HELLO => {
                // Later versions may append fields; the first six bytes are fixed.
                if payload.len() < 6 {
                    return Err(malformed(&payload));
                }
                Message::Hello(Hello {
                    version: u32::from_le_bytes(payload[..4].try_into().unwrap()),
                    channel: payload[4],
                    width_mhz: payload[5],
                })
            }
            T_RX => Message::Rx(payload),
            T_TX => Message::Tx(payload),
            T_SET_CHANNEL => match payload.as_slice() {
                [channel] => Message::SetChannel(*channel),
                _ => return Err(malformed(&payload)),
            },
            T_SET_BSSID_FILTER => Message::SetBssidFilter(
                payload
                    .as_slice()
                    .try_into()
                    .map_err(|_| malformed(&payload))?,
            ),
            T_SET_ADDRESS => Message::SetAddress(
                payload
                    .as_slice()
                    .try_into()
                    .map_err(|_| malformed(&payload))?,
            ),
            kind => Message::Unknown { kind, payload },
        })
    }
}

/// Read one message. `Ok(None)` at a clean end of stream between messages.
pub async fn read_message<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Option<Message>> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        let n = reader.read(&mut header[filled..]).await?;
        if n == 0 {
            return if filled == 0 {
                Ok(None)
            } else {
                Err(Error::Io(io::ErrorKind::UnexpectedEof.into()))
            };
        }
        filled += n;
    }
    let kind = u16::from_le_bytes([header[0], header[1]]);
    let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        return Err(Error::TooLarge(len));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Message::decode(kind, payload).map(Some)
}

/// Write one message and flush it.
pub async fn write_message<W: AsyncWrite + Unpin>(writer: &mut W, message: &Message) -> Result<()> {
    writer.write_all(&message.encode()?).await?;
    writer.flush().await?;
    Ok(())
}

/// The client side of a link: waits for the radio's greeting, then
/// exchanges frames.
pub struct RadioLink<S> {
    stream: S,
    hello: Hello,
}

impl<S: AsyncRead + AsyncWrite + Unpin> RadioLink<S> {
    /// Take over a connected stream and wait up to `timeout` for the
    /// radio's [`Hello`]. Fails unless it speaks [`VERSION`].
    pub async fn handshake(mut stream: S, timeout: Duration) -> Result<Self> {
        let first = tokio::time::timeout(timeout, read_message(&mut stream))
            .await
            .map_err(|_| Error::NoHello)??;
        match first {
            Some(Message::Hello(hello)) if hello.version == VERSION => {
                Ok(RadioLink { stream, hello })
            }
            Some(Message::Hello(hello)) => Err(Error::Version(hello.version)),
            Some(_) => Err(Error::NoHello),
            None => Err(Error::Closed),
        }
    }

    pub fn hello(&self) -> Hello {
        self.hello
    }

    pub async fn send(&mut self, message: &Message) -> Result<()> {
        write_message(&mut self.stream, message).await
    }

    /// The next message from the radio; [`Error::Closed`] once it hangs up.
    pub async fn recv(&mut self) -> Result<Message> {
        read_message(&mut self.stream).await?.ok_or(Error::Closed)
    }

    /// Split into independent halves for a reader task and a writer task.
    pub fn split(self) -> (Hello, tokio::io::ReadHalf<S>, tokio::io::WriteHalf<S>) {
        let (read, write) = tokio::io::split(self.stream);
        (self.hello, read, write)
    }
}

/// Connect to a radio process's named pipe, retrying while it is busy or not
/// listening yet, for up to `timeout`.
#[cfg(windows)]
pub async fn connect_pipe(
    name: &str,
    timeout: Duration,
) -> Result<RadioLink<tokio::net::windows::named_pipe::NamedPipeClient>> {
    use tokio::net::windows::named_pipe::ClientOptions;
    // winerror.h
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    const ERROR_PIPE_BUSY: i32 = 231;

    let deadline = tokio::time::Instant::now() + timeout;
    let client = loop {
        match ClientOptions::new().open(name) {
            Ok(client) => break client,
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(ERROR_PIPE_BUSY) | Some(ERROR_FILE_NOT_FOUND)
                ) && tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(err) => return Err(err.into()),
        }
    };
    let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
    RadioLink::handshake(client, remaining.max(Duration::from_millis(500))).await
}

/// Radiotap helpers for the frames carried in [`Message::Rx`] and
/// [`Message::Tx`].
pub mod radiotap {
    /// The smallest valid radiotap header: version 0, no fields. The radio
    /// chooses rate and power for frames sent with it.
    pub const EMPTY: [u8; 8] = [0, 0, 8, 0, 0, 0, 0, 0];

    /// Split a captured buffer into radiotap header and 802.11 frame.
    pub fn split(buffer: &[u8]) -> Option<(&[u8], &[u8])> {
        if buffer.len() < 8 || buffer[0] != 0 {
            return None;
        }
        let len = u16::from_le_bytes([buffer[2], buffer[3]]) as usize;
        (len >= 8 && len <= buffer.len()).then(|| buffer.split_at(len))
    }

    /// An 802.11 frame behind [`EMPTY`], ready for [`super::Message::Tx`].
    pub fn wrap(frame: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(EMPTY.len() + frame.len());
        out.extend_from_slice(&EMPTY);
        out.extend_from_slice(frame);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_matches_the_c_layout() {
        let wire = Message::Hello(Hello {
            version: 3,
            channel: 149,
            width_mhz: 80,
        })
        .encode()
        .unwrap();
        // struct radio_link_header { u16 type; u16 reserved; u32 length; }
        // struct radio_link_hello { u32 version; u8 channel; u8 width_mhz; u8 reserved[2]; }
        assert_eq!(wire, [1, 0, 0, 0, 8, 0, 0, 0, 3, 0, 0, 0, 149, 80, 0, 0]);
    }

    #[test]
    fn every_message_round_trips() {
        let messages = [
            Message::Hello(Hello {
                version: 3,
                channel: 6,
                width_mhz: 20,
            }),
            Message::Rx(vec![1, 2, 3]),
            Message::Tx(radiotap::wrap(&[0xd0, 0])),
            Message::SetChannel(44),
            Message::SetBssidFilter([0x00, 0x25, 0x00, 0xff, 0x94, 0x73]),
            Message::SetAddress([2, 1, 2, 3, 4, 5]),
            Message::Unknown {
                kind: 99,
                payload: vec![7; 5],
            },
        ];
        for message in messages {
            let wire = message.encode().unwrap();
            let kind = u16::from_le_bytes([wire[0], wire[1]]);
            let decoded = Message::decode(kind, wire[8..].to_vec()).unwrap();
            assert_eq!(decoded, message);
        }
    }

    #[test]
    fn bad_payloads_are_refused() {
        assert!(Message::Tx(vec![0; MAX_PAYLOAD + 1]).encode().is_err());
        assert!(Message::decode(T_SET_CHANNEL, vec![]).is_err());
        assert!(Message::decode(T_SET_ADDRESS, vec![1, 2, 3]).is_err());
        assert!(Message::decode(T_HELLO, vec![3, 0, 0]).is_err());
    }

    #[test]
    fn radiotap_split() {
        let buffer = radiotap::wrap(&[0x08, 0x02, 0xaa]);
        let (header, frame) = radiotap::split(&buffer).unwrap();
        assert_eq!(header.len(), 8);
        assert_eq!(frame, [0x08, 0x02, 0xaa]);
        assert!(radiotap::split(&[0, 0, 200, 0, 0, 0, 0, 0]).is_none());
        assert!(radiotap::split(&[1, 0, 8, 0, 0, 0, 0, 0]).is_none());
    }

    #[tokio::test]
    async fn a_client_talks_to_a_fake_radio() {
        let (client, mut radio) = tokio::io::duplex(64 * 1024);
        let radio_task = tokio::spawn(async move {
            write_message(
                &mut radio,
                &Message::Hello(Hello {
                    version: VERSION,
                    channel: 6,
                    width_mhz: 20,
                }),
            )
            .await
            .unwrap();
            // Expect the client's setup, then answer with one received frame.
            let mut got = Vec::new();
            for _ in 0..3 {
                got.push(read_message(&mut radio).await.unwrap().unwrap());
            }
            write_message(&mut radio, &Message::Rx(radiotap::wrap(&[0xd0, 0x00])))
                .await
                .unwrap();
            got
        });

        let mut link = RadioLink::handshake(client, Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(link.hello().channel, 6);
        link.send(&Message::SetAddress([2, 0, 0, 0, 0, 1]))
            .await
            .unwrap();
        link.send(&Message::SetChannel(149)).await.unwrap();
        link.send(&Message::Tx(radiotap::wrap(&[0xd0, 0x00, 1])))
            .await
            .unwrap();
        let rx = link.recv().await.unwrap();
        assert_eq!(rx, Message::Rx(radiotap::wrap(&[0xd0, 0x00])));

        let got = radio_task.await.unwrap();
        assert_eq!(got[0], Message::SetAddress([2, 0, 0, 0, 0, 1]));
        assert_eq!(got[1], Message::SetChannel(149));
        assert!(matches!(&got[2], Message::Tx(frame) if frame.len() == 11));
    }

    #[tokio::test]
    async fn an_old_radio_is_refused() {
        let (client, mut radio) = tokio::io::duplex(1024);
        write_message(
            &mut radio,
            &Message::Hello(Hello {
                version: 2,
                channel: 6,
                width_mhz: 20,
            }),
        )
        .await
        .unwrap();
        let err = RadioLink::handshake(client, Duration::from_secs(1))
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Error::Version(2)));
    }

    #[tokio::test]
    async fn a_silent_radio_times_out() {
        let (client, _radio) = tokio::io::duplex(1024);
        let err = RadioLink::handshake(client, Duration::from_millis(50))
            .await
            .err()
            .unwrap();
        assert!(matches!(err, Error::NoHello));
    }

    #[tokio::test]
    async fn a_truncated_message_is_an_error() {
        let (mut client, mut radio) = tokio::io::duplex(1024);
        tokio::io::AsyncWriteExt::write_all(&mut radio, &[2, 0, 0, 0, 10, 0, 0, 0, 1, 2])
            .await
            .unwrap();
        drop(radio);
        assert!(read_message(&mut client).await.is_err());
    }
}
