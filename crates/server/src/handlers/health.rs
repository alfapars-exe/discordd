//! GET /api/health, /api/ready, /api/version (server/health.go, routes_static.go).

use crate::goresp::{encode, json_response};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::{HeaderValue, StatusCode, header};
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub fn health(app: Arc<App>, _ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let state = &app.state;
        let mut status = "ok";
        let mut checks = Map::new();
        let snap = state.readiness();
        checks.insert("readiness_polled".into(), Value::Bool(snap.is_some()));
        if let Some(s) = snap {
            checks.insert("database".into(), Value::Bool(s.db_ok));
            checks.insert("livekit_configured".into(), Value::Bool(s.livekit_ok));
            checks.insert(
                "last_checked_seconds_ago".into(),
                json!(s.checked_at.elapsed().as_secs()),
            );
            if !s.db_ok {
                status = "degraded";
            }
        }
        checks.insert(
            "livekit_reachable".into(),
            Value::Bool(state.livekit_reachable()),
        );
        // The cleanup status keeps Go's struct field order: a placeholder in
        // the sorted map, replaced after encoding.
        const CLEANUP: &str = "\u{1}account_asset_cleanup\u{1}";
        let cleanup = app.uploads.cleanup.status();
        checks.insert(
            "account_asset_cleanup".into(),
            Value::String(CLEANUP.into()),
        );
        if cleanup.degraded(crate::gotime::now_nanos()) {
            status = "degraded";
        }
        let body = json!({
            "status": status,
            "service": "hichat",
            "uptime_seconds": state.uptime_seconds(),
            "checks": Value::Object(checks),
        });
        let text = encode(&body).replacen(
            "\"\\u0001account_asset_cleanup\\u0001\"",
            &cleanup.json(),
            1,
        );
        json_response(StatusCode::OK, text)
    })
}

pub fn ready(app: Arc<App>, _ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let state = &app.state;
        let db_ok = state.ping().await;
        let (status, code) = if db_ok {
            ("ready", StatusCode::OK)
        } else {
            ("degraded", StatusCode::SERVICE_UNAVAILABLE)
        };
        let body = json!({
            "status": status,
            "service": "hichat",
            "uptime_seconds": state.uptime_seconds(),
            "checks": { "database": db_ok, "livekit_configured": state.livekit_configured },
        });
        json_response(code, encode(&body))
    })
}

pub fn version(app: Arc<App>, _ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        // fmt.Fprintf(w, `{"version":"%s"}`, startupID): no trailing newline.
        let mut res = json_response(
            StatusCode::OK,
            format!("{{\"version\":\"{}\"}}", app.state.startup_id),
        );
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        res
    })
}
