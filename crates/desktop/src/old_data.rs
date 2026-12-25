//! The data of the Electron version, brought in once at the first start.
//! See implementation/desktop-move.md. The files are written here; databases
//! and localStorage by move/move.js, which this module serves to the window
//! instead of the client until it is done.
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tauri::{AppHandle, Manager};

use crate::cookies::{self, Stored};
use crate::files::write_atomic;
use crate::identity::{Identity, debug_env};
use crate::navigation::APP_START;
use crate::{Shell, credentials, diagnostics, dpapi, win};

const PAGE: &str = "app://hichat/.move/";
const EXPORT: &str = "desktop-move.bin";
/// By then the browser has written localStorage to its files.
const SETTLED: Duration = Duration::from_secs(30);
const MAX_HEADER: usize = 16 * 1024;
const MAX_PIECE: u32 = 512 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Mode {
    /// The client runs; nothing is served.
    Off,
    Import,
    /// Imported in an earlier run that ended before it was confirmed.
    Check,
    /// There is an old profile, but nothing that could be imported.
    Missing(&'static str),
}

/// An opened export: every piece was read and decrypted once.
struct Export {
    path: PathBuf,
    id: String,
    key: LessSafeKey,
    pieces: Vec<(u64, u32)>,
}

#[derive(Deserialize)]
struct Header {
    v: u32,
    id: String,
    /// `os_crypt.encrypted_key` of Electron's Local State.
    dpapi: String,
    /// The file key, sealed by Electron's safeStorage.
    key: String,
}

#[derive(Deserialize)]
struct Native {
    settings: Option<String>,
    games: Option<String>,
    overlay: Option<String>,
    credentials: Option<Value>,
    cookies: Vec<Stored>,
}

fn gcm(key: &[u8]) -> Result<LessSafeKey, &'static str> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| "move_key_invalid")
}

/// `sealed` is a nonce, the text and its tag.
fn open(key: &LessSafeKey, sealed: &[u8], additional: &[u8]) -> Result<Vec<u8>, &'static str> {
    let (nonce, sealed) = sealed.split_at_checked(12).ok_or("move_file_cut")?;
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| "move_file_cut")?;
    let mut text = sealed.to_vec();
    let length = key
        .open_in_place(nonce, Aad::from(additional), &mut text)
        .map_err(|_| "move_file_damaged")?
        .len();
    text.truncate(length);
    Ok(text)
}

fn file_key(header: &Header) -> Result<LessSafeKey, &'static str> {
    let decode = |text| win::decode_base64(text).map_err(|_| "move_key_invalid");
    let sealed = decode(&header.dpapi)?;
    let sealed = sealed.strip_prefix(b"DPAPI").ok_or("move_key_invalid")?;
    let browser = dpapi::unprotect(b"", sealed).map_err(|_| "move_other_user")?;
    let sealed = decode(&header.key)?;
    let sealed = sealed.strip_prefix(b"v10").ok_or("move_key_invalid")?;
    let text = open(&gcm(&browser)?, sealed, b"")?;
    let text = std::str::from_utf8(&text).map_err(|_| "move_key_invalid")?;
    gcm(&decode(text)?)
}

impl Export {
    /// Fails unless the whole file is intact, up to the piece marked last.
    fn open(path: &Path) -> Result<Self, &'static str> {
        let unreadable = |_| "move_file_unreadable";
        let file = match File::open(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err("move_no_export"),
            file => file.map_err(unreadable)?,
        };
        let size = file.metadata().map_err(unreadable)?.len();
        let mut file = BufReader::new(file);
        let mut line = Vec::new();
        loop {
            let mut byte = [0];
            file.read_exact(&mut byte).map_err(|_| "move_file_cut")?;
            if byte[0] == b'\n' {
                break;
            }
            line.push(byte[0]);
            if line.len() > MAX_HEADER {
                return Err("move_file_invalid");
            }
        }
        let header: Header = serde_json::from_slice(&line).map_err(|_| "move_file_invalid")?;
        if header.v != 1 {
            return Err("move_file_version");
        }
        let mut export = Self {
            path: path.into(),
            key: file_key(&header)?,
            id: header.id,
            pieces: Vec::new(),
        };
        let mut at = line.len() as u64 + 1;
        while at < size {
            let mut length = [0; 4];
            file.read_exact(&mut length).map_err(|_| "move_file_cut")?;
            let length = u32::from_le_bytes(length);
            if length > MAX_PIECE || at + 4 + u64::from(length) > size {
                return Err("move_file_cut");
            }
            let mut sealed = vec![0; length as usize];
            file.read_exact(&mut sealed).map_err(|_| "move_file_cut")?;
            let start = at + 4;
            at = start + u64::from(length);
            let additional = export.additional(export.pieces.len(), at == size);
            open(&export.key, &sealed, &additional)?;
            export.pieces.push((start, length));
        }
        if export.pieces.is_empty() {
            return Err("move_file_cut");
        }
        Ok(export)
    }

    fn additional(&self, index: usize, last: bool) -> Vec<u8> {
        format!("hichat-move-v1|{}|{index}|{}", self.id, u8::from(last)).into_bytes()
    }

    fn piece(&self, index: usize) -> Result<Vec<u8>, &'static str> {
        let (start, length) = *self.pieces.get(index).ok_or("move_no_piece")?;
        let mut sealed = vec![0; length as usize];
        File::open(&self.path)
            .and_then(|mut file| {
                file.seek(SeekFrom::Start(start))?;
                file.read_exact(&mut sealed)
            })
            .map_err(|_| "move_file_unreadable")?;
        let last = index + 1 == self.pieces.len();
        open(&self.key, &sealed, &self.additional(index, last))
    }
}

pub struct OldData {
    state: PathBuf,
    old: Option<PathBuf>,
    mode: Mutex<Mode>,
    export: Option<Export>,
}

impl OldData {
    /// Runs before the profile, the cookies or the settings are opened.
    pub fn begin(identity: &Identity) -> Self {
        let mut this = Self {
            state: identity.moved.clone(),
            old: identity.old_profile.clone(),
            mode: Mutex::new(Mode::Off),
            export: None,
        };
        let mode = this.decide(identity);
        if mode != Mode::Off {
            // Never the content.
            diagnostics::write(
                "info",
                "move",
                "start",
                &json!({ "mode": format!("{mode:?}") }),
            );
        }
        *this.lock() = mode;
        this
    }

    fn decide(&mut self, identity: &Identity) -> Mode {
        let state = self.read_state();
        let Some(old) = self.old.clone() else {
            return Mode::Off;
        };
        match state.as_deref() {
            Some("importing" | "waiting") => {}
            Some("imported") => {
                return match Export::open(&old.join(EXPORT)) {
                    Ok(export) => {
                        self.export = Some(export);
                        Mode::Check
                    }
                    // The databases are safe; there is nothing to add from.
                    Err(_) => {
                        self.confirm(identity);
                        Mode::Off
                    }
                };
            }
            Some("confirmed") => {
                self.clean_up(identity);
                return Mode::Off;
            }
            Some(_) => return Mode::Off,
            None => {
                let used = ["IndexedDB", "Local Storage"];
                if identity.profile.exists() || !used.iter().any(|name| old.join(name).exists()) {
                    return Mode::Off;
                }
            }
        }
        let export = match Export::open(&old.join(EXPORT)) {
            Ok(export) => export,
            Err(code) => {
                // The page that says so makes a profile, which must not count
                // as used at the next start.
                if state.is_none() {
                    let _ = self.write_state("waiting");
                }
                return Mode::Missing(code);
            }
        };
        let written = self
            .write_state("importing")
            .and_then(|()| write_files(identity, &export));
        self.export = Some(export);
        match written {
            Ok(()) => Mode::Import,
            Err(code) => Mode::Missing(code),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Mode> {
        self.mode.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_state(&self) -> Option<String> {
        let bytes = std::fs::read(&self.state).ok()?;
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        // A damaged file must not start an import over a used profile.
        Some(value["state"].as_str().unwrap_or("done").into())
    }

    fn write_state(&self, state: &str) -> Result<(), &'static str> {
        let text = json!({ "state": state }).to_string();
        write_atomic(&self.state, text.as_bytes()).map_err(|_| "move_state_unwritten")
    }

    /// The new profile has everything and is the only one used from now on.
    fn confirm(&self, identity: &Identity) {
        if self.write_state("confirmed").is_ok() {
            stop_at("confirmed");
            self.clean_up(identity);
        }
    }

    fn clean_up(&self, identity: &Identity) {
        let Some(old) = &self.old else { return };
        let gone = |path: &Path| match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("[move] the export was not deleted: {e}");
                false
            }
            _ => true,
        };
        if !gone(&old.join(EXPORT)) {
            return;
        }
        // Electron's entry has the bare identifier as its name.
        if win::starts_at_login(&identity.id)
            && !identity.hooked("move-start-at-login")
            && win::set_start_at_login(&identity.run_name(), true).is_ok()
        {
            let _ = win::set_start_at_login(&identity.id, false);
        }
        // Once: two copies of the same ratchets must not both be used.
        let mut name = old.clone().into_os_string();
        name.push(".moved");
        if !Path::new(&name).exists()
            && let Err(error) = std::fs::rename(old, &name)
        {
            eprintln!("[move] the old profile keeps its name: {error}");
        }
        let _ = self.write_state("done");
        diagnostics::write("info", "move", "done", &Value::Null);
    }

    /// Whether the window has this module's page instead of the client.
    pub fn moving(&self) -> bool {
        *self.lock() != Mode::Off
    }

    /// The window's first address.
    pub fn page(&self) -> &'static str {
        if self.moving() { PAGE } else { APP_START }
    }
}

/// Every file is written again in every attempt; the client has not run yet.
fn write_files(identity: &Identity, export: &Export) -> Result<(), &'static str> {
    let native: Native =
        serde_json::from_slice(&export.piece(0)?).map_err(|_| "move_file_invalid")?;
    let failed = |_| "move_file_unwritten";
    let texts = [
        (&identity.settings, native.settings),
        (&identity.games, native.games),
        (&identity.overlay, native.overlay),
    ];
    for (path, text) in texts {
        // A damaged file counts as none in Electron, too.
        if let Some(text) = text.filter(|text| serde_json::from_str::<Value>(text).is_ok()) {
            write_atomic(path, text.as_bytes()).map_err(failed)?;
        }
    }
    cookies::write_new(&identity.cookies, native.cookies).map_err(|_| "move_cookies_unwritten")?;
    if let Some(login) = native.credentials
        && let Err(error) = credentials::take_over(&identity.credentials, &login)
    {
        // The person types it once more.
        eprintln!("[move] the remembered login was left out: {error}");
    }
    Ok(())
}

/// Test runs only: the process ends as if it had been killed at this point.
fn stop_at(point: &str) {
    if debug_env("MOVE_STOP").as_deref() == Some(point) {
        win::end_at_once(9);
    }
}

pub struct Answer {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// None when the address is not one of this module's.
pub fn answer(app: &AppHandle, uri: &str, method: &str) -> Option<Answer> {
    let path = uri.strip_prefix(PAGE)?;
    let shell = app.state::<Shell>();
    let this = &shell.old_data;
    let mode = *this.lock();
    let reply = |status, content_type, body| {
        Some(Answer {
            status,
            content_type,
            body,
        })
    };
    let text = |status, code: &str| reply(status, "text/plain; charset=utf-8", code.into());
    if mode == Mode::Off {
        return text(404, "Not Found");
    }
    match (method, path) {
        ("GET", "") => reply(
            200,
            "text/html; charset=utf-8",
            include_bytes!("../move/index.html").to_vec(),
        ),
        ("GET", "move.js") => reply(
            200,
            "text/javascript; charset=utf-8",
            include_bytes!("../move/move.js").to_vec(),
        ),
        ("GET", "state") => {
            let (name, code) = match mode {
                Mode::Off => return None,
                Mode::Import => ("import", None),
                Mode::Check => ("check", None),
                Mode::Missing(code) => ("missing", Some(code)),
            };
            let export = this.export.as_ref();
            let state = json!({
                "mode": name, "code": code,
                "id": export.map(|e| &e.id), "count": export.map(|e| e.pieces.len()),
            });
            reply(200, "application/json", state.to_string().into_bytes())
        }
        ("GET", _) => {
            let index = path.strip_prefix("piece/").and_then(|n| n.parse().ok());
            let (Some(index), Some(export)) = (index, &this.export) else {
                return text(404, "Not Found");
            };
            stop_at(&format!("piece-{index}"));
            if index == 0 {
                // Already used; the page has no business with a password.
                return reply(200, "application/json", br#"{"k":"native"}"#.to_vec());
            }
            match export.piece(index) {
                Ok(piece) => reply(200, "application/json", piece),
                Err(code) => text(500, code),
            }
        }
        ("POST", "imported") if mode == Mode::Import => {
            stop_at("written");
            if let Err(code) = this.write_state("imported") {
                return text(500, code);
            }
            stop_at("imported");
            *this.lock() = Mode::Off;
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                let settled = debug_env("MOVE_SETTLED_MS").and_then(|ms| ms.parse().ok());
                tokio::time::sleep(settled.map_or(SETTLED, Duration::from_millis)).await;
                let shell = app.state::<Shell>();
                if !shell.shutdown.quitting() {
                    shell.old_data.confirm(&shell.identity);
                }
            });
            text(200, "")
        }
        ("POST", "confirmed") if mode == Mode::Check => {
            *this.lock() = Mode::Off;
            this.confirm(&shell.identity);
            text(200, "")
        }
        ("POST", "skip") => match this.write_state("skipped") {
            Ok(()) => {
                *this.lock() = Mode::Off;
                text(200, "")
            }
            Err(code) => text(500, code),
        },
        ("POST", "close") => {
            crate::quit(app);
            text(200, "")
        }
        ("POST", "retry") => match crate::restart(app, &[]) {
            Ok(()) => text(200, ""),
            Err(_) => text(500, "move_not_restarted"),
        },
        _ => text(404, "Not Found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    fn seal(key: &[u8], text: &[u8], additional: &[u8], nonce: u8) -> Vec<u8> {
        let nonce = [nonce; 12];
        let mut sealed = text.to_vec();
        gcm(key)
            .expect("key")
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(additional),
                &mut sealed,
            )
            .expect("seal");
        [&nonce[..], &sealed].concat()
    }

    const FILE_KEY: [u8; 32] = [7; 32];

    fn write_export(path: &Path, pieces: &[&str]) {
        // Base64 of 32 bytes of 7, as Electron's side writes the key.
        let key_text = b"BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
        let browser = [3; 32];
        let sealed = dpapi::protect(b"", &browser).expect("dpapi");
        let base64 = |bytes: &[u8]| base64(bytes);
        let header = json!({
            "v": 1, "id": "an-id", "from": "2.0.0",
            "dpapi": base64(&[b"DPAPI", &sealed[..]].concat()),
            "key": base64(&[b"v10", &seal(&browser, key_text, b"", 1)[..]].concat()),
        });
        let mut file = format!("{header}\n").into_bytes();
        for (index, piece) in pieces.iter().enumerate() {
            let last = u8::from(index + 1 == pieces.len());
            let additional = format!("hichat-move-v1|an-id|{index}|{last}");
            let nonce = u8::try_from(index).expect("few") + 10;
            let sealed = seal(&FILE_KEY, piece.as_bytes(), additional.as_bytes(), nonce);
            file.extend(u32::try_from(sealed.len()).expect("small").to_le_bytes());
            file.extend(sealed);
        }
        std::fs::write(path, file).expect("write");
    }

    fn base64(bytes: &[u8]) -> String {
        const SIGNS: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let group = |chunk: &[u8]| {
            let bits = (0..3).fold(0, |all, at| {
                all << 8 | u32::from(*chunk.get(at).unwrap_or(&0))
            });
            (0..4)
                .map(|at| {
                    if at > chunk.len() {
                        '='
                    } else {
                        char::from(SIGNS[(bits >> (18 - 6 * at) & 63) as usize])
                    }
                })
                .collect::<String>()
        };
        bytes.chunks(3).map(group).collect()
    }

    #[test]
    fn an_export_opens_and_a_changed_one_does_not() {
        let path = test_dir("move-file").join(EXPORT);
        write_export(&path, &["one", "two", "three"]);
        let export = Export::open(&path).expect("export");
        assert_eq!(export.pieces.len(), 3);
        assert_eq!(export.piece(1), Ok(b"two".to_vec()));
        assert_eq!(export.piece(3), Err("move_no_piece"));

        let whole = std::fs::read(&path).expect("read");
        let last = usize::try_from(export.pieces[2].0).expect("small") - 4;
        // Cut exactly between two pieces: only the "last" mark tells.
        std::fs::write(&path, &whole[..last]).expect("write");
        assert_eq!(Export::open(&path).err(), Some("move_file_damaged"));
        std::fs::write(&path, &whole[..whole.len() - 1]).expect("write");
        assert_eq!(Export::open(&path).err(), Some("move_file_cut"));
        let mut changed = whole;
        *changed.last_mut().expect("bytes") ^= 1;
        std::fs::write(&path, changed).expect("write");
        assert_eq!(Export::open(&path).err(), Some("move_file_damaged"));
        std::fs::remove_file(&path).expect("remove");
        assert_eq!(Export::open(&path).err(), Some("move_no_export"));
    }

    fn identity(folder: &Path) -> Identity {
        Identity::for_test(folder)
    }

    fn mode(identity: &Identity) -> Mode {
        *OldData::begin(identity).lock()
    }

    #[test]
    fn the_state_decides_what_happens_at_a_start() {
        let folder = test_dir("move-state");
        let identity = identity(&folder);
        let old = identity.old_profile.clone().expect("old profile");
        assert_eq!(mode(&identity), Mode::Off, "a computer without Electron");

        std::fs::create_dir_all(old.join("IndexedDB")).expect("folder");
        assert_eq!(mode(&identity), Mode::Missing("move_no_export"));
        std::fs::create_dir_all(&identity.profile).expect("folder");
        assert_eq!(mode(&identity), Mode::Missing("move_no_export"), "again");

        let native = json!({
            "k": "native", "settings": "{\"closeToTray\":false}", "games": null,
            "overlay": "damaged", "openAtLogin": true,
            "credentials": { "username": "a", "password": "b", "origin": "https://example.org" },
            "cookies": [{ "host": "example.org", "name": "hichat_refresh", "value": "v",
                "path": "/api/auth", "expires": 4_000_000_000_i64, "secure": true }],
        });
        write_export(&old.join(EXPORT), &[&native.to_string(), "{\"k\":\"end\"}"]);
        assert_eq!(mode(&identity), Mode::Import);
        let read = |path: &Path| std::fs::read_to_string(path).ok();
        assert_eq!(
            read(&identity.settings).as_deref(),
            Some("{\"closeToTray\":false}")
        );
        assert_eq!(read(&identity.overlay), None);
        assert!(identity.cookies.is_file() && identity.credentials.is_file());

        // The profile exists, but the attempt was never finished.
        assert_eq!(mode(&identity), Mode::Import);

        let this = OldData::begin(&identity);
        this.write_state("imported").expect("state");
        assert_eq!(mode(&identity), Mode::Check);
        this.confirm(&identity);
        assert!(!old.exists() && folder.join("old.moved/IndexedDB").exists());
        assert!(!folder.join("old.moved").join(EXPORT).exists());

        // Someone installs Electron again: its profile is left alone.
        std::fs::create_dir_all(old.join("IndexedDB")).expect("folder");
        assert_eq!(mode(&identity), Mode::Off);
        std::fs::write(&identity.moved, "damaged").expect("write");
        assert_eq!(mode(&identity), Mode::Off);
        std::fs::remove_file(&identity.moved).expect("remove");
        assert_eq!(mode(&identity), Mode::Off, "this profile was used");
    }
}
