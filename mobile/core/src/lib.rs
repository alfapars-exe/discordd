//! The phone app's keys. JavaScript asks for an operation and gets its result;
//! private keys, chain keys and stored messages stay on this side.
//!
//! The platform side opens a vault with a 32-byte key that it keeps in the
//! Android Keystore or the iOS Keychain, then passes requests through [`call`].
mod backup;
mod files;
mod records;
mod vault;

#[cfg(target_os = "android")]
mod android;
mod c_api;

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Mutex, MutexGuard, PoisonError};

use vault::Vault;

static OPEN: Mutex<Option<HashMap<String, Vault>>> = Mutex::new(None);

fn vaults() -> MutexGuard<'static, Option<HashMap<String, Vault>>> {
    // A panic cannot leave a vault half-written: its transaction is dropped.
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Opens the vault file, or creates it. Opening it again changes nothing.
pub fn open(path: &str, key: &[u8; 32]) -> Result<(), String> {
    let mut guard = vaults();
    let open = guard.get_or_insert_default();
    if !open.contains_key(path) {
        open.insert(path.to_owned(), Vault::open(path, key)?);
    }
    Ok(())
}

/// Answers one request: `{"value": …}` or `{"error": "code"}`.
pub fn call(path: &str, request: &str) -> String {
    let answer = catch_unwind(AssertUnwindSafe(|| {
        let guard = vaults();
        let vault = guard
            .as_ref()
            .and_then(|open| open.get(path))
            .ok_or("vault_not_open")?;
        vault.call(request)
    }))
    .unwrap_or_else(|_| Err("vault_panicked".into()));
    respond(answer)
}

/// Long work, for a background thread. Needs no vault and does not keep one
/// waiting. Answers like [`call`].
pub fn work(request: &str) -> String {
    let answer = catch_unwind(|| files::work(request));
    respond(answer.unwrap_or_else(|_| Err("work_panicked".into())))
}

fn respond(answer: Result<serde_json::Value, String>) -> String {
    match answer {
        Ok(value) => serde_json::json!({ "value": value }),
        Err(code) => serde_json::json!({ "error": code }),
    }
    .to_string()
}
