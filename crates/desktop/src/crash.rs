//! What to do when a part of the app dies. Port of electron/crash-reporter.ts,
//! and more than that: WebView2 leaves it to the shell to load the page again.
//!
//! The details go to `last-crash.json` at once, because nothing can be sent at
//! that moment; the page reports them after the next login. Only the latest
//! crash is kept.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SHUTTINGDOWN};

use crate::commands::{Answer, trusted};
use crate::files::write_atomic;
use crate::window::{self, MAIN, Reopen};
use crate::{Shell, clock, diagnostics};

/// Arguments of a shell that replaces one whose browser process died.
pub const RECOVERED: &str = "--recovered=";
const RECOVERIES: usize = 3;
const RECOVERY_WINDOW: Duration = Duration::from_secs(600);

#[derive(Clone, Copy, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    RenderProcessGone,
    ChildProcessGone,
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Crash {
    kind: Kind,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    process_type: Option<String>,
    occurred_at: String,
}

/// What WebView2 said about a process.
pub struct Failure {
    pub kind: COREWEBVIEW2_PROCESS_FAILED_KIND,
    pub reason: COREWEBVIEW2_PROCESS_FAILED_REASON,
    pub exit_code: i32,
    pub description: String,
}

impl Failure {
    /// In Electron's words, which the server's telemetry knows.
    fn reason(&self) -> &'static str {
        match self.reason {
            COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED => "killed",
            COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED => "crashed",
            COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY => "oom",
            COREWEBVIEW2_PROCESS_FAILED_REASON_LAUNCH_FAILED => "launch-failed",
            COREWEBVIEW2_PROCESS_FAILED_REASON_PROFILE_DELETED => "profile-deleted",
            _ => "abnormal-exit",
        }
    }

    /// None when no process ended.
    fn crash(&self) -> Option<Crash> {
        let process = match self.kind {
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => return None,
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => None,
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => Some("Browser"),
            COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => Some("Frame"),
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => Some("GPU"),
            COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => Some("Utility"),
            COREWEBVIEW2_PROCESS_FAILED_KIND_SANDBOX_HELPER_PROCESS_EXITED => {
                Some("Sandbox helper")
            }
            _ => Some("Unknown"),
        };
        Some(Crash {
            kind: match process {
                None => Kind::RenderProcessGone,
                Some(_) => Kind::ChildProcessGone,
            },
            reason: self.reason().into(),
            exit_code: Some(self.exit_code),
            service_name: Some(self.description.clone()).filter(|d| !d.is_empty()),
            process_type: process.map(Into::into),
            occurred_at: clock::iso_now(),
        })
    }
}

fn record(path: &Path, crash: &Crash) {
    let written = serde_json::to_vec(crash)
        .map_err(|e| e.to_string())
        .and_then(|bytes| write_atomic(path, &bytes).map_err(|e| e.to_string()));
    if let Err(error) = written {
        eprintln!("[crash] not recorded: {error}");
    }
}

/// The record stays. A damaged one counts as none.
pub fn peek(path: &Path) -> Option<Crash> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The newest dump. Which dump belongs to which crash is not known, but there
/// is one HiChat at a time.
pub fn newest_dump(folder: Option<&PathBuf>) -> Option<PathBuf> {
    let folder = folder?;
    ["", "reports", "pending", "completed"]
        .iter()
        .filter_map(|sub| std::fs::read_dir(folder.join(sub)).ok())
        .flat_map(|entries| entries.flatten())
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "dmp"))
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max()
        .map(|(_, path)| path)
}

/// Removed before it is returned: a report may be lost, but is not sent twice.
fn consume(path: &Path, dumps: Option<&PathBuf>) -> Option<Value> {
    let crash = peek(path);
    let _ = std::fs::remove_file(path);
    let mut crash = serde_json::to_value(crash?).ok()?;
    // Looked for now: it may not have been written yet when the event came.
    if let Some(dump) = newest_dump(dumps) {
        crash["dumpFile"] = json!(dump.file_name()?.to_string_lossy());
    }
    Some(crash)
}

#[tauri::command]
pub fn consume_last_crash(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<Option<Value>> {
    trusted(&window)?;
    Ok(consume(&shell.identity.last_crash, shell.dumps.get()))
}

/// When the page or the browser process was last brought back. A crash that
/// always returns must end in a message, not in a loop.
#[derive(Default)]
pub struct Recoveries(Mutex<Vec<u64>>);

impl Recoveries {
    /// From the argument of the shell that this one replaces.
    pub fn from_args(mut args: impl Iterator<Item = String>) -> Self {
        let times = args.find_map(|arg| {
            let times = arg.strip_prefix(RECOVERED)?.split(',');
            Some(times.filter_map(|time| time.parse().ok()).collect())
        });
        Self(Mutex::new(times.unwrap_or_default()))
    }

    fn to_arg(&self) -> String {
        let times = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let times: Vec<String> = times.iter().map(u64::to_string).collect();
        format!("{RECOVERED}{}", times.join(","))
    }

    /// Whether one more is allowed, which then counts.
    fn allow(&self, now: Duration) -> bool {
        let millis = |time: Duration| u64::try_from(time.as_millis()).unwrap_or(u64::MAX);
        let since = millis(now.saturating_sub(RECOVERY_WINDOW));
        let mut times = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        times.retain(|time| *time > since);
        if times.len() >= RECOVERIES {
            return false;
        }
        times.push(millis(now));
        true
    }
}

fn windows_is_ending() -> bool {
    // SAFETY: only reads a number.
    unsafe { GetSystemMetrics(SM_SHUTTINGDOWN) != 0 }
}

/// Runs on the main thread, inside WebView2's event.
pub fn process_failed(app: &AppHandle, failure: &Failure) {
    let shell = app.state::<Shell>();
    let page = failure.kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED;
    let browser = failure.kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED;
    if page || browser {
        shell.retire_page();
        // Nobody is left to tell about the recording.
        shell.trace.stop();
        shell.media.process_failed();
    } else if failure.kind == COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED {
        shell.media.gpu_failed();
    }
    if shell.shutdown.quitting() || windows_is_ending() {
        return;
    }
    let Some(crash) = failure.crash() else {
        diagnostics::write("warn", "crash", "render_process_unresponsive", &Value::Null);
        return;
    };
    eprintln!("[crash] {crash:?}");
    record(&shell.identity.last_crash, &crash);
    let event = match crash.kind {
        Kind::RenderProcessGone => "render_process_gone",
        Kind::ChildProcessGone => "child_process_gone",
    };
    let meta = json!({
        "reason": crash.reason, "exitCode": crash.exit_code,
        "serviceName": crash.service_name, "type": crash.process_type,
    });
    diagnostics::write("error", "crash", event, &meta);
    diagnostics::flush();
    // WebView2 starts the other processes again itself.
    if page || browser {
        let app = app.clone();
        // Not here: the event must end before the page is touched.
        tauri::async_runtime::spawn(async move {
            let target = app.clone();
            let _ = app.run_on_main_thread(move || recover(&target, browser));
        });
    }
}

fn recover(app: &AppHandle, browser: bool) {
    let shell = app.state::<Shell>();
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    if shell.shutdown.quitting() {
        return;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let result = if !shell.recoveries.allow(now) {
        Err("it stopped too many times in a short time".into())
    } else if browser {
        // Every WebView2 object of this process is dead with it.
        let args = [shell.recoveries.to_arg(), Reopen::like(&window).to_arg()];
        crate::restart(app, &args)
    } else {
        window.reload().map_err(|e| e.to_string())
    };
    match result {
        Ok(()) => {
            let how = if browser { "relaunch" } else { "reload" };
            diagnostics::write("info", "crash", "recovered", &json!({ "how": how }));
        }
        Err(error) => {
            let _ = shell.relay.jar.flush();
            window::report(window.hide());
            crate::fatal(
                &shell.identity,
                &format!("HiChat's display process has stopped: {error}\n\nStart HiChat again."),
            );
        }
    }
}

/// The end of a path only: the start names the folders of whoever built it.
fn place(file: &str, line: u32) -> String {
    let parts: Vec<&str> = file.split(['/', '\\']).collect();
    format!(
        "{}:{line}",
        parts[parts.len().saturating_sub(3)..].join("/")
    )
}

/// Records every panic of the shell, also one that ends only a task.
pub fn watch_panics(path: PathBuf) {
    let print = std::panic::take_hook();
    let path = Arc::new(path);
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        let at = info.location().map(|at| place(at.file(), at.line()));
        // A text made while running could contain anything; a literal cannot.
        let message = info.payload().downcast_ref::<&'static str>();
        diagnostics::write_from_panic("shell_panic", &json!({ "at": at, "message": message }));
        record(
            &path,
            &Crash {
                kind: Kind::ChildProcessGone,
                reason: "panic".into(),
                exit_code: None,
                service_name: at,
                process_type: Some("Shell".into()),
                occurred_at: clock::iso_now(),
            },
        );
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    fn failure(
        kind: COREWEBVIEW2_PROCESS_FAILED_KIND,
        reason: COREWEBVIEW2_PROCESS_FAILED_REASON,
    ) -> Failure {
        Failure {
            kind,
            reason,
            exit_code: -1,
            description: String::new(),
        }
    }

    #[test]
    fn failures_are_described_as_electron_does() {
        let page = failure(
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_REASON_OUT_OF_MEMORY,
        );
        let mut value = serde_json::to_value(page.crash().expect("crash")).expect("json");
        assert!(
            value["occurredAt"]
                .as_str()
                .is_some_and(|t| t.ends_with('Z'))
        );
        value["occurredAt"] = json!("");
        assert_eq!(
            value,
            json!({ "kind": "render-process-gone", "reason": "oom", "exitCode": -1, "occurredAt": "" })
        );
        let browser = failure(
            COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_REASON_TERMINATED,
        );
        let browser = browser.crash().expect("crash");
        assert_eq!(
            (
                browser.kind,
                &*browser.reason,
                browser.process_type.as_deref()
            ),
            (Kind::ChildProcessGone, "killed", Some("Browser"))
        );
        let slow = failure(
            COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE,
            COREWEBVIEW2_PROCESS_FAILED_REASON_UNRESPONSIVE,
        );
        assert!(slow.crash().is_none());
    }

    #[test]
    fn a_record_is_read_once_and_names_the_newest_dump() {
        let dir = test_dir("crash");
        let path = dir.join("last-crash.json");
        let dumps = dir.join("dumps");
        assert_eq!(consume(&path, Some(&dumps)), None);
        std::fs::create_dir_all(dumps.join("reports")).expect("folder");
        for (name, age) in [("old.dmp", 60), ("reports/new.dmp", 5), ("newest.txt", 0)] {
            let file = std::fs::File::create(dumps.join(name)).expect("file");
            file.set_modified(SystemTime::now() - Duration::from_secs(age))
                .expect("time");
        }
        let crash = failure(
            COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED,
            COREWEBVIEW2_PROCESS_FAILED_REASON_CRASHED,
        );
        let crash = crash.crash().expect("crash");
        record(&path, &crash);
        assert_eq!(peek(&path), Some(crash));
        let consumed = consume(&path, Some(&dumps)).expect("record");
        assert_eq!(consumed["processType"], json!("GPU"));
        assert_eq!(consumed["dumpFile"], json!("new.dmp"));
        assert_eq!(consume(&path, Some(&dumps)), None);
        // A damaged record is removed too.
        std::fs::write(&path, "{").expect("write");
        assert_eq!(consume(&path, None), None);
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn recoveries_are_bounded_also_across_restarts() {
        let at = |seconds: u64| Duration::from_secs(1_000_000 + seconds);
        let first = Recoveries::default();
        assert!(first.allow(at(0)) && first.allow(at(1)));
        let args = ["exe".into(), "--recovered=x".into()];
        assert!(Recoveries::from_args(args.into_iter()).allow(at(0)));
        let next = Recoveries::from_args([first.to_arg()].into_iter());
        assert!(next.allow(at(2)));
        assert!(!next.allow(at(3)));
        // Refusals do not count.
        assert!(next.allow(at(600)));
        assert!(!next.allow(at(600)));
    }

    #[test]
    fn a_place_does_not_name_the_builders_folders() {
        assert_eq!(
            place(r"C:\Users\someone\registry\tao-1\src\window.rs", 7),
            "tao-1/src/window.rs:7"
        );
        assert_eq!(place("src/main.rs", 1), "src/main.rs:1");
    }
}
