//! Windows DPAPI protection of the calendar vault.
//!
//! Only the current Windows user scope is used: `CryptProtectData` is called
//! without `CRYPTPROTECT_LOCAL_MACHINE`, and `CRYPTPROTECT_UI_FORBIDDEN` keeps
//! a locked profile or damaged blob from raising a prompt. This module never
//! writes to disk: it turns plaintext bytes into ciphertext and back and
//! returns an `io::Error` (never the data) on failure.

use std::io;

/// Encrypt bytes for the current Windows user with UI suppressed.
pub(crate) fn protect(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    protect_impl(plaintext)
}

/// Decrypt bytes that were protected by [`protect`] for the current user.
pub(crate) fn unprotect(ciphertext: &[u8]) -> io::Result<Vec<u8>> {
    unprotect_impl(ciphertext)
}

#[cfg(windows)]
fn protect_impl(plaintext: &[u8]) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let len = u32::try_from(plaintext.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "plaintext is too large for DPAPI")
    })?;
    // CryptProtectData does not modify its input; the struct API only takes a
    // mutable pointer to the byte buffer.
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptProtectData(
            &input,
            std::ptr::null(), // no description: nothing extra is stored
            std::ptr::null(), // no extra entropy; default current-user scope
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take_blob(output))
}

#[cfg(windows)]
fn unprotect_impl(ciphertext: &[u8]) -> io::Result<Vec<u8>> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };

    let len = u32::try_from(ciphertext.len()).map_err(|_| {
        io::Error::new(io::ErrorKind::InvalidInput, "ciphertext is too large for DPAPI")
    })?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: len,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            std::ptr::null_mut(), // no description string is returned
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(take_blob(output))
}

/// Copy a DPAPI output blob into a Vec and release it with `LocalFree`.
///
/// `LocalFree` is called whenever `pbData` is non-null, including a non-null
/// pointer with `cbData == 0`: the API owns that buffer regardless of size.
#[cfg(windows)]
fn take_blob(blob: windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if blob.pbData.is_null() {
        return Vec::new();
    }
    let bytes = if blob.cbData == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize) }.to_vec()
    };
    unsafe {
        windows_sys::Win32::Foundation::LocalFree(blob.pbData as *mut core::ffi::c_void);
    }
    bytes
}

#[cfg(not(windows))]
fn protect_impl(_plaintext: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the calendar vault uses Windows DPAPI and is supported only on Windows",
    ))
}

#[cfg(not(windows))]
fn unprotect_impl(_ciphertext: &[u8]) -> io::Result<Vec<u8>> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "the calendar vault uses Windows DPAPI and is supported only on Windows",
    ))
}