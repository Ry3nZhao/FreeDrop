//! On-disk encoding of the identity seed (`identity.key`).
//!
//! Two encodings exist:
//!
//! ```text
//! plain      the raw 32 byte Ed25519 seed, nothing else
//! protected  "FDIK" | version (1 byte) | scheme (1 byte) | opaque blob
//! ```
//!
//! The only scheme so far is `1`: Windows DPAPI in current-user scope
//! (`CryptProtectData`). Windows writes the protected form; other platforms
//! keep the plain form and rely on the `0600` file mode. A protected file is
//! always longer than 32 bytes, so the length alone tells the two apart.
//!
//! On Windows a plain file (written by an older build) is converted to the
//! protected form the first time it is read. The new file is written next to
//! the old one and renamed over it, so a failure at any point leaves either
//! the old or the new file, never neither; if the conversion fails the plain
//! key keeps working and the conversion is retried at the next start.
//!
//! A file that cannot be decoded is an error. FreeDrop never replaces an
//! unreadable key with a fresh identity on its own, because that would
//! silently break every pairing.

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
/// Windows DPAPI, current-user scope.
const SCHEME_DPAPI_USER: u8 = 1;

type Seed = Zeroizing<[u8; SEED_LEN]>;

enum Stored<'a> {
    Plain(Seed),
    Protected { scheme: u8, blob: &'a [u8] },
}

/// Read the seed stored at `path`; `Ok(None)` when there is no file yet.
pub(crate) fn load(path: &Path) -> Result<Option<Seed>> {
    let raw = match fs::read(path) {
        Ok(raw) => Zeroizing::new(raw),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err.into()),
    };
    match parse(&raw, path)? {
        Stored::Plain(seed) => {
            upgrade_plain(path, &seed);
            Ok(Some(seed))
        }
        Stored::Protected { scheme, blob } => unprotect(scheme, blob, path).map(Some),
    }
}

/// Generate a new seed and store it at `path` in this platform's format.
pub(crate) fn create(path: &Path) -> Result<Seed> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let seed = Zeroizing::new(random_bytes::<SEED_LEN>());
    let encoded = encode(&seed, path)?;
    write_atomic(path, &encoded)?;
    Ok(seed)
}

fn parse<'a>(raw: &'a [u8], path: &Path) -> Result<Stored<'a>> {
    if raw.len() == SEED_LEN {
        let mut seed = Zeroizing::new([0u8; SEED_LEN]);
        seed.copy_from_slice(raw);
        return Ok(Stored::Plain(seed));
    }
    if raw.len() <= HEADER_LEN || !raw.starts_with(MAGIC) {
        return Err(Error::Storage(format!(
            "{} is not a valid identity key (unrecognised format, {} bytes)",
            path.display(),
            raw.len()
        )));
    }
    let version = raw[MAGIC.len()];
    if version != VERSION {
        return Err(Error::Storage(format!(
            "{} uses identity key format version {version}, which this FreeDrop build \
             does not understand (written by a newer version?)",
            path.display()
        )));
    }
    Ok(Stored::Protected {
        scheme: raw[MAGIC.len() + 1],
        blob: &raw[HEADER_LEN..],
    })
}

/// The bytes this platform writes for `seed`.
#[cfg(windows)]
fn encode(seed: &Seed, path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let blob = crate::dpapi::protect(seed.as_slice()).map_err(|err| {
        Error::Storage(format!(
            "cannot protect {} with Windows DPAPI: {err}",
            path.display()
        ))
    })?;
    let mut out = Zeroizing::new(Vec::with_capacity(HEADER_LEN + blob.len()));
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.push(SCHEME_DPAPI_USER);
    out.extend_from_slice(&blob);
    Ok(out)
}

#[cfg(not(windows))]
fn encode(seed: &Seed, _path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    Ok(Zeroizing::new(seed.to_vec()))
}

/// Convert a plain key to the protected form where the platform has one.
/// Failure is logged, not returned: the plain key is still intact and usable.
#[cfg(windows)]
fn upgrade_plain(path: &Path, seed: &Seed) {
    match encode(seed, path).and_then(|encoded| write_atomic(path, &encoded)) {
        Ok(()) => tracing::info!("{} is now protected with Windows DPAPI", path.display()),
        Err(err) => tracing::warn!(
            "keeping the unprotected identity key, will retry at the next start: {err}"
        ),
    }
}

#[cfg(not(windows))]
fn upgrade_plain(_path: &Path, _seed: &Seed) {}

fn unprotect(scheme: u8, blob: &[u8], path: &Path) -> Result<Seed> {
    match scheme {
        SCHEME_DPAPI_USER => unprotect_dpapi(blob, path),
        other => Err(Error::Storage(format!(
            "{} uses an unknown key protection scheme ({other}); it was probably \
             written by a newer FreeDrop version",
            path.display()
        ))),
    }
}

#[cfg(windows)]
fn unprotect_dpapi(blob: &[u8], path: &Path) -> Result<Seed> {
    let plain = crate::dpapi::unprotect(blob).map_err(|err| {
        Error::Storage(format!(
            "cannot decrypt the identity key {} with Windows DPAPI ({err}). It can only be \
             opened by the Windows user account that created it, on the same machine; it \
             may also be damaged. FreeDrop will not replace it automatically. To start over \
             with a new device identity (paired devices must pair again), move the file away.",
            path.display()
        ))
    })?;
    let mut seed = Zeroizing::new([0u8; SEED_LEN]);
    if plain.len() != SEED_LEN {
        return Err(Error::Storage(format!(
            "{} decrypted to {} bytes instead of {SEED_LEN}; the file is damaged",
            path.display(),
            plain.len()
        )));
    }
    seed.copy_from_slice(&plain);
    Ok(seed)
}

#[cfg(not(windows))]
fn unprotect_dpapi(_blob: &[u8], path: &Path) -> Result<Seed> {
    Err(Error::Storage(format!(
        "{} is protected with Windows DPAPI and can only be opened by the Windows user \
         account that created it",
        path.display()
    )))
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Write to a sibling temporary file, flush it, then rename it over `path`.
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

    #[cfg(not(windows))]
    #[test]
    fn non_windows_writes_plain_seed() {
        let (_dir, path) = key_path();
        let seed = create(&path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), seed.to_vec());
    }

    #[cfg(windows)]
    #[test]
    fn windows_writes_protected_seed() {
        let (_dir, path) = key_path();
        let seed = create(&path).unwrap();
        let raw = fs::read(&path).unwrap();
        assert!(raw.starts_with(MAGIC));
        assert_eq!(raw[4], VERSION);
        assert_eq!(raw[5], SCHEME_DPAPI_USER);
        assert!(raw.len() > HEADER_LEN + SEED_LEN);
        assert!(!raw.windows(SEED_LEN).any(|w| w == seed.as_slice()));
    }

    #[test]
    fn plain_key_is_read_and_upgraded_where_supported() {
        let (_dir, path) = key_path();
        let seed = random_bytes::<SEED_LEN>();
        fs::write(&path, seed).unwrap();

        assert_eq!(*load(&path).unwrap().unwrap(), seed);
        let raw = fs::read(&path).unwrap();
        if cfg!(windows) {
            assert!(raw.starts_with(MAGIC), "plain key was not migrated");
        } else {
            assert_eq!(raw, seed);
        }
        assert!(!tmp_path(&path).exists());
        // The migrated file still yields the same seed.
        assert_eq!(*load(&path).unwrap().unwrap(), seed);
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
        let mut unknown_version = MAGIC.to_vec();
        unknown_version.extend_from_slice(&[9, SCHEME_DPAPI_USER, 1, 2, 3]);
        let mut unknown_scheme = MAGIC.to_vec();
        unknown_scheme.extend_from_slice(&[VERSION, 200, 1, 2, 3]);
        let mut header_only = MAGIC.to_vec();
        header_only.extend_from_slice(&[VERSION, SCHEME_DPAPI_USER]);
        let cases: [(&str, Vec<u8>); 6] = [
            ("empty", Vec::new()),
            ("short", vec![7; 31]),
            ("long without header", vec![7; 64]),
            ("header only", header_only),
            ("unknown version", unknown_version),
            ("unknown scheme", unknown_scheme),
        ];
        for (name, contents) in cases {
            fs::write(&path, &contents).unwrap();
            let err = load(&path)
                .err()
                .unwrap_or_else(|| panic!("{name}: accepted"));
            assert!(matches!(err, Error::Storage(_)), "{name}: {err}");
            assert_eq!(fs::read(&path).unwrap(), contents, "{name}: file changed");
        }
    }

    #[test]
    fn damaged_dpapi_blob_is_a_clear_error() {
        let (_dir, path) = key_path();
        let mut contents = MAGIC.to_vec();
        contents.extend_from_slice(&[VERSION, SCHEME_DPAPI_USER]);
        contents.extend_from_slice(&[0x5a; 200]);
        fs::write(&path, &contents).unwrap();
        let Err(err) = load(&path) else {
            panic!("garbage blob accepted");
        };
        let err = err.to_string();
        assert!(err.contains("DPAPI"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), contents);
    }

    #[cfg(windows)]
    #[test]
    fn tampered_protected_key_is_rejected() {
        let (_dir, path) = key_path();
        create(&path).unwrap();
        let mut raw = fs::read(&path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0x01;
        fs::write(&path, &raw).unwrap();
        let Err(err) = load(&path) else {
            panic!("tampered key accepted");
        };
        let err = err.to_string();
        assert!(err.contains("DPAPI"), "{err}");
        assert_eq!(fs::read(&path).unwrap(), raw);
    }
}
