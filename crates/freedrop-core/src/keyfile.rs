//! On-disk encoding of the identity seed (`identity.key`).
//!
//! The format is fixed and the same on every platform:
//!
//! ```text
//! "FDIK" | version (1 byte, = 1) | scheme (1 byte) | payload
//! ```
//!
//! | scheme | payload | written on |
//! |--------|---------|------------|
//! | `0` | the raw 32 byte Ed25519 seed (file mode `0600`) | Linux, Android and other non-Windows platforms |
//! | `1` | Windows DPAPI blob, current-user scope | Windows |
//!
//! Each platform reads only the scheme it writes. New protection methods
//! (for example Android Keystore) get a new scheme number; the header itself
//! does not change.
//!
//! Early builds wrote the bare 32 byte seed with no header. Such a file is
//! still read, and rewritten in place in this platform's scheme so that the
//! device keeps its identity and its pairings; if the rewrite fails the seed
//! is used as read and the rewrite is tried again at the next start.
//!
//! Anything else is an error that tells the user to delete the file and pair
//! again. FreeDrop never replaces an unreadable key with a fresh identity on
//! its own, because that would silently break every pairing.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use zeroize::Zeroizing;

use crate::util::random_bytes;
use crate::{Error, Result};

const SEED_LEN: usize = 32;
const MAGIC: &[u8; 4] = b"FDIK";
const VERSION: u8 = 1;
const HEADER_LEN: usize = MAGIC.len() + 2;
/// The seed itself, protected only by file permissions.
const SCHEME_PLAIN: u8 = 0;
/// Windows DPAPI, current-user scope.
const SCHEME_DPAPI_USER: u8 = 1;

/// The scheme this platform writes and accepts.
#[cfg(windows)]
const NATIVE_SCHEME: u8 = SCHEME_DPAPI_USER;
#[cfg(not(windows))]
const NATIVE_SCHEME: u8 = SCHEME_PLAIN;

/// Appended to every "cannot read the key" error.
const RESET_HINT: &str = "FreeDrop will not replace it automatically. Delete the file to \
                          start over with a new device identity; paired devices must then \
                          pair again.";

type Seed = Zeroizing<[u8; SEED_LEN]>;

/// Read the seed stored at `path`; `Ok(None)` when there is no file yet.
pub(crate) fn load(path: &Path) -> Result<Option<Seed>> {
    let raw = match fs::read(path) {
        Ok(raw) => Zeroizing::new(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    if raw.len() == SEED_LEN {
        return Ok(Some(migrate(&raw, path)));
    }
    let payload = parse_header(&raw, path)?;
    decode(payload, path).map(Some)
}

/// A bare seed from an early build: keep it, and store it in this
/// platform's scheme for next time.
fn migrate(raw: &[u8], path: &Path) -> Seed {
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    seed.copy_from_slice(raw);
    match store(path, &seed) {
        Ok(()) => tracing::info!(
            "identity key {} converted from the early bare-seed format",
            path.display()
        ),
        Err(err) => tracing::warn!(
            "identity key {} is in the early bare-seed format and could not be \
             rewritten ({err}); using it as it is",
            path.display()
        ),
    }
    seed
}

/// Generate a new seed and store it at `path` in this platform's scheme.
pub(crate) fn create(path: &Path) -> Result<Seed> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seed = Zeroizing::new(random_bytes::<SEED_LEN>());
    store(path, &seed)?;
    Ok(seed)
}

/// Write `seed` to `path` in this platform's scheme, replacing the file
/// atomically.
fn store(path: &Path, seed: &Seed) -> Result<()> {
    let payload = encode(seed, path)?;
    let mut contents = Zeroizing::new(Vec::with_capacity(HEADER_LEN + payload.len()));
    contents.extend_from_slice(MAGIC);
    contents.push(VERSION);
    contents.push(NATIVE_SCHEME);
    contents.extend_from_slice(&payload);
    write_atomic(path, &contents)
}

fn unreadable(path: &Path, why: impl std::fmt::Display) -> Error {
    Error::Storage(format!(
        "cannot read the identity key {}: {why}. {RESET_HINT}",
        path.display()
    ))
}

/// Check the header and return the payload of a native-scheme file.
fn parse_header<'a>(raw: &'a [u8], path: &Path) -> Result<&'a [u8]> {
    if raw.len() <= HEADER_LEN || !raw.starts_with(MAGIC) {
        return Err(unreadable(
            path,
            format_args!(
                "it is not in the FreeDrop identity key format ({} bytes)",
                raw.len()
            ),
        ));
    }
    let version = raw[MAGIC.len()];
    if version != VERSION {
        return Err(unreadable(
            path,
            format_args!("it uses format version {version}, which this build does not know"),
        ));
    }
    let scheme = raw[MAGIC.len() + 1];
    if scheme != NATIVE_SCHEME {
        let why = match scheme {
            SCHEME_PLAIN => "it holds an unencrypted key, which is not accepted on Windows",
            SCHEME_DPAPI_USER => {
                "it is encrypted with Windows DPAPI and can only be opened on Windows"
            }
            _ => "it uses an unknown key protection scheme",
        };
        return Err(unreadable(path, why));
    }
    Ok(&raw[HEADER_LEN..])
}

#[cfg(windows)]
fn encode(seed: &Seed, path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    crate::dpapi::protect(seed.as_slice())
        .map(Zeroizing::new)
        .map_err(|err| {
            Error::Storage(format!(
                "cannot protect {} with Windows DPAPI: {err}",
                path.display()
            ))
        })
}

#[cfg(not(windows))]
fn encode(seed: &Seed, _path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(seed.to_vec()))
}

#[cfg(windows)]
fn decode(payload: &[u8], path: &Path) -> Result<Seed> {
    let plain = crate::dpapi::unprotect(payload).map_err(|err| {
        unreadable(
            path,
            format_args!(
                "Windows DPAPI cannot decrypt it ({err}); it can only be opened by the \
                 Windows user account that created it, on the same machine, or it is damaged"
            ),
        )
    })?;
    seed_from(&plain, path)
}

#[cfg(not(windows))]
fn decode(payload: &[u8], path: &Path) -> Result<Seed> {
    seed_from(payload, path)
}

fn seed_from(bytes: &[u8], path: &Path) -> Result<Seed> {
    if bytes.len() != SEED_LEN {
        return Err(unreadable(
            path,
            format_args!(
                "the key is {} bytes instead of {SEED_LEN}; the file is damaged",
                bytes.len()
            ),
        ));
    }
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    seed.copy_from_slice(bytes);
    Ok(seed)
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Write to a sibling temporary file, flush it, then rename it over `path`,
/// so a crash never leaves a half-written key behind.
fn write_atomic(path: &Path, contents: &[u8]) -> Result<()> {
    let tmp = tmp_path(path);
    let result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(contents)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_path() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("identity.key");
        (dir, path)
    }

    fn with_header(scheme: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&[VERSION, scheme]);
        out.extend_from_slice(payload);
        out
    }

    /// `load` must fail with a storage error that tells the user what to
    /// do, and must leave the file exactly as it was.
    fn assert_rejected(path: &Path, contents: &[u8], what: &str) -> String {
        fs::write(path, contents).unwrap();
        let Err(err) = load(path) else {
            panic!("{what}: accepted");
        };
        assert!(matches!(err, Error::Storage(_)), "{what}: {err}");
        let msg = err.to_string();
        assert!(msg.contains("Delete the file"), "{what}: {msg}");
        assert_eq!(fs::read(path).unwrap(), contents, "{what}: file changed");
        msg
    }

    #[test]
    fn missing_file_is_none() {
        let (_dir, path) = key_path();
        assert!(load(&path).unwrap().is_none());
    }

    #[test]
    fn created_key_reloads() {
        let (_dir, path) = key_path();
        let seed = create(&path).unwrap();
        assert_eq!(*load(&path).unwrap().unwrap(), *seed);
        assert!(!tmp_path(&path).exists());
    }

    #[test]
    fn written_file_has_the_fixed_header() {
        let (_dir, path) = key_path();
        let seed = create(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[..HEADER_LEN], &with_header(NATIVE_SCHEME, &[])[..]);
        if cfg!(windows) {
            assert!(raw.len() > HEADER_LEN + SEED_LEN);
            assert!(!raw.windows(SEED_LEN).any(|w| w == seed.as_slice()));
        } else {
            assert_eq!(&raw[HEADER_LEN..], seed.as_slice());
        }
    }

    #[test]
    fn bare_seed_from_early_builds_is_migrated() {
        let (_dir, path) = key_path();
        let old = random_bytes::<SEED_LEN>();
        fs::write(&path, old).unwrap();

        // Same seed, so the same identity and the pairings still hold.
        assert_eq!(*load(&path).unwrap().unwrap(), old);
        let raw = fs::read(&path).unwrap();
        assert_eq!(&raw[..HEADER_LEN], &with_header(NATIVE_SCHEME, &[])[..]);
        if cfg!(windows) {
            assert!(!raw.windows(SEED_LEN).any(|w| w == old));
        }
        assert!(!tmp_path(&path).exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Read again: now in the new format, still the same seed.
        assert_eq!(*load(&path).unwrap().unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), raw);
    }

    #[test]
    fn bare_seed_is_used_when_it_cannot_be_rewritten() {
        let (dir, path) = key_path();
        let old = random_bytes::<SEED_LEN>();
        fs::write(&path, old).unwrap();
        // The temporary file cannot be created: a directory is in its way.
        fs::create_dir(tmp_path(&path)).unwrap();
        assert_eq!(*load(&path).unwrap().unwrap(), old);
        assert_eq!(fs::read(&path).unwrap(), old);
        drop(dir);
    }

    #[test]
    fn stale_temporary_file_does_not_block_writes() {
        let (_dir, path) = key_path();
        fs::write(tmp_path(&path), b"left over from a crash").unwrap();
        let seed = create(&path).unwrap();
        assert_eq!(*load(&path).unwrap().unwrap(), *seed);
        assert!(!tmp_path(&path).exists());
    }

    #[test]
    fn malformed_files_are_rejected_and_kept() {
        let (_dir, path) = key_path();
        let mut unknown_version = with_header(NATIVE_SCHEME, &[1, 2, 3]);
        unknown_version[MAGIC.len()] = 9;
        let cases: [(&str, Vec<u8>); 7] = [
            ("empty", Vec::new()),
            ("short", vec![7; 31]),
            ("one byte more than a bare seed", vec![7; 33]),
            ("long without header", vec![7; 64]),
            ("header only", with_header(NATIVE_SCHEME, &[])),
            ("unknown version", unknown_version),
            ("unknown scheme", with_header(200, &[1, 2, 3])),
        ];
        for (name, contents) in cases {
            assert_rejected(&path, &contents, name);
        }
    }

    #[test]
    fn foreign_scheme_is_rejected() {
        let (_dir, path) = key_path();
        let msg = if cfg!(windows) {
            assert_rejected(&path, &with_header(SCHEME_PLAIN, &[7; 32]), "plain")
        } else {
            assert_rejected(&path, &with_header(SCHEME_DPAPI_USER, &[7; 200]), "dpapi")
        };
        assert!(msg.contains("Windows"), "{msg}");
    }

    #[test]
    fn damaged_payload_is_rejected() {
        let (_dir, path) = key_path();
        // A plain payload of the wrong length; on Windows a blob DPAPI
        // cannot decrypt.
        let msg = assert_rejected(&path, &with_header(NATIVE_SCHEME, &[0x5a; 40]), "damaged");
        if cfg!(windows) {
            assert!(msg.contains("DPAPI"), "{msg}");
        } else {
            assert!(msg.contains("damaged"), "{msg}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn tampered_protected_key_is_rejected() {
        let (_dir, path) = key_path();
        create(&path).unwrap();
        let mut raw = fs::read(&path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        let msg = assert_rejected(&path, &raw, "tampered");
        assert!(msg.contains("DPAPI"), "{msg}");
    }
}
