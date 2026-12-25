//! When the shell looks for a new version, tells the page and installs. Port
//! of electron/auto-updater.ts, updater-ipc.ts and update-installation.ts.
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::json;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::commands::{Answer, trusted};
use crate::identity::{Identity, debug_env};
use crate::update::{self, Feed, Installer, Key, Progress, Release};
use crate::{Shell, diagnostics, toast, tray, window};

const CHECK_EVERY: Duration = Duration::from_secs(5 * 60);
const PROGRESS_EVERY: Duration = Duration::from_secs(1);
/// What electron-updater passes; the installer is the same one.
const UPDATED: &str = "--updated";
const SILENT: &str = "/S";
const START_AFTER: &str = "--force-run";
const DETACHED_PROCESS: u32 = 0x8;

#[derive(Clone, Serialize)]
pub struct Info {
    version: String,
}

impl From<&Release> for Info {
    fn from(release: &Release) -> Self {
        Self {
            version: release.version.to_string(),
        }
    }
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Event {
    Available {
        info: Info,
    },
    Progress {
        percent: f64,
        bytes_per_second: f64,
        transferred: u64,
        total: u64,
    },
    Downloaded {
        info: Info,
    },
    Error {
        message: String,
    },
}

#[derive(Default)]
struct Known {
    page: Option<Channel<Event>>,
    /// Newer than this program.
    offered: Option<Release>,
    /// Downloaded and checked.
    ready: Option<Release>,
    /// Checked for the installation that has begun.
    held: Option<Installer>,
}

pub struct Updates {
    /// The reason why there will be no update, or None when the shell should
    /// not even try, as in a build that is not installed.
    feed: Result<Feed, Option<String>>,
    known: Mutex<Known>,
    /// One check or download at a time; the others wait for its result.
    busy: tokio::sync::Mutex<()>,
    installing: AtomicBool,
    /// The process that takes over is a restart of this version.
    skip: AtomicBool,
}

impl Updates {
    pub fn new(identity: &Identity) -> Self {
        Self {
            feed: Self::feed(identity),
            known: Mutex::default(),
            busy: tokio::sync::Mutex::default(),
            installing: AtomicBool::new(false),
            skip: AtomicBool::new(false),
        }
    }

    fn feed(identity: &Identity) -> Result<Feed, Option<String>> {
        let address = match debug_env("UPDATES") {
            Some(address) => address,
            None if cfg!(debug_assertions) => return Err(None),
            None => update::ADDRESS.into(),
        };
        let key = debug_env("UPDATE_KEY").map_or_else(Key::built_in, |key| Key::parse(&key))?;
        let key = key.ok_or_else(|| Some(update::NO_KEY.to_owned()))?;
        let folder = identity.updates.clone();
        // A debug build reads only what a test gives it, on this computer.
        Ok(Feed::new(&address, key, folder, cfg!(debug_assertions))?)
    }

    fn known(&self) -> MutexGuard<'_, Known> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn usable(&self) -> Result<&Feed, String> {
        let unusable = |reason: &Option<String>| {
            let not_installed = || "Updates are for the installed program only.".into();
            reason.clone().unwrap_or_else(not_installed)
        };
        self.feed.as_ref().map_err(unusable)
    }

    fn tell(&self, event: Event) {
        if let Event::Error { message } = &event {
            eprintln!("[update] {message}");
            diagnostics::write("warn", "update", "failed", &json!({ "message": message }));
        }
        if let Some(page) = &self.known().page {
            window::report(page.send(event));
        }
    }

    /// Whether closing the window should let the new version in.
    pub fn ready(&self) -> bool {
        self.known().ready.is_some()
    }

    /// This process ends for a restart of the same version.
    pub fn skip(&self) {
        self.skip.store(true, Ordering::SeqCst);
    }

    /// The newest release, if it is newer than this program.
    async fn look(&self, app: &AppHandle) -> Result<Option<Release>, String> {
        let feed = self.usable()?;
        let release = feed.latest().await?;
        if release.version <= app.package_info().version {
            return Ok(None);
        }
        let news = {
            let mut known = self.known();
            let news = known.offered.as_ref() != Some(&release);
            known.offered = Some(release.clone());
            news
        };
        if news {
            let info = Info::from(&release);
            self.tell(Event::Available { info });
        }
        Ok(Some(release))
    }

    async fn fetch(&self, app: &AppHandle, release: &Release) -> Result<(), String> {
        if self.known().ready.as_ref() == Some(release) {
            return Ok(());
        }
        let feed = self.usable()?;
        let started = Instant::now();
        let mut told = started;
        let report = |Progress { transferred, total }: Progress| {
            if told.elapsed() < PROGRESS_EVERY && transferred < total {
                return;
            }
            told = Instant::now();
            #[allow(clippy::cast_precision_loss)]
            let (done, all) = (transferred as f64, total as f64);
            self.tell(Event::Progress {
                percent: done / all * 100.0,
                bytes_per_second: done / started.elapsed().as_secs_f64().max(0.001),
                transferred,
                total,
            });
        };
        feed.download(release, report).await?;
        self.known().ready = Some(release.clone());
        let info = Info::from(release);
        self.tell(Event::Downloaded { info });
        announce(app, &release.version.to_string());
        Ok(())
    }

    /// A check, and the download it leads to.
    async fn refresh(&self, app: &AppHandle) {
        let _one = self.busy.lock().await;
        let done = async {
            let found = self.look(app).await?;
            if !self.ready() {
                self.usable()?.tidy(found.as_ref());
            }
            match found {
                Some(release) => self.fetch(app, &release).await,
                None => Ok(()),
            }
        };
        if let Err(message) = done.await {
            self.tell(Event::Error { message });
        }
    }
}

/// The tray entry and a notification, for whoever has the window closed.
fn announce(app: &AppHandle, version: &str) {
    let (target, text) = (app.clone(), version.to_owned());
    let shown = app.run_on_main_thread(move || {
        if let Err(error) = tray::set_update_ready(&target, &text) {
            eprintln!("[update] tray: {error}");
        }
    });
    window::report(shown);
    let shell = app.state::<Shell>();
    if shell.identity.hooked(&format!("notify-update {version}")) {
        return;
    }
    let clicked = app.clone();
    let shown = toast::show(
        &shell.identity.id,
        "HiChat! — Güncelleme Hazır",
        &format!("v{version} indirildi. Yeniden başlatmak için tıklayın."),
        move || request(&clicked),
    );
    if let Err(error) = shown {
        eprintln!("[update] notification: {error}");
    }
}

/// At the start and every five minutes. A build that cannot install updates
/// says so once.
pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let shell = app.state::<Shell>();
        let updates = &shell.updates;
        match &updates.feed {
            Err(None) => return,
            Err(Some(message)) => {
                let message = message.clone();
                return updates.tell(Event::Error { message });
            }
            Ok(_) => {}
        }
        loop {
            updates.refresh(&app).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// For the page, the tray and the notification. The installer starts after
/// the shell has cleaned up; see `finish`.
async fn install(app: &AppHandle) -> Result<(), String> {
    let shell = app.state::<Shell>();
    let updates = &shell.updates;
    let feed = updates.usable()?;
    if updates.installing.swap(true, Ordering::SeqCst) {
        return Ok(());
    }
    let ready = updates.known().ready.clone();
    let held = match &ready {
        Some(release) => feed.hold(release).await,
        None => Err("No update has been downloaded.".into()),
    };
    match held {
        Ok(installer) => {
            updates.known().held = Some(installer);
            crate::quit(app);
            Ok(())
        }
        Err(message) => {
            // Downloaded again at the next check.
            updates.known().ready = None;
            updates.installing.store(false, Ordering::SeqCst);
            updates.tell(Event::Error {
                message: message.clone(),
            });
            Err(message)
        }
    }
}

pub fn request(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // The page has been told already.
        let _ = install(&app).await;
    });
}

/// The last step of a quit: a downloaded version is installed, silently, and
/// started if the person asked for the restart.
pub async fn finish(app: &AppHandle) {
    let shell = app.state::<Shell>();
    let updates = &shell.updates;
    if updates.skip.load(Ordering::SeqCst) {
        return;
    }
    let (held, ready) = {
        let mut known = updates.known();
        (known.held.take(), known.ready.clone())
    };
    let restart = held.is_some();
    let installer = match (held, ready, &updates.feed) {
        (Some(installer), _, _) => installer,
        (None, Some(release), Ok(feed)) => match feed.hold(&release).await {
            Ok(installer) => installer,
            Err(message) => return updates.tell(Event::Error { message }),
        },
        _ => return,
    };
    let mut args = vec![UPDATED, SILENT];
    if restart {
        args.push(START_AFTER);
    }
    let started = run(&shell.identity, &installer, &args);
    if let Err(message) = started {
        updates.tell(Event::Error { message });
        if restart {
            // The person asked for a restart; the old version is better than none.
            let exe = std::env::current_exe().map(Command::new);
            let own = format!("{}{}", crate::RELAUNCH_FROM, std::process::id());
            if let Err(error) = exe.and_then(|mut exe| exe.arg(own).spawn()) {
                eprintln!("[update] {error}");
            }
        }
    }
}

fn run(identity: &Identity, installer: &Installer, args: &[&str]) -> Result<(), String> {
    let action = format!("install {} {}", installer.path.display(), args.join(" "));
    if identity.hooked(&action) {
        return Ok(());
    }
    // A working folder inside the program's own would keep it from being replaced.
    Command::new(&installer.path)
        .args(args)
        .current_dir(std::env::temp_dir())
        .creation_flags(DETACHED_PROCESS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| format!("The installer could not be started: {}", e.kind()))
}

#[tauri::command]
pub fn was_update_checked(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<bool> {
    trusted(&window)?;
    Ok(shell.updates.feed.is_ok())
}

/// One subscription for the page; a page that comes later hears what it missed.
#[tauri::command]
pub fn subscribe_updates(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    channel: Channel<Event>,
) -> Answer<()> {
    trusted(&window)?;
    let updates = &shell.updates;
    let (offered, ready) = {
        let mut known = updates.known();
        known.page = Some(channel);
        (known.offered.clone(), known.ready.clone())
    };
    if let Err(Some(message)) = &updates.feed {
        let message = message.clone();
        updates.tell(Event::Error { message });
    }
    if let Some(release) = &offered {
        let info = release.into();
        updates.tell(Event::Available { info });
    }
    if let Some(release) = &ready {
        let info = release.into();
        updates.tell(Event::Downloaded { info });
    }
    Ok(())
}

/// None also when it failed, which the error event says.
#[tauri::command]
pub async fn check_update(window: WebviewWindow, app: AppHandle) -> Answer<Option<Info>> {
    trusted(&window)?;
    let shell = app.state::<Shell>();
    let updates = &shell.updates;
    let found = {
        let _one = updates.busy.lock().await;
        updates.look(&app).await
    };
    match found {
        Ok(Some(release)) => {
            let next = app.clone();
            tauri::async_runtime::spawn(async move {
                next.state::<Shell>().updates.refresh(&next).await;
            });
            Ok(Some((&release).into()))
        }
        Ok(None) => Ok(None),
        Err(message) => {
            updates.tell(Event::Error { message });
            Ok(None)
        }
    }
}

#[tauri::command]
pub async fn download_update(window: WebviewWindow, app: AppHandle) -> Answer<bool> {
    trusted(&window)?;
    let shell = app.state::<Shell>();
    let updates = &shell.updates;
    let _one = updates.busy.lock().await;
    let offered = updates.known().offered.clone();
    let Some(release) = offered else {
        return Ok(false);
    };
    match updates.fetch(&app, &release).await {
        Ok(()) => Ok(true),
        Err(message) => {
            updates.tell(Event::Error { message });
            Ok(false)
        }
    }
}

#[tauri::command]
pub async fn install_update(window: WebviewWindow, app: AppHandle) -> Answer<()> {
    trusted(&window)?;
    install(&app).await
}
