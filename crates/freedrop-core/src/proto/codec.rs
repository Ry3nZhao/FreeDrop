//! Frame encoding.
//!
//! ```text
//! +----------------+----------------+----------------------+
//! | length: u32 BE | type: u16 BE   | body: CBOR map       |
//! +----------------+----------------+----------------------+
//!   length = 2 + body length
//! ```

use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use super::messages::{ErrorMsg, kind};
use crate::{Error, Result};

/// Upper bound for `length`. Control messages are small; bulk data is sent as
/// raw stream bytes, never inside frames.
pub const MAX_FRAME_LEN: usize = 1024 * 1024;

/// A message with a fixed type code.
pub trait Message: Serialize + DeserializeOwned {
    const KIND: u16;
}

/// A frame whose body has not been interpreted yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub kind: u16,
    pub body: Vec<u8>,
}

impl Frame {
    /// Build a frame from a typed message.
    pub fn encode<M: Message>(message: &M) -> Result<Frame> {
        let mut body = Vec::new();
        ciborium::into_writer(message, &mut body)
            .map_err(|e| Error::protocol(format!("cannot encode message: {e}")))?;
        if body.len() + 2 > MAX_FRAME_LEN {
            return Err(Error::protocol("message too large for one frame"));
        }
        Ok(Frame {
            kind: M::KIND,
            body,
        })
    }

    /// Interpret the body as `M`. Fails if the type code does not match; an
    /// error frame from the peer is surfaced as [`Error::Remote`].
    pub fn decode<M: Message>(&self) -> Result<M> {
        if self.kind != M::KIND {
            if self.kind == kind::ERROR
                && let Ok(err) = ciborium::from_reader::<ErrorMsg, _>(self.body.as_slice())
            {
                return Err(Error::Remote {
                    code: err.code,
                    message: err.message,
                });
            }
            return Err(Error::protocol(format!(
                "unexpected message type 0x{:04x} (wanted 0x{:04x})",
                self.kind,
                M::KIND
            )));
        }
        ciborium::from_reader(self.body.as_slice())
            .map_err(|e| Error::protocol(format!("malformed message 0x{:04x}: {e}", self.kind)))
    }

    /// The exact bytes that go on the wire.
    pub fn to_wire(&self) -> Vec<u8> {
        let len = (self.body.len() + 2) as u32;
        let mut out = Vec::with_capacity(self.body.len() + 6);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&self.kind.to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }
}

/// Read one frame.
pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> Result<Frame> {
    let mut header = [0u8; 6];
    reader.read_exact(&mut header).await?;
    let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
    if !(2..=MAX_FRAME_LEN).contains(&len) {
        return Err(Error::protocol(format!("invalid frame length {len}")));
    }
    let kind = u16::from_be_bytes([header[4], header[5]]);
    let mut body = vec![0u8; len - 2];
    reader.read_exact(&mut body).await?;
    Ok(Frame { kind, body })
}

/// Write one frame and flush it.
pub async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    frame: &Frame,
) -> Result<()> {
    writer.write_all(&frame.to_wire()).await?;
    writer.flush().await?;
    Ok(())
}

/// Encode and send a typed message.
pub async fn send<W: AsyncWrite + Unpin + ?Sized, M: Message>(
    writer: &mut W,
    message: &M,
) -> Result<()> {
    write_frame(writer, &Frame::encode(message)?).await
}

/// Receive a frame and decode it as `M`.
pub async fn recv<R: AsyncRead + Unpin + ?Sized, M: Message>(reader: &mut R) -> Result<M> {
    read_frame(reader).await?.decode()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::messages::*;

    #[tokio::test]
    async fn frame_roundtrip_over_a_stream() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        let hello = Hello {
            v_min: 1,
            v_max: 3,
            name: "Büro-PC 桌面".into(),
            kind: crate::DeviceKind::Linux,
            caps: vec!["clipboard".into()],
        };
        send(&mut a, &hello).await.unwrap();
        let got: Hello = recv(&mut b).await.unwrap();
        assert_eq!(got, hello);
    }

    #[tokio::test]
    async fn wrong_type_is_rejected_and_errors_are_surfaced() {
        let (mut a, mut b) = tokio::io::duplex(64 * 1024);
        send(
            &mut a,
            &TransferAnswer {
                accept: true,
                reason: None,
                resume: vec![],
            },
        )
        .await
        .unwrap();
        let err = recv::<_, Hello>(&mut b).await.unwrap_err();
        assert!(matches!(err, Error::Protocol(_)));

        send(&mut a, &ErrorMsg::new("busy", "try later"))
            .await
            .unwrap();
        let err = recv::<_, Hello>(&mut b).await.unwrap_err();
        assert!(matches!(err, Error::Remote { ref code, .. } if code == "busy"));
    }

    #[tokio::test]
    async fn oversized_and_truncated_frames_fail() {
        let mut huge = Vec::new();
        huge.extend_from_slice(&((MAX_FRAME_LEN as u32) + 1).to_be_bytes());
        huge.extend_from_slice(&[0, 1]);
        assert!(read_frame(&mut huge.as_slice()).await.is_err());

        let mut wire = Frame::encode(&PairDone {}).unwrap().to_wire();
        wire.pop();
        assert!(read_frame(&mut wire.as_slice()).await.is_err());

        let tiny = [0u8, 0, 0, 1, 0, 1];
        assert!(read_frame(&mut tiny.as_slice()).await.is_err());
    }

    #[test]
    fn unknown_fields_are_ignored_for_forward_compatibility() {
        // A future peer adds a field to TransferAnswer.
        #[derive(serde::Serialize)]
        struct FutureAnswer {
            accept: bool,
            reason: Option<String>,
            resume_from: u64,
        }
        let mut body = Vec::new();
        ciborium::into_writer(
            &FutureAnswer {
                accept: true,
                reason: None,
                resume_from: 42,
            },
            &mut body,
        )
        .unwrap();
        let frame = Frame {
            kind: kind::TRANSFER_ANSWER,
            body,
        };
        let answer: TransferAnswer = frame.decode().unwrap();
        assert!(answer.accept);
    }

    #[test]
    fn wire_layout_is_stable() {
        let frame = Frame {
            kind: 0x0102,
            body: vec![0xa0],
        };
        assert_eq!(frame.to_wire(), vec![0, 0, 0, 3, 1, 2, 0xa0]);
    }
}
