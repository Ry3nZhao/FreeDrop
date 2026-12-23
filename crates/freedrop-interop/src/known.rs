//! External devices the user has received from before.
//!
//! Every module keeps its own list (`<state_dir>/known.json`). It decides
//! whether an offer is a first contact (the UI must ask) and whether the
//! user chose to auto-accept a device. For level B protocols the key is the
//! pinned certificate fingerprint; a known name showing up with a new key is
//! reported as a changed fingerprint.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownPeer {
    pub name: String,
    pub first_seen_ms: u64,
    #[serde(default)]
    pub auto_accept: bool,
}

/// What the list says about an offer's sender.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Contact {
    /// Never received from this device.
    First,
    /// Received before.
    Known { auto_accept: bool },
    /// Never seen under this key, but a known device has the same name:
    /// possibly the same device with a new certificate, possibly an impostor.
    KeyChanged,
}

pub struct KnownPeers {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, KnownPeer>>,
}

impl KnownPeers {
    /// Load from `path`; a missing or unreadable file gives an empty list.
    pub fn load(path: &Path) -> Self {
        let map = std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path: Some(path.to_path_buf()),
            map: Mutex::new(map),
        }
    }

    /// A list that is never written to disk (tests).
    pub fn in_memory() -> Self {
        Self {
            path: None,
            map: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn check(&self, key: &str, name: &str) -> Contact {
        let map = self.map.lock().unwrap();
        if let Some(peer) = map.get(key) {
            return Contact::Known {
                auto_accept: peer.auto_accept,
            };
        }
        if map.values().any(|p| p.name == name) {
            Contact::KeyChanged
        } else {
            Contact::First
        }
    }

    /// Remember a device the user accepted something from.
    pub fn remember(&self, key: &str, name: &str) {
        let mut map = self.map.lock().unwrap();
        map.entry(key.to_owned())
            .and_modify(|p| p.name = name.to_owned())
            .or_insert_with(|| KnownPeer {
                name: name.to_owned(),
                first_seen_ms: freedrop_core::now_unix_ms(),
                auto_accept: false,
            });
        self.save(&map);
    }

    pub fn set_auto_accept(&self, key: &str, auto_accept: bool) -> bool {
        let mut map = self.map.lock().unwrap();
        let Some(peer) = map.get_mut(key) else {
            return false;
        };
        peer.auto_accept = auto_accept;
        self.save(&map);
        true
    }

    pub fn forget(&self, key: &str) {
        let mut map = self.map.lock().unwrap();
        if map.remove(key).is_some() {
            self.save(&map);
        }
    }

    pub fn list(&self) -> BTreeMap<String, KnownPeer> {
        self.map.lock().unwrap().clone()
    }

    fn save(&self, map: &BTreeMap<String, KnownPeer>) {
        let Some(path) = &self.path else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            std::fs::write(&tmp, serde_json::to_vec_pretty(map)?)?;
            std::fs::rename(&tmp, path)
        };
        if let Err(err) = write() {
            tracing::warn!("cannot save {}: {err}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_known_and_changed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("known.json");
        let known = KnownPeers::load(&path);
        assert_eq!(known.check("AA", "Phone"), Contact::First);
        known.remember("AA", "Phone");
        assert_eq!(
            known.check("AA", "Phone"),
            Contact::Known { auto_accept: false }
        );
        assert_eq!(known.check("BB", "Phone"), Contact::KeyChanged);
        assert!(known.set_auto_accept("AA", true));
        let reloaded = KnownPeers::load(&path);
        assert_eq!(
            reloaded.check("AA", "Phone"),
            Contact::Known { auto_accept: true }
        );
        reloaded.forget("AA");
        assert_eq!(reloaded.check("AA", "Phone"), Contact::First);
    }
}
