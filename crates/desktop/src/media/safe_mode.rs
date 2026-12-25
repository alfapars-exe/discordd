//! Remembers that taking previews crashed something on this computer, and
//! never takes them there again. Port of electron/picker-safe-mode.ts, with
//! the same files.
//!
//! A crash in a graphics driver ends the process before any handler runs. So
//! a file is written before the previews are taken and removed after; one
//! that is still there at the next start tells of the crash.
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::files::write_atomic;

pub struct SafeMode {
    folder: PathBuf,
    disabled: AtomicBool,
    in_flight: AtomicBool,
}

pub fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |now| now.as_millis() as u64)
}

impl SafeMode {
    pub fn new(folder: PathBuf) -> Self {
        // An unreadable file counts as "not disabled"; a real crash sets it
        // again.
        let flag = std::fs::read(folder.join("picker-safe-mode.json")).ok();
        let flag = flag.and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        Self {
            disabled: flag
                .is_some_and(|flag| flag["thumbnailsDisabled"] == true)
                .into(),
            in_flight: AtomicBool::new(false),
            folder,
        }
    }

    fn breadcrumb(&self) -> PathBuf {
        self.folder.join("picker-thumb-inflight")
    }

    #[cfg(test)]
    pub fn breadcrumb_exists(&self) -> bool {
        self.breadcrumb().exists()
    }

    pub fn disabled(&self) -> bool {
        self.disabled.load(SeqCst)
    }

    pub fn disable(&self, reason: &str) {
        self.disabled.store(true, SeqCst);
        let flag = json!({ "thumbnailsDisabled": true, "reason": reason, "at": now_ms() });
        let path = self.folder.join("picker-safe-mode.json");
        match write_atomic(&path, flag.to_string().as_bytes()) {
            Ok(()) => eprintln!("[picker-safe-mode] previews disabled: {reason}"),
            // This session stays safe; the next start may find the breadcrumb.
            Err(error) => eprintln!("[picker-safe-mode] not saved: {error}"),
        }
    }

    pub fn begin(&self) {
        self.in_flight.store(true, SeqCst);
        // Without it only the crash of this very process goes unnoticed.
        let _ = write_atomic(&self.breadcrumb(), now_ms().to_string().as_bytes());
    }

    pub fn end(&self) {
        self.in_flight.store(false, SeqCst);
        let _ = std::fs::remove_file(self.breadcrumb());
    }

    /// A renderer, GPU or browser process ended.
    pub fn process_gone(&self) {
        if self.in_flight.load(SeqCst) {
            self.disable("a process ended while previews were taken");
        }
    }

    /// Once, early in the start.
    pub fn promote_leftover(&self) {
        if self.breadcrumb().exists() {
            self.disable("the last run ended while previews were taken");
            let _ = std::fs::remove_file(self.breadcrumb());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    #[test]
    fn a_leftover_breadcrumb_disables_previews_for_good() {
        let dir = test_dir("safe-mode");
        let first = SafeMode::new(dir.clone());
        first.promote_leftover();
        assert!(!first.disabled());
        first.begin();
        assert!(dir.join("picker-thumb-inflight").exists());

        let second = SafeMode::new(dir.clone());
        assert!(!second.disabled());
        second.promote_leftover();
        assert!(second.disabled());
        assert!(!dir.join("picker-thumb-inflight").exists());
        assert!(SafeMode::new(dir).disabled());
    }

    #[test]
    fn only_a_crash_during_previews_counts() {
        let dir = test_dir("safe-mode");
        let mode = SafeMode::new(dir.clone());
        mode.process_gone();
        mode.begin();
        mode.end();
        mode.process_gone();
        assert!(!mode.disabled());
        assert!(!dir.join("picker-thumb-inflight").exists());
        mode.begin();
        mode.process_gone();
        assert!(mode.disabled());

        std::fs::write(dir.join("picker-safe-mode.json"), "{broken").expect("write");
        assert!(!SafeMode::new(dir).disabled());
    }
}
