//! The FreeDrop keyboard's core (docs/IME-DESIGN.md, architecture R1): everything but what Android
//! insists on doing in Java. The Kotlin shell forwards events and gets back frames of edits and
//! drawing (docs/IME-BRIDGE.md); this crate has no Android or JNI dependency and runs its tests on
//! the desktop.
//!
//! Nothing here touches the network or logs what is typed.

pub mod clip;
pub mod config;
pub mod draw;
pub mod emoji;
pub mod frame;
pub mod keyboard;
pub mod layout;
pub mod strings;
pub mod touch;
pub mod variants;

pub use frame::{Action, Frame, VERSION};
pub use keyboard::{Keyboard, Window};
