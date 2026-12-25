//! Windows DPAPI: only the same Windows account can read the result.
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

fn blob(bytes: &[u8]) -> Result<CRYPT_INTEGER_BLOB, String> {
    Ok(CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(bytes.len()).map_err(|_| "too large")?,
        pbData: bytes.as_ptr().cast_mut(),
    })
}

/// Copies a result Windows allocated and frees it.
fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if out.pbData.is_null() {
        return Vec::new();
    }
    // SAFETY: a successful call returned cbData readable bytes at pbData, to
    // be released once with LocalFree.
    unsafe {
        let bytes = std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(out.pbData.cast())));
        bytes
    }
}

/// `purpose` is needed again to read the result: it keeps a blob of another
/// program, or of another file of ours, from being accepted.
pub fn protect(purpose: &[u8], plain: &[u8]) -> Result<Vec<u8>, String> {
    let (input, purpose) = (blob(plain)?, blob(purpose)?);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: the input blobs point at live slices that are only read.
    unsafe {
        CryptProtectData(
            &input,
            None,
            Some(&purpose),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok(take(out))
}

/// An empty purpose is the same as none, which is how Electron seals.
pub fn unprotect(purpose: &[u8], sealed: &[u8]) -> Result<Vec<u8>, String> {
    let (input, purpose) = (blob(sealed)?, blob(purpose)?);
    let mut out = CRYPT_INTEGER_BLOB::default();
    // SAFETY: as in `protect`.
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&purpose),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out,
        )
    }
    .map_err(|e| e.to_string())?;
    Ok(take(out))
}
