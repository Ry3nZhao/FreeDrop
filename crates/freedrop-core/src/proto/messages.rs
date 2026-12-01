//! Message definitions.
//!
//! Message bodies are CBOR maps keyed by field name. Receivers ignore fields
//! they do not know, so fields can be added without bumping the version.

use serde::{Deserialize, Serialize};

use super::codec::Message;
use crate::clipboard::OfferedKind;
use crate::group::GroupBundle;
use crate::model::{DeviceKind, ItemKind, Thumbnail};

/// Highest protocol version this build speaks.
pub const PROTOCOL_VERSION: u16 = 1;
/// Lowest protocol version this build still accepts.
pub const PROTOCOL_VERSION_MIN: u16 = 1;

/// Capability strings advertised in [`Hello::caps`].
pub mod caps {
    /// The peer runs clipboard sync (messages `0x0040..`).
    pub const CLIPBOARD: &str = "clipboard";
}

/// Application level close codes carried by the transport when a connection is
/// torn down on purpose.
pub mod close {
    /// Normal end of a session.
    pub const DONE: u32 = 0;
    /// The local user cancelled the operation running on this connection.
    pub const CANCELLED: u32 = 0x43;
    /// The peer violated the protocol.
    pub const PROTOCOL: u32 = 0x50;
}

/// Frame type codes.
pub mod kind {
    pub const HELLO: u16 = 0x0001;
    pub const ERROR: u16 = 0x0002;

    pub const PAIR_START: u16 = 0x0010;
    pub const PAIR_REPLY: u16 = 0x0011;
    pub const PAIR_CONFIRM: u16 = 0x0012;
    pub const PAIR_WELCOME: u16 = 0x0013;
    pub const PAIR_DONE: u16 = 0x0014;

    pub const GROUP_SYNC: u16 = 0x0020;
    pub const GROUP_SYNC_REPLY: u16 = 0x0021;

    pub const TRANSFER_OFFER: u16 = 0x0030;
    pub const TRANSFER_ANSWER: u16 = 0x0031;
    pub const TRANSFER_ENTRY: u16 = 0x0032;
    pub const TRANSFER_END: u16 = 0x0033;
    pub const TRANSFER_RESULT: u16 = 0x0034;

    /// "New clipboard content available" notification, sent on the control
    /// stream to paired devices that advertise the `clipboard` capability.
    pub const CLIPBOARD_ANNOUNCE: u16 = 0x0040;
    /// Request for announced clipboard content, first frame of a new stream.
    pub const CLIPBOARD_FETCH: u16 = 0x0041;
    /// Header preceding the clipboard payload.
    pub const CLIPBOARD_DATA: u16 = 0x0042;
}

/// Well-known values of [`ErrorMsg::code`].
pub mod errcode {
    pub const UNSUPPORTED: &str = "unsupported";
    pub const VERSION: &str = "version";
    pub const NOT_ACCEPTING: &str = "not_accepting";
    pub const NOT_PAIRING: &str = "not_pairing";
    pub const PAIRING_FAILED: &str = "pairing_failed";
    pub const UNKNOWN_GROUP: &str = "unknown_group";
    pub const BAD_REQUEST: &str = "bad_request";
    /// The requested clipboard content expired or was replaced.
    pub const GONE: &str = "gone";
}

macro_rules! message {
    ($ty:ty, $kind:expr) => {
        impl Message for $ty {
            const KIND: u16 = $kind;
        }
    };
}

/// First message in both directions on the control stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    /// Lowest protocol version the sender accepts.
    pub v_min: u16,
    /// Highest protocol version the sender speaks.
    pub v_max: u16,
    /// Human readable device name.
    pub name: String,
    pub kind: DeviceKind,
    /// Optional features, see [`caps`].
    #[serde(default)]
    pub caps: Vec<String>,
}
message!(Hello, kind::HELLO);

/// Generic failure reply; valid wherever a response is expected.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorMsg {
    pub code: String,
    #[serde(default)]
    pub message: String,
}
message!(ErrorMsg, kind::ERROR);

impl ErrorMsg {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        ErrorMsg {
            code: code.to_string(),
            message: message.into(),
        }
    }
}

// ---------------------------------------------------------------- pairing

/// Joiner -> host: SPAKE2 message of side A.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairStart {
    #[serde(with = "crate::util::bytes")]
    pub msg: Vec<u8>,
}
message!(PairStart, kind::PAIR_START);

/// Host -> joiner: SPAKE2 message of side B plus the host's key confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairReply {
    #[serde(with = "crate::util::bytes")]
    pub msg: Vec<u8>,
    #[serde(with = "crate::util::bytes")]
    pub confirm: Vec<u8>,
}
message!(PairReply, kind::PAIR_REPLY);

/// Joiner -> host: the joiner's key confirmation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairConfirm {
    #[serde(with = "crate::util::bytes")]
    pub confirm: Vec<u8>,
}
message!(PairConfirm, kind::PAIR_CONFIRM);

/// Host -> joiner: the group the joiner is now a member of.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairWelcome {
    pub group: GroupBundle,
}
message!(PairWelcome, kind::PAIR_WELCOME);

/// Joiner -> host: the group was stored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairDone {}
message!(PairDone, kind::PAIR_DONE);

// ------------------------------------------------------------- group sync

/// Initiator -> responder: the initiator's view of the group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSync {
    pub group: GroupBundle,
}
message!(GroupSync, kind::GROUP_SYNC);

/// Responder -> initiator: the merged view.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupSyncReply {
    /// False if the responder does not consider the initiator a member; the
    /// bundle then carries no secrets.
    pub member: bool,
    pub group: GroupBundle,
}
message!(GroupSyncReply, kind::GROUP_SYNC_REPLY);

// --------------------------------------------------------------- transfer

/// One top-level item of an offer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OfferItem {
    pub name: String,
    pub kind: ItemKind,
    pub size: u64,
    /// Number of regular files inside (1 for files and text).
    #[serde(default)]
    pub files: u64,
}

/// Sender -> receiver: what the sender would like to send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferOffer {
    #[serde(with = "crate::util::bytes")]
    pub id: [u8; 16],
    pub items: Vec<OfferItem>,
    /// Sum of all item sizes; the receiver refuses to accept more than this.
    pub total_size: u64,
    /// Beginning of the text when the offer is a text snippet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_preview: Option<String>,
    /// Small preview when the first item is an image.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumbnail: Option<Thumbnail>,
    /// Resume key: names this batch so that a receiver which kept part of an
    /// earlier, interrupted attempt can offer to continue it (see
    /// [`ResumePoint`]). Absent when the sender does not resume.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "crate::util::opt_bytes32"
    )]
    pub resume: Option<[u8; 32]>,
}
message!(TransferOffer, kind::TRANSFER_OFFER);

/// Receiver -> sender: the user's (or the trust policy's) decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferAnswer {
    pub accept: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// File content the receiver already holds from an interrupted attempt
    /// of the same batch. Only sent in reply to an offer with a resume key.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resume: Vec<ResumePoint>,
}
message!(TransferAnswer, kind::TRANSFER_ANSWER);

/// "I already hold the first `len` bytes of this file entry."
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumePoint {
    /// Entry key, derived from the item index and the path (PROTOCOL.md 7.6).
    #[serde(with = "crate::util::bytes")]
    pub key: [u8; 16],
    pub len: u64,
    /// BLAKE3 of those `len` bytes.
    #[serde(with = "crate::util::bytes")]
    pub hash: [u8; 32],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
    Text,
}

/// Sender -> receiver: header of one file system entry. For `file` and `text`
/// entries exactly `size` raw bytes follow on the stream.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferEntry {
    /// Index into [`TransferOffer::items`].
    pub item: u32,
    /// Path below the item root, one element per component. Empty for the
    /// entry of a file/text item itself.
    #[serde(default)]
    pub path: Vec<String>,
    pub kind: EntryKind,
    #[serde(default)]
    pub size: u64,
    /// Modification time, seconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mtime: Option<i64>,
    /// Resumed entry: the receiver keeps the first `offset` bytes it reported
    /// in a [`ResumePoint`], and only `size - offset` raw bytes follow.
    /// Absent means 0. Never sent to a receiver that reported nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<u64>,
}
message!(TransferEntry, kind::TRANSFER_ENTRY);

/// Sender -> receiver: everything was sent.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferEnd {
    /// BLAKE3 over every `TransferEntry` frame (as sent) and every content
    /// byte on the stream, in stream order.
    #[serde(with = "crate::util::bytes")]
    pub hash: [u8; 32],
    pub entries: u64,
    /// Content bytes on the stream; skipped prefixes of resumed entries do
    /// not count.
    pub bytes: u64,
}
message!(TransferEnd, kind::TRANSFER_END);

/// Receiver -> sender: outcome after verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
message!(TransferResult, kind::TRANSFER_RESULT);

// -------------------------------------------------------------- clipboard

/// Control stream, either direction: this device has new clipboard content.
/// An empty `kinds` list withdraws the sender's previous announcement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardAnnounce {
    #[serde(with = "crate::util::bytes")]
    pub id: [u8; 16],
    /// Available representations with their sizes; content is not included.
    #[serde(default)]
    pub kinds: Vec<OfferedKind>,
    /// When the content was copied, milliseconds since the Unix epoch.
    pub time: u64,
    /// How much longer the content can be fetched, in milliseconds.
    pub ttl_ms: u64,
}
message!(ClipboardAnnounce, kind::CLIPBOARD_ANNOUNCE);

/// Paster -> copier: send me this representation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardFetch {
    #[serde(with = "crate::util::bytes")]
    pub id: [u8; 16],
    pub mime: String,
}
message!(ClipboardFetch, kind::CLIPBOARD_FETCH);

/// Copier -> paster: header; exactly `size` raw bytes follow.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClipboardData {
    #[serde(with = "crate::util::bytes")]
    pub id: [u8; 16],
    pub mime: String,
    pub size: u64,
    /// BLAKE3 of the content.
    #[serde(with = "crate::util::bytes")]
    pub hash: [u8; 32],
}
message!(ClipboardData, kind::CLIPBOARD_DATA);

#[cfg(test)]
mod tests {
    use super::super::codec::Frame;
    use super::*;

    fn roundtrip<M: Message + PartialEq + std::fmt::Debug>(message: M) {
        let frame = Frame::encode(&message).unwrap();
        assert_eq!(frame.kind, M::KIND);
        let back: M = frame.decode().unwrap();
        assert_eq!(back, message);
    }

    #[test]
    fn every_message_roundtrips() {
        roundtrip(Hello {
            v_min: 1,
            v_max: 1,
            name: "Pixel".into(),
            kind: DeviceKind::Android,
            caps: vec![],
        });
        roundtrip(ErrorMsg::new(errcode::UNSUPPORTED, "nope"));
        roundtrip(PairStart { msg: vec![1; 33] });
        roundtrip(PairReply {
            msg: vec![2; 33],
            confirm: vec![3; 32],
        });
        roundtrip(PairConfirm {
            confirm: vec![4; 32],
        });
        roundtrip(PairDone {});
        roundtrip(TransferOffer {
            id: [9; 16],
            items: vec![
                OfferItem {
                    name: "holiday".into(),
                    kind: ItemKind::Folder,
                    size: 10,
                    files: 2,
                },
                OfferItem {
                    name: "note".into(),
                    kind: ItemKind::Text,
                    size: 5,
                    files: 1,
                },
            ],
            total_size: 15,
            text_preview: Some("hello".into()),
            thumbnail: Some(Thumbnail {
                mime: "image/jpeg".into(),
                data: vec![0xff, 0xd8, 0xff],
            }),
            resume: Some([3; 32]),
        });
        roundtrip(TransferAnswer {
            accept: false,
            reason: Some("declined".into()),
            resume: vec![],
        });
        roundtrip(TransferAnswer {
            accept: true,
            reason: None,
            resume: vec![ResumePoint {
                key: [1; 16],
                len: 1 << 35,
                hash: [2; 32],
            }],
        });
        roundtrip(TransferEntry {
            item: 0,
            path: vec!["sub".into(), "a.txt".into()],
            kind: EntryKind::File,
            size: 1 << 40,
            mtime: Some(-5),
            offset: None,
        });
        roundtrip(TransferEntry {
            item: 3,
            path: vec![],
            kind: EntryKind::File,
            size: 10,
            mtime: None,
            offset: Some(4),
        });
        roundtrip(TransferEnd {
            hash: [7; 32],
            entries: 3,
            bytes: 1 << 33,
        });
        roundtrip(TransferResult {
            ok: true,
            error: None,
        });
        roundtrip(ClipboardAnnounce {
            id: [5; 16],
            kinds: vec![
                OfferedKind {
                    mime: "text/plain;charset=utf-8".into(),
                    size: 12,
                },
                OfferedKind {
                    mime: "image/png".into(),
                    size: 1 << 22,
                },
            ],
            time: 1_800_000_000_000,
            ttl_ms: 120_000,
        });
        roundtrip(ClipboardAnnounce {
            id: [5; 16],
            kinds: vec![],
            time: 1,
            ttl_ms: 0,
        });
        roundtrip(ClipboardFetch {
            id: [5; 16],
            mime: "image/png".into(),
        });
        roundtrip(ClipboardData {
            id: [5; 16],
            mime: "image/png".into(),
            size: 99,
            hash: [8; 32],
        });
    }

    /// Version 1 peers decode the new messages with their old definitions,
    /// and the new definitions decode what version 1 peers send.
    #[test]
    fn resume_fields_are_compatible_with_version_1() {
        #[derive(Serialize, Deserialize)]
        struct V1Offer {
            #[serde(with = "crate::util::bytes")]
            id: [u8; 16],
            items: Vec<OfferItem>,
            total_size: u64,
        }
        #[derive(Serialize, Deserialize)]
        struct V1Answer {
            accept: bool,
        }
        #[derive(Serialize, Deserialize)]
        struct V1Entry {
            item: u32,
            path: Vec<String>,
            kind: EntryKind,
            size: u64,
        }
        fn body<T: Serialize>(value: &T) -> Vec<u8> {
            let mut out = Vec::new();
            ciborium::into_writer(value, &mut out).unwrap();
            out
        }
        fn old<T: serde::de::DeserializeOwned>(frame: &Frame) -> T {
            ciborium::from_reader(frame.body.as_slice()).unwrap()
        }

        let offer = Frame::encode(&TransferOffer {
            id: [1; 16],
            items: vec![],
            total_size: 0,
            text_preview: None,
            thumbnail: None,
            resume: Some([7; 32]),
        })
        .unwrap();
        let _: V1Offer = old(&offer);
        let answer = Frame::encode(&TransferAnswer {
            accept: true,
            reason: None,
            resume: vec![ResumePoint {
                key: [1; 16],
                len: 5,
                hash: [2; 32],
            }],
        })
        .unwrap();
        assert!(old::<V1Answer>(&answer).accept);

        let new: TransferOffer = Frame {
            kind: kind::TRANSFER_OFFER,
            body: body(&V1Offer {
                id: [1; 16],
                items: vec![],
                total_size: 0,
            }),
        }
        .decode()
        .unwrap();
        assert_eq!(new.resume, None);
        let new: TransferAnswer = Frame {
            kind: kind::TRANSFER_ANSWER,
            body: body(&V1Answer { accept: true }),
        }
        .decode()
        .unwrap();
        assert!(new.resume.is_empty());

        // An entry that is not resumed is encoded exactly as in version 1,
        // so the integrity hash over entry frames is unchanged too.
        let v1 = V1Entry {
            item: 0,
            path: vec!["a".into()],
            kind: EntryKind::File,
            size: 3,
        };
        let entry = TransferEntry {
            item: 0,
            path: vec!["a".into()],
            kind: EntryKind::File,
            size: 3,
            mtime: None,
            offset: None,
        };
        assert_eq!(Frame::encode(&entry).unwrap().body, body(&v1));
    }

    #[test]
    fn byte_fields_are_cbor_byte_strings() {
        let frame = Frame::encode(&PairConfirm {
            confirm: vec![0xAB; 4],
        })
        .unwrap();
        // map(1) "confirm" bytes(4) AB AB AB AB
        assert_eq!(
            &frame.body[frame.body.len() - 5..],
            &[0x44, 0xAB, 0xAB, 0xAB, 0xAB]
        );
    }

    #[test]
    fn fixed_size_byte_fields_reject_wrong_lengths() {
        #[derive(Serialize)]
        struct BadEnd {
            #[serde(with = "crate::util::bytes")]
            hash: Vec<u8>,
            entries: u64,
            bytes: u64,
        }
        let mut body = Vec::new();
        ciborium::into_writer(
            &BadEnd {
                hash: vec![1; 31],
                entries: 0,
                bytes: 0,
            },
            &mut body,
        )
        .unwrap();
        let frame = Frame {
            kind: kind::TRANSFER_END,
            body,
        };
        assert!(frame.decode::<TransferEnd>().is_err());
    }
}
