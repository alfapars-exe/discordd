//! Windows DPAPI: only the same Windows account can read the result.
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};

/// Keeps a blob of another program from being accepted as ours.
const PURPOSE: &[u8] = b"hichat desktop cookie jar v1";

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

pub fn protect(plain: &[u8]) -> Result<Vec<u8>, String> {
    let (input, purpose) = (blob(plain)?, blob(PURPOSE)?);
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

pub fn unprotect(sealed: &[u8]) -> Result<Vec<u8>, String> {
    let (input, purpose) = (blob(sealed)?, blob(PURPOSE)?);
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
