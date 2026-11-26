//! Android backend.
//!
//! The Bluetooth API of Android is a Java API, so the radio itself lives in
//! the application (Kotlin, reached through JNI) and this crate only sees it
//! as a [`Radio`]. The application installs it once, before the node is
//! started; everything else is [`BridgedDiscovery`].

use std::sync::{Arc, OnceLock};

use freedrop_core::{Error, Result};

use crate::bridge::{BridgedDiscovery, Radio};

pub use crate::bridge::BridgedDiscovery as BleDiscovery;

static RADIO: OnceLock<Arc<dyn Radio>> = OnceLock::new();

/// Hand over the application's radio. Only the first call has an effect;
/// returns whether this was it.
pub fn install_radio(radio: Arc<dyn Radio>) -> bool {
    RADIO.set(radio).is_ok()
}

impl BridgedDiscovery {
    /// Prepare the backend on the installed radio. Fails if the application
    /// did not install one (see [`install_radio`]).
    pub fn new() -> Result<Self> {
        match RADIO.get() {
            Some(radio) => Ok(Self::with_radio(radio.clone())),
            None => Err(Error::Discovery(
                "Bluetooth LE discovery needs a radio supplied by the application".into(),
            )),
        }
    }
}
