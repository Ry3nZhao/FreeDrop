//! Small secrets kept on disk by optional modules (account tokens, device
//! keys of other vendors' protocols).
//!
//! ```text
//! "FDSB" | version (1 byte, = 1) | scheme (1 byte) | payload
//! ```
//!
//! Scheme `1` is a Windows DPAPI blob in current-user scope, written on
//! Windows; scheme `0` is the plain bytes in a file only the owner can read
//! (`0600`), written elsewhere. Each platform reads only the scheme it writes.

use std::fs;
use std::io::{self, Write};
use std::path::Path;

use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"FDSB";
const VERSION: u8 = 1;
#[cfg(not(windows))]
const SCHEME: u8 = 0;
#[cfg(windows)]
const SCHEME: u8 = 1;

fn invalid(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{} cannot be read: {why}", path.display()),
    )
}

/// Write `secret` to `path`, protected for the current user, atomically.
pub fn save(path: &Path, secret: &[u8]) -> io::Result<()> {
    #[cfg(windows)]
    let payload = crate::dpapi::protect(secret)?;
    #[cfg(not(windows))]
    let payload = secret.to_vec();
    let mut contents = Zeroizing::new(Vec::with_capacity(payload.len() + 6));
    contents.extend_from_slice(MAGIC);
    contents.extend_from_slice(&[VERSION, SCHEME]);
    contents.extend_from_slice(&payload);
    write_private(path, &contents)
}

/// Read a secret written by [`save`]; `None` if there is no file.
pub fn load(path: &Path) -> io::Result<Option<Zeroizing<Vec<u8>>>> {
    let raw = match fs::read(path) {
        Ok(raw) => Zeroizing::new(raw),
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(err),
    };
    if raw.len() < 6 || &raw[..4] != MAGIC || raw[4] != VERSION {
        return Err(invalid(path, "unknown format"));
    }
    if raw[5] != SCHEME {
        return Err(invalid(path, "it was protected on another platform"));
    }
    #[cfg(windows)]
    let plain = crate::dpapi::unprotect(&raw[6..])
        .map_err(|err| invalid(path, &format!("Windows DPAPI cannot decrypt it ({err})")))?;
    #[cfg(not(windows))]
    let plain = Zeroizing::new(raw[6..].to_vec());
    Ok(Some(plain))
}

/// Write `contents` through a sibling temporary file only the owner can
/// read, then rename it over `path`.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    let result = (|| {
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
        fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub/token.bin");
        assert!(load(&path).unwrap().is_none());
        save(&path, b"service token").unwrap();
        assert_eq!(load(&path).unwrap().unwrap().as_slice(), b"service token");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        fs::write(&path, b"junk").unwrap();
        assert!(load(&path).is_err());
    }
}
