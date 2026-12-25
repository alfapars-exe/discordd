//! The C interface, for iOS.
use std::ffi::{CStr, CString, c_char};

/// # Safety
/// `path` is a C string and `key` points to 32 bytes. The answer is null, or
/// an error text to give back to `hichat_vault_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hichat_vault_open(path: *const c_char, key: *const u8) -> *mut c_char {
    let (path, key) = unsafe { (CStr::from_ptr(path), &*key.cast::<[u8; 32]>()) };
    match crate::open(&path.to_string_lossy(), key) {
        Ok(()) => std::ptr::null_mut(),
        Err(code) => text(code),
    }
}

/// # Safety
/// Both arguments are C strings. The answer goes back to `hichat_vault_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hichat_vault_call(
    path: *const c_char,
    request: *const c_char,
) -> *mut c_char {
    let (path, request) = unsafe { (CStr::from_ptr(path), CStr::from_ptr(request)) };
    text(crate::call(
        &path.to_string_lossy(),
        &request.to_string_lossy(),
    ))
}

/// # Safety
/// `request` is a C string. The answer goes back to `hichat_vault_free`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hichat_vault_work(request: *const c_char) -> *mut c_char {
    text(crate::work(
        &unsafe { CStr::from_ptr(request) }.to_string_lossy(),
    ))
}

/// # Safety
/// `text` came from one of the functions above and is not used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hichat_vault_free(text: *mut c_char) {
    if !text.is_null() {
        drop(unsafe { CString::from_raw(text) });
    }
}

fn text(value: String) -> *mut c_char {
    // JSON escapes a zero character, so the value never holds one.
    CString::new(value).unwrap_or_default().into_raw()
}
