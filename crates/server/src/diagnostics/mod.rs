//! Diagnostics.Report (handlers/diagnostics.go): a signed-in user's log
//! bundle, mailed to DIAG_REPORT_TO in the background. The answer is always
//! 204 once the upload parsed; at most four mails are in flight, and a
//! report that finds them all busy is dropped with a warning in the app log.

use crate::admin::applog::Level;
use crate::goresp::error_message;
use crate::uploads::multipart::parse_limited_n;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

/// maxDiagnosticsDescriptionLen.
const MAX_DESCRIPTION: usize = 4000;
/// maxConcurrentDiagnosticsEmails.
const MAX_CONCURRENT: usize = 4;
/// diagnosticsEmailTimeout.
const EMAIL_TIMEOUT: Duration = Duration::from_secs(60);
/// The attachment's fixed name.
const FILENAME: &str = "hichat-diagnostics.json.gz";

pub struct Diagnostics {
    /// cfg.DiagSMTP.To (DIAG_REPORT_TO); empty disables the mail.
    report_to: String,
    /// cfg.Upload.MaxSize: the bundle's cap.
    max_size: i64,
    emails: Arc<Semaphore>,
    /// h.stopped, under the lock queueEmail holds.
    stopped: std::sync::Mutex<bool>,
    /// h.lifecycle's cancellation.
    cancel: tokio::sync::watch::Sender<bool>,
}

impl Diagnostics {
    pub fn new(max_size: i64) -> Diagnostics {
        Diagnostics {
            report_to: std::env::var("DIAG_REPORT_TO").unwrap_or_default(),
            max_size,
            emails: Arc::new(Semaphore::new(MAX_CONCURRENT)),
            stopped: std::sync::Mutex::new(false),
            cancel: tokio::sync::watch::channel(false).0,
        }
    }

    /// DiagnosticsHandler.Stop: no further mail is queued, the sends in
    /// flight are cancelled (each records `diagnostics_email_failed`), and
    /// the call returns when every worker has ended.
    pub async fn stop(&self) {
        *self.stopped.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.cancel.send_replace(true);
        // h.workers.Wait(): every permit is back.
        let _all = self.emails.acquire_many(MAX_CONCURRENT as u32).await;
    }
}

/// r.FormValue: the URL query's value first, then the form's; as bytes.
fn form_value(ctx: &Ctx, form: &crate::uploads::multipart::Form, key: &str) -> Vec<u8> {
    let from_query = crate::auth::handlers::query_all(ctx.request.uri().query(), key);
    match from_query.into_iter().next() {
        Some(v) => v,
        None => form.value(key).as_bytes().to_vec(),
    }
}

/// pkg.ErrText of a send error.
fn send_error_text(e: &crate::email::resend::SendError) -> String {
    match e {
        crate::email::resend::SendError::Immutable => {
            "provider rejected immutable email payload".to_string()
        }
        crate::email::resend::SendError::Failed(t) => t.clone(),
    }
}

fn meta(pairs: &[(&str, String)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

/// POST /api/diagnostics-report.
pub fn report(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let (uid, reporter) = (user.id.clone(), user.username.clone());
        let max = app.diagnostics.max_size;
        let Ok(form) = parse_limited_n(&mut ctx, max, 1).await else {
            return error_message(StatusCode::BAD_REQUEST, "invalid multipart form");
        };
        let mut description = form_value(&ctx, &form, "description");
        description.truncate(MAX_DESCRIPTION);
        let description = crate::gojson::go_lossy(&description);
        let Some(file) = form.file("file") else {
            return error_message(StatusCode::BAD_REQUEST, "file is required");
        };
        let mut data = file.data.clone();
        data.truncate(usize::try_from(max.max(0)).unwrap_or(usize::MAX));
        queue_email(&app, &ctx, uid, reporter, description, data);
        let mut res = Response::new(Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        res
    })
}

/// queueEmail.
fn queue_email(
    app: &Arc<App>,
    ctx: &Ctx,
    uid: String,
    reporter: String,
    description: String,
    data: Vec<u8>,
) {
    let d = &app.diagnostics;
    let stopped = d.stopped.lock().unwrap_or_else(|e| e.into_inner());
    if *stopped {
        return;
    }
    let Some(sender) = app.email.sender.clone() else {
        return;
    };
    if d.report_to.is_empty() {
        return;
    }
    let Ok(permit) = d.emails.clone().try_acquire_owned() else {
        app.admin.app_log.log(
            Level::Warn,
            "general",
            Some(&uid),
            None,
            "diagnostics_email_skipped_backpressure",
            &meta(&[("bytes", data.len().to_string())]),
            &ctx.request_id,
        );
        return;
    };
    let mut cancelled = d.cancel.subscribe();
    drop(stopped);
    let app = app.clone();
    tokio::spawn(async move {
        let _permit = permit;
        let to = app.diagnostics.report_to.clone();
        // context.WithTimeout(h.lifecycle, diagnosticsEmailTimeout): the
        // context's deadline comes before the client's own minute, so a
        // timeout reads `Post "<url>": context deadline exceeded`; Stop
        // cancels the lifecycle under it.
        let deadline = std::time::Instant::now() + EMAIL_TIMEOUT;
        let sent = tokio::select! {
            biased;
            _ = cancelled.wait_for(|c| *c) => None,
            sent = sender.send_diagnostics(&to, &reporter, &description, FILENAME, &data, deadline) => Some(sent),
        };
        let log = &app.admin.app_log;
        let Some(sent) = sent else {
            // The lifecycle context was cancelled under the request: the
            // HTTP client's error, wrapped by SendDiagnosticsReport.
            log.log(
                Level::Error,
                "general",
                Some(&uid),
                None,
                "diagnostics_email_failed",
                &meta(&[("error", sender.diagnostics_canceled_text())]),
                "",
            );
            return;
        };
        match sent {
            Ok(()) => log.log(
                Level::Info,
                "general",
                Some(&uid),
                None,
                "diagnostics_email_sent",
                &meta(&[("to", to.clone()), ("bytes", data.len().to_string())]),
                "",
            ),
            Err(e) => log.log(
                Level::Error,
                "general",
                Some(&uid),
                None,
                "diagnostics_email_failed",
                &meta(&[("error", send_error_text(&e))]),
                "",
            ),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The record of a send Stop cancelled: SendDiagnosticsReport's wrap
    /// over net/http's `Post "<url>": context canceled`, with the URL the
    /// client posts to.
    #[test]
    fn a_cancelled_send_reads_like_go() {
        let sender = |base: &str| {
            crate::email::Sender::from_env(|k| match k {
                "RESEND_API_KEY" => Some("re_x".into()),
                "RESEND_FROM" => Some("noreply@hichat.test".into()),
                "APP_URL" => Some("http://localhost/".into()),
                "RESEND_BASE_URL" => Some(base.into()),
                _ => None,
            })
            .expect("configured")
        };
        assert_eq!(
            sender("https://api.resend.com/").diagnostics_canceled_text(),
            "failed to send diagnostics report: Post \"https://api.resend.com/emails\": context canceled"
        );
        assert_eq!(
            sender("http://127.0.0.1:9501/v1/x?q=1").diagnostics_canceled_text(),
            "failed to send diagnostics report: Post \"http://127.0.0.1:9501/v1/emails\": context canceled"
        );
    }

    /// DiagnosticsHandler.Stop: the lifecycle is cancelled under the mails
    /// in flight, and Stop returns only when their workers have ended.
    #[tokio::test]
    async fn stop_cancels_and_waits_for_the_mails_in_flight() {
        let d = Arc::new(Diagnostics::new(1024));
        let permit = d.emails.clone().try_acquire_owned().expect("a free slot");
        let mut cancelled = d.cancel.subscribe();
        let worker = tokio::spawn(async move {
            let _permit = permit;
            cancelled.wait_for(|c| *c).await.expect("the stop");
            // The failed send's record is written before the worker ends.
            tokio::time::sleep(Duration::from_millis(80)).await;
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!worker.is_finished(), "nothing cancels a send before Stop");
        let started = std::time::Instant::now();
        d.stop().await;
        assert!(worker.is_finished());
        assert!(started.elapsed() >= Duration::from_millis(70));
        // queueEmail returns before anything else from now on.
        assert!(*d.stopped.lock().unwrap());
        // A second Stop finds nothing to wait for.
        let again = std::time::Instant::now();
        d.stop().await;
        assert!(again.elapsed() < Duration::from_millis(50));
    }
}
