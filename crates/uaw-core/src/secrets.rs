use std::ptr;

/// Protect a provider key for the current Windows user with DPAPI.
/// The ciphertext is safe to place in SQLite; plaintext never leaves this API
/// except when the Rust Core is making the explicitly configured provider call.
pub fn protect_secret(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    protect_platform(plaintext)
}

pub fn unprotect_secret(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    unprotect_platform(ciphertext)
}

#[cfg(windows)]
fn protect_platform(plaintext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(plaintext.len()).map_err(|_| "secret is too large".to_owned())?,
        pbData: plaintext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptProtectData(
            &input,
            ptr::null(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!(
            "DPAPI protect failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    copy_and_free_blob(&output)
}

#[cfg(windows)]
fn unprotect_platform(ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(ciphertext.len())
            .map_err(|_| "ciphertext is too large".to_owned())?,
        pbData: ciphertext.as_ptr() as *mut u8,
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: ptr::null_mut(),
    };
    let ok = unsafe {
        CryptUnprotectData(
            &input,
            ptr::null_mut(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    };
    if ok == 0 {
        return Err(format!(
            "DPAPI unprotect failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    copy_and_free_blob(&output)
}

#[cfg(windows)]
fn copy_and_free_blob(
    blob: &windows_sys::Win32::Security::Cryptography::CRYPT_INTEGER_BLOB,
) -> Result<Vec<u8>, String> {
    use windows_sys::Win32::Foundation::LocalFree;
    if blob.cbData == 0 || blob.pbData.is_null() {
        return Err("DPAPI returned an empty value".to_owned());
    }
    let result = unsafe { std::slice::from_raw_parts(blob.pbData, blob.cbData as usize).to_vec() };
    unsafe {
        LocalFree(blob.pbData as *mut core::ffi::c_void);
    }
    Ok(result)
}

#[cfg(not(windows))]
fn protect_platform(_plaintext: &[u8]) -> Result<Vec<u8>, String> {
    Err("protected secrets require Windows DPAPI".to_owned())
}

#[cfg(not(windows))]
fn unprotect_platform(_ciphertext: &[u8]) -> Result<Vec<u8>, String> {
    Err("protected secrets require Windows DPAPI".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn dpapi_round_trip_does_not_store_plaintext() {
        let plain = b"sk-test-only-secret";
        let cipher = protect_secret(plain).unwrap();
        assert_ne!(cipher.as_slice(), plain);
        assert_eq!(unprotect_secret(&cipher).unwrap(), plain);
    }
}
