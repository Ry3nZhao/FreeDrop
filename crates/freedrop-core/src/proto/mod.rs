//! The FreeDrop wire protocol.
//!
//! See `docs/PROTOCOL.md` for the normative description. In short: every
//! message is a length-prefixed frame carrying a 16-bit type code and a CBOR
//! map, sent over a reliable, encrypted, mutually authenticated stream.

pub mod codec;
pub mod messages;

pub use codec::{Frame, MAX_FRAME_LEN, Message, read_frame, recv, send, write_frame};
pub use messages::*;
