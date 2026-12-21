//! pkg/logx's record pipeline for warn and error records: each record is
//! printed and, once the application sink is bound (main.go:
//! `logx.SetAppSink(svcs.AppLog.ConsumeRecord)`), copied into `app_logs`
//! the way AppLogService.ConsumeRecord does it.
//!
//! A record is a component (logx.Component's `component` attribute), a
//! message and string attributes. The pipeline bounds the message (1024
//! bytes) and each string attribute (4096), masks secret keys and keeps the
//! attributes within a 6500-byte JSON budget; records of kind
//! `http_access`, those marked `skip_app_log` and the app log's own are not
//! forwarded. Callers are switched to this layer where Go's record reaches
//! `app_logs` and a parity script reads it.

use crate::admin::applog::{AppLog, Level, is_secret_key, safe_log_string};
use crate::goresp::json_string;
use std::collections::BTreeMap;
use std::sync::OnceLock;

static SINK: OnceLock<AppLog> = OnceLock::new();

/// logx.SetAppSink.
pub fn set_app_sink(log: AppLog) {
    let _ = SINK.set(log);
}

/// A component logger's Warn.
pub fn warn(component: &str, message: &str, attrs: &[(&str, &str)]) {
    record(Level::Warn, component, message, attrs);
}

/// A component logger's Error.
pub fn error(component: &str, message: &str, attrs: &[(&str, &str)]) {
    record(Level::Error, component, message, attrs);
}

/// logx.EmitAppEvent through a component logger, outside a request (the hub
/// logs with context.Background()).
pub fn app_event(
    component: &str,
    level: Level,
    category: &str,
    user_id: Option<&str>,
    message: &str,
    metadata: &[(&str, &str)],
) {
    let code = metadata
        .iter()
        .find(|(k, _)| *k == "event_code")
        .or_else(|| metadata.iter().find(|(k, _)| *k == "event"))
        .map(|(_, v)| v.to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| format!("APP_{}", level.as_str().to_uppercase()));
    let mut attrs: Vec<(&str, &str)> = vec![("category", category), ("event_code", &code)];
    if let Some(u) = user_id {
        attrs.push(("user_id", u));
    }
    for (k, v) in metadata {
        if !matches!(*k, "category" | "user_id" | "server_id" | "event_code") {
            attrs.push((k, v));
        }
    }
    record(level, component, message, &attrs);
}

/// pipelineHandler.Handle for a warn or error record.
fn record(level: Level, component: &str, message: &str, attrs: &[(&str, &str)]) {
    let message = safe_log_string(message, 1024);
    let mut budget = 6500usize.saturating_sub(json_string(&message).len());
    let mut kept: Vec<(String, String)> = Vec::with_capacity(attrs.len() + 1);
    let (mut kind, mut skip, mut comp) = ("", false, "");
    for (key, value) in std::iter::once(&("component", component)).chain(attrs.iter()) {
        match *key {
            "component" => comp = value,
            "event_kind" => kind = value,
            "skip_app_log" => skip = *value == "true",
            _ => {}
        }
        let value = if is_secret_key(key) {
            "***".to_string()
        } else {
            safe_log_string(value, 4096)
        };
        // {"key":"value"}
        let encoded = json_string(key).len() + json_string(&value).len() + 3;
        if encoded > budget {
            continue;
        }
        budget -= encoded;
        kept.push((key.to_string(), value));
    }
    let line: String = kept
        .iter()
        .filter(|(k, _)| k != "component")
        .map(|(k, v)| format!(" {k}={v:?}"))
        .collect();
    let tag = if level == Level::Error {
        "ERROR"
    } else {
        "WARN"
    };
    eprintln!("{tag} {component} {message}{line}");
    if kind == "http_access"
        || skip
        || comp.starts_with("service.applog")
        || comp.starts_with("app_log.")
    {
        return;
    }
    if let Some(sink) = SINK.get() {
        consume_record(sink, level, &message, kept);
    }
}

/// AppLogService.ConsumeRecord.
fn consume_record(sink: &AppLog, level: Level, message: &str, attrs: Vec<(String, String)>) {
    let meta: BTreeMap<String, String> = attrs.into_iter().collect();
    let get = |k: &str| meta.get(k).map(String::as_str).unwrap_or("");
    let component = get("component");
    let mut category = if component.contains("voice") || component.contains("p2p") {
        "voice"
    } else if component.contains("auth") {
        "auth"
    } else if component.starts_with("ws") {
        "ws"
    } else if component.contains("livekit") {
        "livekit"
    } else {
        "general"
    };
    if !get("category").is_empty() {
        category = get("category");
    }
    let user = Some(get("user_id")).filter(|v| !v.is_empty());
    let server = Some(get("server_id")).filter(|v| !v.is_empty());
    sink.log(level, category, user, server, message, &meta, "");
}
