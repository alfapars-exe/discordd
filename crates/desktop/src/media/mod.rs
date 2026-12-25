//! Screen capture with HiChat's own picker, and system audio without our own
//! sound. Everything here belongs to one document of the main window and ends
//! with it.
pub mod audio;
pub mod capture;
pub mod commands;
pub mod convert;
pub mod loopback;
mod native;
pub mod picker;
pub mod safe_mode;
pub mod sources;
pub mod transport;
pub mod video;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use tauri::AppHandle;

use crate::identity::Identity;

pub struct Media {
    pub audio: Arc<audio::Audio<loopback::System>>,
    pub picker: Arc<picker::Picker>,
    pub captures: Arc<capture::Captures>,
    /// The newest start of system audio, for the page to wait for.
    start: Mutex<Option<(u64, audio::Started)>>,
}

impl Media {
    pub fn new(identity: &Identity) -> Self {
        let folder = identity.settings.parent().map(Into::into);
        let safe_mode = safe_mode::SafeMode::new(folder.unwrap_or_default());
        safe_mode.promote_leftover();
        Self {
            audio: Arc::default(),
            picker: Arc::new(picker::Picker::new(safe_mode)),
            captures: Arc::default(),
            start: Mutex::default(),
        }
    }

    fn started(&self, start: (u64, audio::Started)) -> u64 {
        let number = start.0;
        *self.start.lock().unwrap_or_else(PoisonError::into_inner) = Some(start);
        number
    }

    fn last_start(&self) -> Option<(u64, audio::Started)> {
        self.start
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The document that owned all of this is gone.
    pub fn retire(&self) {
        self.picker.cancel();
        self.captures.retire();
        self.audio.retire();
    }

    /// The renderer or the browser process ended.
    pub fn process_failed(&self) {
        self.picker.safe_mode().process_gone();
        self.retire();
        // The browser's process tree is what the capture leaves out.
        self.audio.stop_all();
    }

    pub fn gpu_failed(&self) {
        self.picker.safe_mode().process_gone();
    }

    /// Ends everything and waits for the threads.
    pub async fn shut_down(&self) -> Result<(), String> {
        self.retire();
        self.audio.stop_all();
        let limit = Instant::now() + Duration::from_secs(3);
        while self.audio.busy() || self.captures.busy() {
            if Instant::now() > limit {
                return Err("capture threads are still running".into());
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(())
    }
}

/// `{"hichat":"media","type":…}` to the page.
pub fn tell(app: &AppHandle, kind: &str, mut message: serde_json::Value) {
    message["hichat"] = "media".into();
    message["type"] = kind.into();
    transport::post(app, message.to_string());
}
