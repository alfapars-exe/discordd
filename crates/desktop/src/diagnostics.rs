//! The log on this computer. Port of electron/diagnostic-log.ts.
//!
//! Events and metadata only: callers must not pass message texts, passwords,
//! tokens or keys. The page removes them before it calls; this file limits
//! sizes and does not search for secrets.
//!
//! One JSON object per line, in `diagnostic.log`, `diagnostic.1.log` and
//! `diagnostic.2.log`, the newest first.
use serde::Serialize;
use serde_json::{Map, Value};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::clock;

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;
const FLUSH_AFTER: Duration = Duration::from_secs(1);
const MAX_WAITING_LINES: usize = 400;
/// In UTF-16 units, as JavaScript counts.
const MAX_MESSAGE: usize = 2000;
const MAX_META_VALUE: usize = 4096;
const MAX_CATEGORY: usize = 64;

#[derive(Serialize)]
pub struct Entry {
    ts: String,
    level: &'static str,
    source: &'static str,
    category: String,
    msg: String,
    #[serde(skip_serializing_if = "Map::is_empty")]
    meta: Map<String, Value>,
}

/// The start of `text`, at most `max` UTF-16 units and only whole characters.
pub fn clip(text: &str, max: usize) -> &str {
    let mut units = 0;
    let end = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > max
    });
    end.map_or(text, |(at, _)| &text[..at])
}

/// Every value becomes a number, a boolean or a short text.
fn sanitize(meta: &Map<String, Value>) -> Map<String, Value> {
    let limited = |text: &str| Value::from(clip(text, MAX_META_VALUE));
    meta.iter()
        .filter(|(_, value)| !value.is_null())
        .map(|(key, value)| {
            let value = match value {
                Value::String(text) => limited(text),
                Value::Array(_) | Value::Object(_) => limited(&value.to_string()),
                _ => value.clone(),
            };
            (key.clone(), value)
        })
        .collect()
}

impl Entry {
    fn new(
        level: &'static str,
        source: &'static str,
        category: &str,
        msg: &str,
        meta: &Value,
    ) -> Self {
        Self {
            ts: clock::iso_now(),
            level,
            source,
            category: category.into(),
            msg: clip(msg, MAX_MESSAGE).into(),
            meta: meta.as_object().map(sanitize).unwrap_or_default(),
        }
    }

    /// What the page sent, if it is an entry at all. It cannot name another
    /// source.
    pub fn from_page(raw: &Value) -> Option<Self> {
        let length = |text: &str| text.encode_utf16().count();
        let msg = raw.get("msg")?.as_str()?;
        if msg.is_empty() || length(msg) > MAX_MESSAGE {
            return None;
        }
        let level = match raw.get("level").and_then(Value::as_str) {
            Some("warn") => "warn",
            Some("error") => "error",
            _ => "info",
        };
        let category = raw.get("category").and_then(Value::as_str);
        let category = category
            .filter(|c| length(c) <= MAX_CATEGORY)
            .unwrap_or_default();
        let meta = raw.get("meta").unwrap_or(&Value::Null);
        Some(Self::new(level, "renderer", category, msg, meta))
    }

    fn line(&self) -> String {
        serde_json::to_string(self).unwrap_or_default() + "\n"
    }
}

pub struct Log {
    dir: PathBuf,
    max_file_bytes: u64,
    waiting: Mutex<Vec<String>>,
    /// Held while the files change, so that lines keep their order.
    files: Mutex<()>,
    wake: OnceLock<SyncSender<()>>,
}

impl Log {
    fn new(dir: PathBuf, max_file_bytes: u64) -> Self {
        Self {
            dir,
            max_file_bytes,
            waiting: Mutex::default(),
            files: Mutex::default(),
            wake: OnceLock::new(),
        }
    }

    fn append(&self, entry: &Entry) {
        let line = entry.line();
        let full = {
            let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
            waiting.push(line);
            waiting.len() >= MAX_WAITING_LINES
        };
        if full {
            self.flush();
        } else if let Some(wake) = self.wake.get() {
            // Full means that the writer is awake already.
            let _ = wake.try_send(());
        }
    }

    fn flush(&self) {
        let _files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let lines =
            std::mem::take(&mut *self.waiting.lock().unwrap_or_else(PoisonError::into_inner));
        self.write(&lines.concat());
    }

    /// For a thread that is panicking: it never waits for a lock, which the
    /// same thread could be holding.
    fn append_now(&self, entry: &Entry) {
        let Ok(_files) = self.files.try_lock() else {
            return;
        };
        let mut lines = self
            .waiting
            .try_lock()
            .map(|mut waiting| std::mem::take(&mut *waiting))
            .unwrap_or_default();
        lines.push(entry.line());
        self.write(&lines.concat());
    }

    /// Failures are swallowed: diagnostics must never break the app.
    fn write(&self, text: &str) {
        if text.is_empty() || std::fs::create_dir_all(&self.dir).is_err() {
            return;
        }
        let active = self.path(0);
        let file = OpenOptions::new().create(true).append(true).open(&active);
        if file
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .is_ok()
            && std::fs::metadata(&active).is_ok_and(|m| m.len() >= self.max_file_bytes)
        {
            // Each rename replaces the older file.
            let _ = std::fs::rename(self.path(1), self.path(2));
            let _ = std::fs::rename(active, self.path(1));
        }
    }

    fn path(&self, age: u8) -> PathBuf {
        self.dir.join(match age {
            0 => "diagnostic.log".into(),
            _ => format!("diagnostic.{age}.log"),
        })
    }

    /// The end of all files together, the oldest line first.
    fn tail(&self, max: usize) -> String {
        self.flush();
        let _files = self.files.lock().unwrap_or_else(PoisonError::into_inner);
        let text: String = [2, 1, 0]
            .iter()
            .filter_map(|age| std::fs::read(self.path(*age)).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect();
        let mut units = 0;
        let start = text.char_indices().rev().find(|(_, c)| {
            units += c.len_utf16();
            units > max
        });
        match start {
            Some((at, c)) => text[at + c.len_utf8()..].into(),
            None => text,
        }
    }
}

static LOG: OnceLock<Log> = OnceLock::new();
static VERBOSE: AtomicBool = AtomicBool::new(false);

/// Starts the log of this run. Before this, entries are dropped.
pub fn start(dir: &Path, session: &Value) {
    let log = LOG.get_or_init(|| Log::new(dir.into(), MAX_FILE_BYTES));
    let (wake, sleep) = sync_channel(1);
    if log.wake.set(wake).is_err() {
        return;
    }
    // The page's folder button needs it to exist.
    let _ = std::fs::create_dir_all(dir);
    write("info", "lifecycle", "session_start", session);
    flush();
    std::thread::spawn(move || {
        while sleep.recv().is_ok() {
            std::thread::sleep(FLUSH_AFTER);
            log.flush();
        }
    });
}

/// An event of the shell itself.
pub fn write(level: &'static str, category: &str, msg: &str, meta: &Value) {
    append(&Entry::new(level, "main", category, msg, meta));
}

pub fn append(entry: &Entry) {
    if let Some(log) = LOG.get() {
        log.append(entry);
    }
}

/// Written only while the user has verbose diagnostics on.
pub fn debug(msg: &str, meta: &Value) {
    if VERBOSE.load(Ordering::Relaxed) {
        write("info", "debug", msg, meta);
    }
}

pub fn set_verbose(on: bool) {
    VERBOSE.store(on, Ordering::Relaxed);
}

/// Everything so far is on disk when this returns.
pub fn flush() {
    if let Some(log) = LOG.get() {
        log.flush();
    }
}

pub fn write_from_panic(msg: &str, meta: &Value) {
    if let Some(log) = LOG.get() {
        log.append_now(&Entry::new("error", "main", "crash", msg, meta));
    }
}

pub fn tail(max: usize) -> String {
    LOG.get().map(|log| log.tail(max)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;
    use serde_json::json;

    fn message(text: &str) -> Entry {
        Entry::new("info", "main", "", text, &Value::Null)
    }

    #[test]
    fn entries_of_the_page_are_checked_and_marked_as_its_own() {
        for raw in [
            json!(null),
            json!(1),
            json!("text"),
            json!([]),
            json!({}),
            json!({ "msg": "" }),
            json!({ "msg": false }),
            json!({ "msg": "x".repeat(2001) }),
            // Two units each.
            json!({ "msg": "😀".repeat(1001) }),
        ] {
            assert!(Entry::from_page(&raw).is_none(), "{raw}");
        }
        for level in ["info", "warn", "error"] {
            let entry = Entry::from_page(&json!({
                "msg": "x".repeat(2000), "level": level, "source": "native",
                "category": "x".repeat(64), "meta": { "detail": "fixture" },
            }));
            let entry = entry.expect("entry");
            assert_eq!((entry.level, entry.source), (level, "renderer"));
            assert_eq!(entry.category.len(), 64);
            assert_eq!(Value::from(entry.meta), json!({ "detail": "fixture" }));
        }
        let entry = Entry::from_page(
            &json!({ "msg": "valid", "level": "fatal", "category": "x".repeat(65), "meta": [] }),
        );
        let entry = entry.expect("entry");
        assert_eq!((entry.level, &*entry.category), ("info", ""));
        assert!(entry.meta.is_empty());
    }

    #[test]
    fn values_are_flat_and_limited() {
        let meta = json!({
            "gone": null, "number": 1.5, "flag": true, "list": [1, { "a": "b" }],
            "long": "ğ".repeat(5000), "deep": { "x": "y".repeat(5000) },
        });
        let entry = Entry::new("warn", "main", "c", &"m".repeat(3000), &meta);
        let line: Value = serde_json::from_str(&entry.line()).expect("json");
        assert_eq!(line["msg"].as_str().map(str::len), Some(2000));
        let meta = &line["meta"];
        assert!(meta.get("gone").is_none());
        assert_eq!(
            (&meta["number"], &meta["flag"]),
            (&json!(1.5), &json!(true))
        );
        assert_eq!(meta["list"], json!(r#"[1,{"a":"b"}]"#));
        for key in ["long", "deep"] {
            assert_eq!(meta[key].as_str().map(|t| t.chars().count()), Some(4096));
        }
        assert!(!message("x").line().contains("meta"));
        // Never half of a surrogate pair.
        assert_eq!(clip("a😀b", 2), "a");
        assert_eq!(clip("a😀b", 3), "a😀");
        assert_eq!(clip("a😀b", 4), "a😀b");
    }

    #[test]
    fn files_rotate_and_the_oldest_is_dropped() {
        let dir = test_dir("log");
        let log = Log::new(dir.clone(), 300);
        for round in 0..12 {
            log.append(&message(&format!("round-{round:02}-{}", "x".repeat(100))));
            log.flush();
        }
        let mut names: Vec<_> = std::fs::read_dir(&dir)
            .expect("folder")
            .map(|e| e.expect("entry").file_name().into_string().expect("name"))
            .collect();
        names.sort();
        assert!(
            names.contains(&"diagnostic.1.log".into())
                && names.contains(&"diagnostic.2.log".into())
        );
        assert!(names.len() <= 3, "{names:?}");
        let text = log.tail(usize::MAX);
        assert!(!text.contains("round-00") && text.contains("round-11"));
        let rounds: Vec<&str> = text
            .lines()
            .map(|l| &l[l.find("round-").expect("round")..][..8])
            .collect();
        assert!(rounds.is_sorted(), "{rounds:?}");
        assert_eq!(log.tail(10).len(), 10);
        assert!(text.ends_with(&log.tail(10)));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_burst_is_written_before_the_timer() {
        let dir = test_dir("log");
        let log = Log::new(dir.clone(), MAX_FILE_BYTES);
        for _ in 1..MAX_WAITING_LINES {
            log.append(&message("one"));
        }
        assert!(!log.path(0).exists());
        log.append(&message("last"));
        let text = std::fs::read_to_string(log.path(0)).expect("log");
        assert_eq!(text.lines().count(), MAX_WAITING_LINES);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_panicking_thread_does_not_wait_for_a_lock() {
        let dir = test_dir("log");
        let log = Log::new(dir.clone(), MAX_FILE_BYTES);
        log.append(&message("before"));
        {
            let _held = log.waiting.lock().expect("lock");
            log.append_now(&message("while waiting is held"));
            let _files = log.files.lock().expect("lock");
            log.append_now(&message("dropped"));
        }
        log.append_now(&message("after"));
        let text = std::fs::read_to_string(log.path(0)).expect("log");
        assert_eq!(text.lines().count(), 3);
        assert!(!text.contains("dropped"));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn a_folder_that_cannot_be_used_breaks_nothing() {
        let dir = test_dir("log");
        let file = dir.join("file");
        std::fs::write(&file, "x").expect("write");
        let log = Log::new(file, MAX_FILE_BYTES);
        log.append(&message("one"));
        assert_eq!(log.tail(100), "");
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
