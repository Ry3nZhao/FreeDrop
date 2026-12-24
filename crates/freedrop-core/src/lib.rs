//! FreeDrop core library.
//!
//! This crate contains everything that is independent of a concrete network
//! stack or user interface:
//!
//! * device identity ([`identity`]) and identifiers ([`id`]),
//! * the "my devices" group and one-time-code pairing ([`group`], [`pairing`]),
//! * the wire protocol ([`proto`]),
//! * privacy preserving discovery tokens ([`beacon`]),
//! * file name hygiene ([`sanitize`]) and visibility rules ([`visibility`]),
//! * the pluggable backend interfaces ([`backend`]),
//! * and the [`Node`] facade that front ends (CLI, desktop, mobile) drive.
//!
//! Concrete backends (mDNS discovery, QUIC transport) live in `freedrop-net`.

pub mod backend;
pub mod beacon;
pub mod clipboard;
pub mod error;
pub mod external;
pub mod group;
pub mod id;
pub mod identity;
pub mod intro;
pub mod link;
pub mod memory;
pub mod model;
pub mod node;
pub mod pairing;
pub mod proto;
pub mod sanitize;
pub mod secret;
pub mod store;
pub mod visibility;

mod util;

mod keyfile;
// DPAPI is reached through Win32 FFI; this is the only `unsafe` in the crate.
#[cfg(windows)]
#[allow(unsafe_code)]
mod dpapi;

pub use clipboard::{ClipboardBackend, ClipboardConfig, ClipboardState, ClipboardStatus};
pub use error::{Error, Result};
pub use id::{DeviceId, PublicKey, TransferId};
pub use identity::Identity;
pub use model::*;
pub use node::{Backends, Node, SendFile};
pub use store::{Profile, ProfileConfig};
pub use util::now_unix_ms;
