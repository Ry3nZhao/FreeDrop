//! On-disk profile: identity key, settings and trust state.
//!
//! Layout of the data directory:
//!
//! ```text
//! identity.key   Ed25519 seed behind a fixed "FDIK" header, created on first
//!                start: DPAPI-encrypted for the current user on Windows,
//!                unencrypted (mode 0600) elsewhere; see `keyfile.rs`
//! settings.json  device name, download directory, feature switches
//! state.json     visibility, "my devices" group, known devices
//! lock           held while a node uses the directory
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::clipboard::ClipboardConfig;
use crate::group::GroupBundle;
use crate::id::DeviceId;
use crate::identity::Identity;
use crate::model::{DeviceKind, Settings, VisibilityState};
use crate::{Error, Result};

/// How to open a profile.
#[derive(Clone, Debug, Default)]
pub struct ProfileConfig {
    /// Data directory; the platform default is used when `None`.
    pub data_dir: Option<PathBuf>,
    /// Override (and persist) the device name.
    pub device_name: Option<String>,
    /// Override (and persist) the download directory.
    pub download_dir: Option<PathBuf>,
}

/// A device the user interacted with but did not pair.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownDevice {
    pub name: String,
    pub kind: DeviceKind,
    pub last_seen: u64,
}

/// Everything in `state.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersistedState {
    #[serde(default)]
    pub visibility: Option<VisibilityState>,
    #[serde(default)]
    pub group: Option<GroupBundle>,
    #[serde(default)]
    pub known: BTreeMap<DeviceId, KnownDevice>,
    /// Clipboard options; defaults apply when absent.
    #[serde(default)]
    pub clipboard: Option<ClipboardConfig>,
}

/// An opened data directory.
pub struct Profile {
    dir: PathBuf,
    identity: Arc<Identity>,
    settings: Settings,
    state: PersistedState,
    _lock: File,
}

impl Profile {
    /// Platform specific default location (`%APPDATA%\FreeDrop\data`,
    /// `~/.local/share/freedrop`, ...).
    pub fn default_data_dir() -> Result<PathBuf> {
        directories::ProjectDirs::from("", "", "FreeDrop")
            .map(|dirs| dirs.data_dir().to_path_buf())
            .ok_or_else(|| Error::Storage("cannot determine a data directory".into()))
    }

    /// Open (creating if necessary) the profile and take its lock.
    pub fn open(config: ProfileConfig) -> Result<Profile> {
        let dir = match config.data_dir {
            Some(dir) => dir,
            None => Self::default_data_dir()?,
        };
        fs::create_dir_all(&dir)?;
        restrict_dir(&dir);

        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("lock"))?;
        if lock.try_lock().is_err() {
            return Err(Error::Storage(format!(
                "{} is in use by another FreeDrop instance",
                dir.display()
            )));
        }

        let identity = Arc::new(Identity::load_or_create(&dir.join("identity.key"))?);

        let settings_path = dir.join("settings.json");
        let stored: Option<Settings> = read_json(&settings_path)?;
        let is_new = stored.is_none();
        let mut settings = stored.unwrap_or_else(default_settings);
        let mut dirty = is_new;
        if let Some(name) = config.device_name {
            let name = clean_device_name(&name)?;
            dirty |= settings.device_name != name;
            settings.device_name = name;
        }
        if let Some(download_dir) = config.download_dir {
            dirty |= settings.download_dir != download_dir;
            settings.download_dir = download_dir;
        }
        if dirty {
            write_json(&settings_path, &settings)?;
        }

        let state: PersistedState = read_json(&dir.join("state.json"))?.unwrap_or_default();

        Ok(Profile {
            dir,
            identity,
            settings,
            state,
            _lock: lock,
        })
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn state(&self) -> &PersistedState {
        &self.state
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        write_json(&self.dir.join("settings.json"), settings)
    }

    pub fn save_state(&self, state: &PersistedState) -> Result<()> {
        write_json(&self.dir.join("state.json"), state)
    }
}

/// Validate and tidy a user supplied device name.
pub fn clean_device_name(name: &str) -> Result<String> {
    let cleaned: String = name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string();
    if cleaned.is_empty() {
        return Err(Error::InvalidInput(
            "the device name must not be empty".into(),
        ));
    }
    if cleaned.len() > 63 {
        return Err(Error::InvalidInput(
            "the device name must be at most 63 bytes long".into(),
        ));
    }
    Ok(cleaned)
}

/// The name the system shows for this machine.
fn host_name() -> String {
    // macOS: the "Computer Name" from System Settings ("Ryen's MacBook
    // Pro"), which is what AirDrop shows too; the host name is a mangled
    // copy of it ending in `.local`.
    #[cfg(target_os = "macos")]
    if let Some(name) = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
    {
        return name;
    }
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    match host.strip_suffix(".local") {
        Some(short) if !short.is_empty() => short.to_string(),
        _ => host,
    }
}

fn default_settings() -> Settings {
    let host = host_name();
    let device_name = clean_device_name(&host).unwrap_or_else(|_| "FreeDrop device".to_string());
    let download_dir = directories::UserDirs::new()
        .and_then(|dirs| dirs.download_dir().map(Path::to_path_buf))
        .or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().join("Downloads")))
        .unwrap_or_else(|| PathBuf::from("."));
    Settings {
        device_name,
        download_dir,
        clipboard_sync: true,
        allow_legacy_peers: false,
    }
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw)
            .map(Some)
            .map_err(|e| Error::Storage(format!("{} is corrupt: {e}", path.display()))),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err.into()),
    }
}

/// Write atomically: a crash never leaves a half-written file behind.
fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let raw = serde_json::to_vec_pretty(value)
        .map_err(|e| Error::Storage(format!("cannot serialise {}: {e}", path.display())))?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut options = File::options();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        std::io::Write::write_all(&mut file, &raw)?;
        file.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Keep other local users out of the data directory where the platform makes
/// that easy. On Windows the directory inherits the per-user ACL of the
/// profile folder it lives in.
fn restrict_dir(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(dir: &Path) -> ProfileConfig {
        ProfileConfig {
            data_dir: Some(dir.to_path_buf()),
            ..ProfileConfig::default()
        }
    }

    #[test]
    fn profile_is_created_and_reloaded() {
        let dir = tempfile::tempdir().unwrap();
        let id = {
            let profile = Profile::open(ProfileConfig {
                device_name: Some("  Test Box ".into()),
                ..config(dir.path())
            })
            .unwrap();
            assert_eq!(profile.settings().device_name, "Test Box");
            profile.identity().device_id()
        };
        let again = Profile::open(config(dir.path())).unwrap();
        assert_eq!(again.identity().device_id(), id);
        assert_eq!(again.settings().device_name, "Test Box");
    }

    #[test]
    fn data_dir_is_locked_while_open() {
        let dir = tempfile::tempdir().unwrap();
        let first = Profile::open(config(dir.path())).unwrap();
        assert!(Profile::open(config(dir.path())).is_err());
        drop(first);
        assert!(Profile::open(config(dir.path())).is_ok());
    }

    #[test]
    fn older_devices_are_refused_unless_allowed() {
        assert!(!default_settings().allow_legacy_peers);
        // Settings saved by FreeDrop 1.1 have no such field.
        let old: Settings = serde_json::from_str(
            r#"{"device_name":"Box","download_dir":"/tmp","clipboard_sync":true}"#,
        )
        .unwrap();
        assert!(!old.allow_legacy_peers);
    }

    #[test]
    fn device_names_are_validated() {
        assert_eq!(clean_device_name(" a\tb\n").unwrap(), "ab");
        assert!(clean_device_name("  ").is_err());
        assert!(clean_device_name(&"x".repeat(64)).is_err());
    }
}
