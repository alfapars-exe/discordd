//! handlers/dm.go and handlers/dm_send_files.go (JSON sends only), plus
//! the settings and roster handlers re-exported from their modules.

use super::repo::Update;
use super::service::{Cursor, SendRequest};
use crate::auth::handlers::{body_limit, go_atoi, query_get, read_body, with_retry_after};
use crate::gojson::{self, DecodeError, Field, Kind, Value};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, error_message};
use crate::ratelimit::format_retry_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

pub use super::roster::get as device_roster;
pub use super::settings::{
    get_settings, hide as hide_dm, mute as mute_dm, pin as pin_conversation, unhide as unhide_dm,
    unmute as unmute_dm, unpin as unpin_conversation,
};

fn invalid_body() -> Response<Body> {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

fn user_of(ctx: &Ctx) -> Result<String, Response<Body>> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn opt(f: &Field) -> Option<String> {
    match f {
        Field::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn reply(result: Result<String, GoError>, status: StatusCode, request_id: &str) -> Response<Body> {
    match result {
        Ok(json) => goresp::success(status, &json),
        Err(e) => goresp::error(&e, request_id),
    }
}

fn no_content() -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}

fn status(text: &str) -> String {
    Obj::new().str("status", text).finish()
}

/// isMultipart: a case-sensitive "multipart/form-data" prefix.
fn is_multipart(ctx: &Ctx) -> bool {
    ctx.request
        .headers()
        .get("content-type")
        .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"))
}

fn too_many(what: &str, seconds: u64) -> Response<Body> {
    with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many {what}, please wait {}",
                format_retry_message(seconds)
            ),
        ),
        seconds,
    )
}

/// strconv.Atoi limited to 1..=100, else the default.
fn page_limit(raw: &str, default: i64) -> i64 {
    match go_atoi(raw) {
        Some(n) if (1..=100).contains(&n) => n,
        _ => default,
    }
}

/// GET /api/dms.
pub fn list_channels(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        reply(app.dms.list(&user).await, StatusCode::OK, &ctx.request_id)
    })
}

/// GET /api/dms/send-capabilities (a Go map: sorted keys).
pub fn send_capabilities(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let _ = &ctx;
        let json = Obj::new()
            .raw("dm_device_roster_version", "1")
            .raw("group_dm_device_roster_version", "1")
            .raw("max_upload_file_bytes", &app.dms.max_upload.to_string())
            .raw("multipart_idempotency_version", "1")
            .raw("text_idempotency_version", "1")
            .finish();
        goresp::success(StatusCode::OK, &json)
    })
}

/// GET /api/dms/{channelId}/events.
pub fn get_events(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let raw = query_get(ctx.request.uri().query(), "after");
        let after = match parse_int64(&raw) {
            Some(n) if n >= 0 => n,
            _ => return error_message(StatusCode::BAD_REQUEST, "valid after cursor required"),
        };
        let channel = ctx.path_value("channelId");
        reply(
            app.dms.events(&user, &channel, after).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// strconv.ParseInt(s, 10, 64).
fn parse_int64(s: &str) -> Option<i64> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<i64>().ok()
}

/// POST /api/dms/{channelId}/read.
pub fn mark_read(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("message_id", Kind::Str)]);
        if matches!(decoded, Err(e) if e != DecodeError::Eof) {
            return invalid_body();
        }
        let id = f[0].string().trim().to_string();
        let message = (!id.is_empty()).then_some(id.as_str());
        match app.dms.mark_read(&user, &channel, message).await {
            Ok(()) => goresp::success(
                StatusCode::OK,
                &Obj::new().str("message", "marked as read").finish(),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms/{channelId}/unread.
pub fn mark_unread(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("message_id", Kind::Str)]);
        let id = f[0].string().trim().to_string();
        if decoded.is_err() || id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "message_id is required");
        }
        match app.dms.mark_unread(&user, &channel, &id).await {
            Ok(n) => goresp::success(
                StatusCode::OK,
                &Obj::new().raw("unread_count", &n.to_string()).finish(),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms.
pub fn create_or_get_channel(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("user_id", Kind::Str)]);
        if decoded.is_err() {
            return invalid_body();
        }
        let other = f[0].string();
        if other.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "user_id is required");
        }
        reply(
            app.dms.get_or_create(&user, &other).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// POST /api/dms/channels/{channelId}/accept.
pub fn accept_request(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.dms.accept(&user, &channel).await {
            Ok(()) => no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms/channels/{channelId}/decline.
pub fn decline_request(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.dms.decline(&user, &channel).await {
            Ok(()) => no_content(),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms/self.
pub fn get_or_create_self_channel(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        reply(
            app.dms.self_channel(&user).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// GET /api/dms/{channelId}/messages.
pub fn get_messages(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let raw = ctx.request.uri().query();
        let before = query_get(raw, "before");
        let around = query_get(raw, "around");
        let after = query_get(raw, "after");
        if [&before, &around, &after]
            .iter()
            .filter(|v| !v.is_empty())
            .count()
            > 1
        {
            return error_message(
                StatusCode::BAD_REQUEST,
                "before, around and after are mutually exclusive",
            );
        }
        let limit = page_limit(&query_get(raw, "limit"), 50);
        let cursor = if !around.is_empty() {
            Cursor::Around(around)
        } else if !after.is_empty() {
            Cursor::After(after)
        } else {
            Cursor::Before(before)
        };
        reply(
            app.dms.history(&user, &channel, cursor, limit).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// The upload_manifest field's type check ([]DMUploadDigest): its length,
/// or None when json.Decode would fail on it.
fn manifest_len(body: &[u8]) -> Option<usize> {
    const FIELDS: [&str; 8] = [
        "upload_manifest",
        "client_message_id",
        "content",
        "reply_to_id",
        "encryption_version",
        "ciphertext",
        "sender_device_id",
        "e2ee_metadata",
    ];
    let Ok(Value::Object(members)) = gojson::first_value(body) else {
        return Some(0);
    };
    let mut len = 0;
    let mut valid = true;
    for (k, v) in &members {
        if gojson::field_index(&FIELDS, k) != Some(0) {
            continue;
        }
        match v {
            Value::Null => len = 0,
            Value::Array(items) => {
                len = items.len();
                for item in items {
                    match item {
                        Value::Null => {}
                        Value::Object(fields) => {
                            for (fk, fv) in fields {
                                let names = ["filename", "size", "mime", "sha256"];
                                let ok = match (gojson::field_index(&names, fk), fv) {
                                    (None, _) | (_, Value::Null) => true,
                                    (Some(1), Value::Num(n)) => gojson::go_int(n).is_some(),
                                    (Some(1), _) => false,
                                    (Some(_), Value::Str(_)) => true,
                                    (Some(_), _) => false,
                                };
                                valid &= ok;
                            }
                        }
                        _ => valid = false,
                    }
                }
            }
            _ => valid = false,
        }
    }
    valid.then_some(len)
}

fn send(app: Arc<App>, mut ctx: Ctx, require_receipt: bool) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let d = &app.dms;
        // limiters.DMMessage, shared with group DM sends.
        let limiter = &app.groups.message_limiter;
        if !limiter.allow(&user) {
            return too_many("messages", limiter.cooldown_seconds(&user));
        }
        if is_multipart(&ctx) {
            let uploads = &app.messages.upload_limiter;
            if !uploads.allow(&user) {
                return too_many("uploads", uploads.cooldown_seconds(&user));
            }
            return send_multipart(&app, &mut ctx, &channel, &user, require_receipt).await;
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("client_message_id", Kind::Str),
                ("content", Kind::Str),
                ("reply_to_id", Kind::OptStr),
                ("encryption_version", Kind::Int),
                ("ciphertext", Kind::OptStr),
                ("sender_device_id", Kind::OptStr),
                ("e2ee_metadata", Kind::OptStr),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let Some(manifest_len) = manifest_len(&body) else {
            return invalid_body();
        };
        let req = SendRequest {
            manifest_len,
            client_message_id: f[0].string(),
            content: f[1].string(),
            reply_to_id: opt(&f[2]),
            encryption_version: f[3].int().unwrap_or(0),
            ciphertext: opt(&f[4]),
            sender_device_id: opt(&f[5]),
            e2ee_metadata: opt(&f[6]),
            ..Default::default()
        };
        if require_receipt && !super::service::valid_send_key(&req.client_message_id) {
            return error_message(StatusCode::BAD_REQUEST, "client_message_id is required");
        }
        let msg = match d.send(&user, &channel, req).await {
            Ok(m) => m,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        // finishDMSend: FinalizeDMCreate, then BroadcastCreate (with the
        // outbox, BroadcastCreate only finalizes again).
        if let Err(e) = d.finalize(&msg.id).await {
            return goresp::error(&e, &ctx.request_id);
        }
        let _ = msg.replayed;
        goresp::success(StatusCode::CREATED, &msg.to_json())
    })
}

/// The multipart half of sendMessage: parseDMSend, then either the staged
/// (idempotent) send or the legacy send with its files added afterwards.
async fn send_multipart(
    app: &App,
    ctx: &mut Ctx,
    channel: &str,
    user: &str,
    require_receipt: bool,
) -> axum::response::Response {
    let d = &app.dms;
    let Ok(form) = crate::uploads::multipart::parse_limited_n(ctx, d.max_upload(), 10).await else {
        return error_message(StatusCode::BAD_REQUEST, "failed to parse multipart form");
    };
    let field = |k: &str| {
        let v = form.value(k);
        (!v.is_empty()).then(|| v.to_string())
    };
    let mut req = SendRequest {
        client_message_id: form.value("client_message_id").to_string(),
        content: form.value("content").to_string(),
        reply_to_id: field("reply_to_id"),
        ..Default::default()
    };
    if form.value("encryption_version") == "1" {
        req.encryption_version = 1;
        req.ciphertext = field("ciphertext");
        req.sender_device_id = field("sender_device_id");
        req.e2ee_metadata = field("e2ee_metadata");
    }
    let files = form.files.get("files").map(Vec::as_slice).unwrap_or(&[]);
    req.has_files = !files.is_empty();
    // The legacy multipart endpoint ignores this field.
    if !require_receipt {
        req.client_message_id.clear();
    }
    if require_receipt && !super::service::valid_send_key(&req.client_message_id) {
        return error_message(StatusCode::BAD_REQUEST, "client_message_id is required");
    }
    let encrypted = req.encryption_version == 1;
    if require_receipt {
        // stageDMSendFiles.
        if form
            .files
            .iter()
            .any(|(k, v)| k != "files" && !v.is_empty())
        {
            return goresp::error(
                &GoError::new(Sentinel::BadRequest, "unsupported upload field"),
                &ctx.request_id,
            );
        }
        if let Err(e) = d
            .history(
                user,
                channel,
                super::service::Cursor::Before(String::new()),
                1,
            )
            .await
        {
            return goresp::error(&e, &ctx.request_id);
        }
        for (index, part) in files.iter().enumerate() {
            match d.stage(part, encrypted).await {
                Ok((mut a, digest)) => {
                    a.upload_index = Some(index as i32);
                    req.staged.push(a);
                    req.manifest.push(digest);
                }
                Err(e) => {
                    for a in &req.staged {
                        d.discard(a).await;
                    }
                    return goresp::error(&e, &ctx.request_id);
                }
            }
        }
    }
    let staged = req.staged.clone();
    // A failed send leaves staged bytes to the aged cleanup: its commit
    // may have landed.
    let mut msg = match d.send(user, channel, req).await {
        Ok(m) => m,
        Err(e) => return goresp::error(&e, &ctx.request_id),
    };
    for a in &staged {
        d.discard(a).await;
    }
    let mut failures = Vec::new();
    if !require_receipt {
        for part in files {
            match d.upload(&msg.id, part, encrypted).await {
                Ok(a) => msg.attachments.get_or_insert_with(Vec::new).push(a),
                Err(e) => failures.push(
                    goresp::Obj::new()
                        .str("filename", &part.filename)
                        .str("error", &super::uploads::failure_text(&e))
                        .finish(),
                ),
            }
        }
    }
    if let Err(e) = d.finalize(&msg.id).await {
        return goresp::error(&e, &ctx.request_id);
    }
    if !failures.is_empty() {
        return goresp::success(
            StatusCode::MULTI_STATUS,
            &goresp::Obj::new()
                .raw("message", &msg.to_json())
                .raw("upload_failures", &format!("[{}]", failures.join(",")))
                .finish(),
        );
    }
    goresp::success(StatusCode::CREATED, &msg.to_json())
}

/// POST /api/dms/{channelId}/messages.
pub fn send_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    send(app, ctx, false)
}

/// POST /api/dms/{channelId}/messages/idempotent.
pub fn send_idempotent_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    send(app, ctx, true)
}

/// PATCH /api/dms/messages/{id}.
pub fn edit_message(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(
            &body,
            &[
                ("content", Kind::Str),
                ("encryption_version", Kind::Int),
                ("ciphertext", Kind::OptStr),
                ("sender_device_id", Kind::OptStr),
                ("e2ee_metadata", Kind::OptStr),
            ],
        );
        if decoded.is_err() {
            return invalid_body();
        }
        let req = Update {
            content: f[0].string(),
            encryption_version: f[1].int().unwrap_or(0),
            ciphertext: opt(&f[2]),
            sender_device_id: opt(&f[3]),
            e2ee_metadata: opt(&f[4]),
        };
        reply(
            app.dms.edit(&user, &id, req).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// DELETE /api/dms/messages/{id}.
pub fn delete_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        reply(
            app.dms.delete(&user, &id).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// POST /api/dms/messages/{id}/reactions.
pub fn toggle_reaction(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("emoji", Kind::Str)]);
        if decoded.is_err() {
            return invalid_body();
        }
        let emoji = f[0].string().trim().to_string();
        if emoji.is_empty() {
            return error_code(
                StatusCode::BAD_REQUEST,
                "emoji is required",
                "VALIDATION_FAILED",
            );
        }
        match app.dms.toggle_reaction(&user, &id, &emoji).await {
            Ok(()) => goresp::success(StatusCode::OK, &status("ok")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/dms/messages/{id}/pin.
pub fn pin_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.dms.pin(&user, &id).await {
            Ok(()) => goresp::success(StatusCode::OK, &status("pinned")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/dms/messages/{id}/pin.
pub fn unpin_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        match app.dms.unpin(&user, &id).await {
            Ok(()) => goresp::success(StatusCode::OK, &status("unpinned")),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/dms/{channelId}/pinned.
pub fn get_pinned_messages(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        reply(
            app.dms.pinned(&user, &channel).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// GET /api/dms/{channelId}/search.
pub fn search_messages(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let user = match user_of(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let raw = ctx.request.uri().query();
        let query = query_get(raw, "q");
        if query.is_empty() {
            return goresp::success(StatusCode::OK, &super::service::search_json(&[], 0));
        }
        let limit = page_limit(&query_get(raw, "limit"), 25);
        let offset = match go_atoi(&query_get(raw, "offset")) {
            Some(n) if n >= 0 => n,
            _ => 0,
        };
        reply(
            app.dms.search(&user, &channel, &query, limit, offset).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

/// PATCH /api/dms/channels/{channelId}/e2ee.
pub fn toggle_e2ee(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let channel = ctx.path_value("channelId");
        let Some(u) = ctx.user.as_ref() else {
            return error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        if u.is_bot {
            return goresp::error(&GoError::bare(Sentinel::Forbidden), &ctx.request_id);
        }
        let user = u.id.clone();
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, decoded) = gojson::decode(&body, &[("enabled", Kind::Bool)]);
        if decoded.is_err() {
            return invalid_body();
        }
        reply(
            app.dms.toggle_e2ee(&user, &channel, f[0].boolean()).await,
            StatusCode::OK,
            &ctx.request_id,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_type_check() {
        assert_eq!(manifest_len(b"{}"), Some(0));
        assert_eq!(manifest_len(br#"{"upload_manifest":null}"#), Some(0));
        assert_eq!(manifest_len(br#"{"upload_manifest":[null,{}]}"#), Some(2));
        assert_eq!(
            manifest_len(
                br#"{"Upload_Manifest":[{"filename":"a","size":3,"mime":"x","sha256":"y","z":1}]}"#
            ),
            Some(1)
        );
        assert_eq!(manifest_len(br#"{"upload_manifest":[{"size":1.5}]}"#), None);
        assert_eq!(
            manifest_len(br#"{"upload_manifest":[{"filename":3}]}"#),
            None
        );
        assert_eq!(manifest_len(br#"{"upload_manifest":{}}"#), None);
        assert_eq!(manifest_len(br#"{"upload_manifest":[1]}"#), None);
    }

    #[test]
    fn int64_cursor() {
        assert_eq!(parse_int64("0"), Some(0));
        assert_eq!(parse_int64("+5"), Some(5));
        assert_eq!(parse_int64("-1"), Some(-1));
        assert_eq!(parse_int64(""), None);
        assert_eq!(parse_int64("9223372036854775808"), None);
        assert_eq!(parse_int64("1e3"), None);
    }
}
