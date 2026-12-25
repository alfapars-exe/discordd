//! Who this process is and where its files are.
//!
//! A debug build has its own identity, and tests give it a new one for each
//! run, so neither can meet the installed app's lock, profile or settings.
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::media::sources::Filter;

pub struct Identity {
    /// AppUserModelID, folder name and base of the lock names.
    pub id: String,
    /// WebView2 profile.
    pub profile: PathBuf,
    pub cookies: PathBuf,
    pub settings: PathBuf,
    /// The remembered login.
    pub credentials: PathBuf,
    /// The diagnostic log's folder.
    pub logs: PathBuf,
    pub last_crash: PathBuf,
    /// Registered games, in the form electron/ writes them.
    pub games: PathBuf,
    /// The client build.
    pub dist: PathBuf,
    /// Test runs only: a file that receives what the shell would have done
    /// outside its own process. The window is then never shown.
    pub hooks: Option<PathBuf>,
    /// Test runs only: more switches for the browser process.
    pub browser_args: String,
}

pub fn debug_env(name: &str) -> Option<String> {
    if cfg!(debug_assertions) {
        std::env::var(format!("HICHAT_DESKTOP_{name}")).ok()
    } else {
        None
    }
}

impl Identity {
    /// `configured` is the identifier in tauri.conf.json.
    pub fn new(configured: &str) -> Result<Self, String> {
        let id = if cfg!(debug_assertions) {
            debug_env("IDENTITY").unwrap_or_else(|| format!("{configured}.dev"))
        } else {
            configured.into()
        };
        let folder = |variable: &str| {
            let base = debug_env("DATA").or_else(|| std::env::var(variable).ok());
            let base = base.ok_or_else(|| format!("{variable} is not set"))?;
            Ok::<_, String>(PathBuf::from(base).join(&id))
        };
        let local = folder("LOCALAPPDATA")?;
        let dist = match debug_env("DIST") {
            Some(dist) => dist.into(),
            None if cfg!(debug_assertions) => {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../client/dist")
            }
            None => std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|dir| dir.join("client").join("dist")))
                .ok_or("the program's folder is unknown")?,
        };
        Ok(Self {
            profile: local.join("WebView2"),
            cookies: local.join("session.bin"),
            credentials: local.join("credentials.bin"),
            logs: local.join("logs"),
            last_crash: local.join("last-crash.json"),
            settings: folder("APPDATA")?.join("app-settings.json"),
            games: folder("APPDATA")?.join("registered-games.json"),
            dist,
            hooks: debug_env("HOOKS").map(PathBuf::from),
            browser_args: debug_env("BROWSER_ARGS").unwrap_or_default(),
            id,
        })
    }

    /// A test run sees only the windows of the process it names, and screens
    /// only when it says so: never the person's own.
    pub fn source_filter(&self) -> Filter {
        if self.hooks.is_none() {
            return Filter::default();
        }
        let pid = debug_env("SOURCES_PID").and_then(|pid| pid.parse().ok());
        Filter {
            only_pid: Some(pid.unwrap_or(0)),
            screens: debug_env("SOURCES_SCREENS").is_some(),
        }
    }

    /// Debug builds only: `cpu` or `warp` in place of the graphics processor.
    pub fn capture_path(&self) -> Option<String> {
        debug_env("CAPTURE")
    }

    /// Debug builds only: system audio leaves out this process in place of
    /// the browser, which shows that the tests would hear an echo.
    pub fn silenced_process(&self) -> Option<u32> {
        debug_env("SILENCED_PID")?.parse().ok()
    }

    /// Tells a test run, and nobody else, what happened inside.
    pub fn note(&self, event: &str) {
        self.hooked(event);
    }

    /// True when the action was only written down, not to be done.
    pub fn hooked(&self, action: &str) -> bool {
        let Some(path) = &self.hooks else {
            return false;
        };
        note(path, action);
        true
    }

    /// What a test run chose in a dialog that was only written down: the text
    /// of the file next to the hooks. No such file means "cancelled".
    pub fn answered_path(&self) -> Option<PathBuf> {
        let answer = self.hooks.as_ref()?.with_extension("answer");
        let path = std::fs::read_to_string(answer).ok()?;
        Some(path.trim().into())
    }

    /// Test runs only: what the person would have picked in a file dialog.
    pub fn picked_file(&self) -> Option<String> {
        let mut path = self.hooks.clone()?.into_os_string();
        path.push(".pick");
        std::fs::read_to_string(path).ok()
    }
}

/// Adds a line to the hooks file.
pub fn note(hooks: &Path, action: &str) {
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(hooks);
    if let Err(error) = file.and_then(|mut file| writeln!(file, "{action}")) {
        eprintln!("[hooks] {error}");
    }
}
