//! Windows DPAPI in current-user scope (`CryptProtectData` /
//! `CryptUnprotectData`).
//!
//! The protected blob can only be decrypted by the same Windows user account
//! on the same machine (or a roaming profile of that account). All `unsafe`
//! in `freedrop-core` lives in this file.

use std::io;
use std::ptr;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize, Zeroizing};

/// Extra entropy that ties blobs to FreeDrop: another program running as the
/// same user cannot decrypt them with a bare `CryptUnprotectData` call.
const ENTROPY: &[u8] = b"FreeDrop identity key v1";

/// Encrypt `plain` for the current Windows user.
pub(crate) fn protect(plain: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob_for(plain)?;
    let entropy = blob_for(ENTROPY)?;
    let description: Vec<u16> = "FreeDrop identity key\0".encode_utf16().collect();
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: every pointer refers to a live buffer of the stated length
    // (the API does not write through the input blobs); `output` receives a
    // LocalAlloc'ed buffer that `take_output` copies and frees.
    let ok = unsafe {
        CryptProtectData(
            &input,
            description.as_ptr(),
            &entropy,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `output` describes its own allocation.
    Ok(unsafe { take_output(output) }.to_vec())
}

/// Decrypt a blob made by [`protect`] for the current Windows user.
pub(crate) fn unprotect(blob: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    let input = blob_for(blob)?;
    let entropy = blob_for(ENTROPY)?;
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    // SAFETY: as in `protect`; no description is requested back.
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            &entropy,
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the call succeeded, so `output` describes its own allocation.
    Ok(unsafe { take_output(output) })
}

fn blob_for(data: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
    let len = u32::try_from(data.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "buffer too large for DPAPI"))?;
    Ok(CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: data.as_ptr().cast_mut(),
    })
}

/// Copy a DPAPI output buffer, wipe it and hand it back to `LocalFree`.
///
/// # Safety
///
/// `blob` must come from a successful DPAPI call and not be used afterwards.
unsafe fn take_output(blob: CRYPT_INTEGER_BLOB) -> Zeroizing<Vec<u8>> {
    if blob.pbData.is_null() {
        return Zeroizing::new(Vec::new());
    }
    // SAFETY: DPAPI returned `cbData` initialised bytes at `pbData`, which
    // this function owns until it frees them below.
    let data = unsafe { std::slice::from_raw_parts_mut(blob.pbData, blob.cbData as usize) };
    let copy = Zeroizing::new(data.to_vec());
    data.zeroize();
    // SAFETY: the buffer was allocated by DPAPI with LocalAlloc.
    unsafe { LocalFree(blob.pbData.cast()) };
    copy
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let secret = b"0123456789abcdef0123456789abcdef";
        let blob = protect(secret).unwrap();
        assert_ne!(blob.as_slice(), secret.as_slice());
        assert_eq!(unprotect(&blob).unwrap().as_slice(), secret.as_slice());
    }

    #[test]
    fn garbage_is_rejected() {
        assert!(unprotect(&[0x5a; 128]).is_err());
        assert!(unprotect(&[]).is_err());
    }
}
