//! A 30 second performance recording that the user starts and saves. Port of
//! electron/performance-trace.ts and performance-trace-scrub.ts.
//!
//! WebView2 has no call of its own for this; its DevTools protocol has the
//! same recorder, reached inside the process and without a debugging port.
//! The recording stays in memory until the addresses and keys are removed.
use regex::Regex;
use serde_json::{Value, json};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{Manager, State, WebviewWindow};
use tokio_util::sync::CancellationToken;

use crate::commands::{Answer, failed, trusted};
use crate::{Shell, dialog, identity, webview, win};

const LENGTH: Duration = Duration::from_secs(30);
const CHUNK: usize = 4 * 1024 * 1024;
const CATEGORIES: &[&str] = &[
    "benchmark",
    "blink",
    "browser",
    "cc",
    "gpu",
    "netlog",
    "renderer.scheduler",
    "toplevel",
];

/// Works on the JSON text. Unlike Electron's rules these know the escapes
/// inside a JSON string: a quote that is part of the text ends a value, so
/// the file stays valid JSON, and an escaped `&` or `/` hides nothing.
fn scrub(text: &str) -> Result<String, regex::Error> {
    let rules = [
        r#"(?i)((?:[?&]|\\u0026)(?:token|ticket|key|code|session|auth)=)(?:[^&#"\s\\]|\\[^"])+"#,
        r#"(?i)(authorization\\?["']?\s*[:=]\s*\\?["']?)(?:(?:bearer|basic)\s+)?(?:[^"'\s,}\\]|\\[^"'])+"#,
        r#"(?i)(wss?:(?:\\?/){2}[^/"\s\\]+\\?/)(?:[^"\s\\]|\\[^"])*"#,
    ];
    let mut text = text.to_owned();
    for rule in rules {
        text = Regex::new(rule)?
            .replace_all(&text, "$1[REDACTED]")
            .into_owned();
    }
    Ok(text)
}

#[derive(Clone)]
struct Recording {
    cancel: CancellationToken,
    done: CancellationToken,
}

#[derive(Default)]
enum Step {
    #[default]
    Idle,
    Asking,
    Recording(Recording),
}

/// At most one at a time.
#[derive(Default)]
pub struct Tracer(Mutex<Step>);

struct Turn<'a>(&'a Tracer);

impl Tracer {
    fn step(&self, next: Step) -> Step {
        std::mem::replace(
            &mut *self.0.lock().unwrap_or_else(PoisonError::into_inner),
            next,
        )
    }

    fn begin(&self) -> Option<Turn<'_>> {
        let mut step = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !matches!(*step, Step::Idle) {
            return None;
        }
        *step = Step::Asking;
        Some(Turn(self))
    }

    fn recording(&self) -> Option<Recording> {
        match &*self.0.lock().unwrap_or_else(PoisonError::into_inner) {
            Step::Recording(recording) => Some(recording.clone()),
            _ => None,
        }
    }

    /// Ends a recording without saving it.
    pub fn stop(&self) {
        if let Some(recording) = self.recording() {
            recording.cancel.cancel();
        }
    }

    /// False when nothing is being recorded; else returns when it has ended.
    async fn cancel(&self) -> bool {
        let Some(recording) = self.recording() else {
            return false;
        };
        recording.cancel.cancel();
        recording.done.cancelled().await;
        true
    }
}

impl Turn<'_> {
    fn record(&self) -> CancellationToken {
        let recording = Recording {
            cancel: CancellationToken::new(),
            done: CancellationToken::new(),
        };
        let cancel = recording.cancel.clone();
        self.0.step(Step::Recording(recording));
        cancel
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Step::Recording(recording) = self.0.step(Step::Idle) {
            recording.done.cancel();
        }
    }
}

/// None when it was cancelled.
async fn record(
    window: &WebviewWindow,
    turn: &Turn<'_>,
    length: Duration,
) -> Answer<Option<String>> {
    let complete = webview::devtools_event(window, "Tracing.tracingComplete").await?;
    let start = json!({
        "transferMode": "ReturnAsStream",
        "traceConfig": {
            "recordMode": "recordUntilFull",
            "includedCategories": CATEGORIES,
            "excludedCategories": ["disabled-by-default-memory-infra"],
        },
    });
    webview::devtools(window, "Tracing.start", &start).await?;
    let cancel = turn.record();
    let cancelled = tokio::select! {
        () = cancel.cancelled() => true,
        () = tokio::time::sleep(length) => false,
    };
    webview::devtools(window, "Tracing.end", &json!({})).await?;
    let ended = complete.wait().await?;
    let stream = ended["stream"].as_str().ok_or("the recording is empty")?;
    let text = if cancelled || cancel.is_cancelled() {
        None
    } else {
        read(window, stream, &cancel).await?
    };
    webview::devtools(window, "IO.close", &json!({ "handle": stream })).await?;
    Ok(text)
}

async fn read(
    window: &WebviewWindow,
    stream: &str,
    cancel: &CancellationToken,
) -> Answer<Option<String>> {
    let mut all = Vec::new();
    loop {
        let part = json!({ "handle": stream, "size": CHUNK });
        let part = webview::devtools(window, "IO.read", &part).await?;
        let data = part["data"].as_str().unwrap_or_default();
        if part["base64Encoded"] == json!(true) {
            all.extend(win::decode_base64(data).map_err(failed)?);
        } else {
            all.extend_from_slice(data.as_bytes());
        }
        if cancel.is_cancelled() {
            return Ok(None);
        }
        if part["eof"] == json!(true) {
            return String::from_utf8(all).map(Some).map_err(failed);
        }
    }
}

#[tauri::command]
pub async fn capture_performance_trace(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<Value> {
    trusted(&window)?;
    let turn = shell
        .trace
        .begin()
        .ok_or("performance trace already active")?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let choice = dialog::Save {
        title: Some("HiChat! performance trace"),
        name: format!("hichat-performance-{}.json", now.as_millis()),
        folder: window.path().download_dir().ok(),
        kind: "JSON trace",
        extension: "json",
    };
    let nothing = json!({ "saved": false, "cancelled": true });
    let Some(target) = dialog::ask(&window, choice).await? else {
        return Ok(nothing);
    };
    let length = identity::debug_env("TRACE_MS").and_then(|ms| ms.parse().ok());
    let length = length.map_or(LENGTH, Duration::from_millis);
    let Some(text) = record(&window, &turn, length).await? else {
        return Ok(nothing);
    };
    let path = target.to_string_lossy().into_owned();
    tokio::task::spawn_blocking(move || {
        std::fs::write(target, scrub(&text).map_err(failed)?).map_err(failed)
    })
    .await
    .map_err(failed)??;
    Ok(json!({ "saved": true, "cancelled": false, "path": path }))
}

#[tauri::command]
pub async fn cancel_performance_trace(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<bool> {
    trusted(&window)?;
    Ok(shell.trace.cancel().await)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_socket_addresses_are_removed() {
        for (text, wanted) in [
            (
                "https://x.test/a?token=abc&b=1&KEY=q#f",
                "https://x.test/a?token=[REDACTED]&b=1&KEY=[REDACTED]#f",
            ),
            (
                "Authorization: Bearer abc.def, x",
                "Authorization: [REDACTED], x",
            ),
            ("authorization=abc}", "authorization=[REDACTED]}"),
            (
                "wss://x.test/ws?ticket=1 next",
                "wss://x.test/[REDACTED] next",
            ),
            ("monkey=1&donkey=2", "monkey=1&donkey=2"),
        ] {
            assert_eq!(scrub(text).expect("rules"), wanted);
        }
    }

    #[test]
    fn json_stays_valid_and_escapes_hide_nothing() {
        let inner = json!({
            "authorization": "Bearer secret-1",
            "url": "https://x.test/?code=secret-2",
            "socket": "wss://x.test/secret-3",
            "end": "https://x.test/?key=secret-4\\",
        });
        let text = json!({ "events": [inner.to_string(), inner, "kept" ] }).to_string();
        let more = r#"["https:\/\/x.test\/?a=1\u0026token=secret-5\u0026b","ws:\/\/x\/secret-6"]"#;
        for text in [text.as_str(), more] {
            let clean = scrub(text).expect("rules");
            assert!(!clean.contains("secret-"), "{clean}");
            serde_json::from_str::<Value>(&clean).expect("valid JSON");
        }
        assert!(scrub(&text).expect("rules").contains("kept"));
    }

    #[tokio::test]
    async fn one_recording_at_a_time_and_cancelling_waits_for_its_end() {
        let tracer = Tracer::default();
        assert!(!tracer.cancel().await);
        let turn = tracer.begin().expect("free");
        assert!(tracer.begin().is_none());
        // The dialog is still open: nothing to cancel.
        assert!(!tracer.cancel().await);
        let cancel = turn.record();
        let (cancelled, ()) = tokio::join!(tracer.cancel(), async move {
            cancel.cancelled().await;
            drop(turn);
        });
        assert!(cancelled);
        assert!(tracer.begin().is_some());
    }
}
