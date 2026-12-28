//! handlers/group_dm.go, group_dm_send_operation.go, group_dm_pins.go,
//! group_dm_settings.go and group_dm_device_roster.go.

use super::service::{self, MAX_GROUP_BODY};
use super::{Group, Message, Outcome, list_json, messages_json};
use crate::auth::handlers::{go_atoi, query_get, read_body, with_retry_after};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, error_message};
use crate::ratelimit::{MessageRateLimiter, format_retry_message};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use std::sync::Arc;

type Reply = Response<Body>;

fn fail(ctx: &Ctx, e: &GoError) -> Reply {
    goresp::error(e, &ctx.request_id)
}

/// groupDMUser: pkg.Error(w, pkg.ErrUnauthorized) without one.
fn user_of(ctx: &Ctx) -> Result<String, Reply> {
    ctx.user
        .as_ref()
        .map(|u| u.id.clone())
        .ok_or_else(|| fail(ctx, &GoError::bare(Sentinel::Unauthorized)))
}

/// groupDMAccountMatches.
fn account(ctx: &Ctx, user: &str) -> Result<(), Reply> {
    let expected = query_get(ctx.request.uri().query(), "expected_user_id");
    if !expected.is_empty() && expected != user {
        return Err(error_code(
            StatusCode::CONFLICT,
            "group account changed",
            "GROUP_ACCOUNT_MISMATCH",
        ));
    }
    Ok(())
}

/// groupDMRateLimited.
fn limited(limiter: &MessageRateLimiter, user: &str, noun: &str) -> Result<(), Reply> {
    if limiter.allow(user) {
        return Ok(());
    }
    let retry = limiter.cooldown_seconds(user);
    Err(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many {noun}, please wait {}",
                format_retry_message(retry)
            ),
        ),
        retry,
    ))
}

fn invalid_body() -> Reply {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// decodeGroupJSON's input. Its second Decode reads on to io.EOF, so a body
/// whose read failed is a 400 whatever arrived before: no document here.
async fn body(ctx: &mut Ctx) -> Vec<u8> {
    let body = read_body(ctx, MAX_GROUP_BODY + 1).await;
    if crate::linger::body_failed(&ctx.request) {
        return Vec::new();
    }
    body
}

fn no_store(mut res: Reply) -> Reply {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

fn ok(status: StatusCode, json: &str) -> Reply {
    goresp::success(status, json)
}

fn no_content() -> Reply {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}

fn group_reply(ctx: &Ctx, status: StatusCode, r: Result<Group, GoError>) -> Reply {
    match r {
        Ok(g) => ok(status, &g.to_json()),
        Err(e) => fail(ctx, &e),
    }
}

/// `?` for the early refusals above.
macro_rules! check {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(r) => return r,
        }
    };
}

/// POST /api/group-dms.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(limited(&app.social.limiter, &user, "group changes"));
        let Some(req) = service::decode_create(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let r = app.groups.create(&user, req).await;
        group_reply(&ctx, StatusCode::CREATED, r)
    })
}

/// GET /api/group-dms.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        match app.groups.list(&user).await {
            Ok(items) => ok(
                StatusCode::OK,
                &format!("{{\"group_dms\":{}}}", list_json(&items, Group::to_json)),
            ),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// GET /api/group-dms/{groupId}.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        let r = app.groups.get(&ctx.path_value("groupId"), &user).await;
        group_reply(&ctx, StatusCode::OK, r)
    })
}

/// PATCH /api/group-dms/{groupId}.
pub fn update(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        let Some(req) = service::decode_update(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let r = app
            .groups
            .update(&ctx.path_value("groupId"), &user, req)
            .await;
        group_reply(&ctx, StatusCode::OK, r)
    })
}

/// POST /api/group-dms/{groupId}/members.
pub fn add_member(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        check!(limited(&app.social.limiter, &user, "group changes"));
        let Some(target) = service::decode_user_id(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let target = crate::devices::trim_space(&target);
        if target.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "user_id is required");
        }
        let r = app
            .groups
            .add_member(&ctx.path_value("groupId"), &user, &target)
            .await;
        group_reply(&ctx, StatusCode::OK, r)
    })
}

/// DELETE /api/group-dms/{groupId}/members/{userId}.
pub fn remove_member(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        check!(limited(&app.social.limiter, &user, "group changes"));
        let r = app
            .groups
            .remove_member(&ctx.path_value("groupId"), &user, &ctx.path_value("userId"))
            .await;
        group_reply(&ctx, StatusCode::OK, r)
    })
}

/// POST /api/group-dms/{groupId}/leave.
pub fn leave(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        match app.groups.leave(&ctx.path_value("groupId"), &user).await {
            Ok(()) => no_content(),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// POST /api/group-dms/deleted: which of the caller's cached groups are gone.
pub fn deleted(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        let Some(ids) = service::decode_ids(&body(&mut ctx).await, "group_ids") else {
            return invalid_body();
        };
        match app.groups.deleted_groups(&ids).await {
            Ok(deleted) => ok(
                StatusCode::OK,
                &format!(
                    "{{\"deleted_group_ids\":{}}}",
                    list_json(&deleted, |id| goresp::json_string(id))
                ),
            ),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// POST /api/dms/messages/deleted: which of the caller's cached 1:1 and group
/// messages are gone.
pub fn deleted_messages(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        let Some(ids) = service::decode_ids(&body(&mut ctx).await, "message_ids") else {
            return invalid_body();
        };
        match app.groups.deleted_messages(&ids).await {
            Ok(deleted) => ok(
                StatusCode::OK,
                &format!(
                    "{{\"deleted_message_ids\":{}}}",
                    list_json(&deleted, |id| goresp::json_string(id))
                ),
            ),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// GET /api/group-dms/{groupId}/messages.
pub fn list_messages(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        let query = ctx.request.uri().query();
        let limit = go_atoi(&query_get(query, "limit")).unwrap_or(0);
        let group = ctx.path_value("groupId");
        let around = crate::devices::trim_space(&query_get(query, "around"));
        if !around.is_empty() {
            return match app
                .groups
                .messages_around(&group, &user, &around, limit)
                .await
            {
                Ok((items, before, after)) => ok(
                    StatusCode::OK,
                    &Obj::new()
                        .raw("messages", &messages_json(&items))
                        .bool("has_more", before)
                        .bool("has_more_after", after)
                        .finish(),
                ),
                Err(e) => fail(&ctx, &e),
            };
        }
        let before = query_get(query, "before");
        match app
            .groups
            .list_messages(&group, &user, &before, limit)
            .await
        {
            Ok(items) => ok(
                StatusCode::OK,
                &format!("{{\"messages\":{}}}", messages_json(&items)),
            ),
            Err(e) => fail(&ctx, &e),
        }
    })
}

fn is_multipart(ctx: &Ctx) -> bool {
    ctx.request
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"))
}

/// writeGroupSendOutcome.
fn write_outcome(out: &Outcome) -> Reply {
    let op = &out.operation;
    match op.phase.as_str() {
        "cancelled" => {
            return error_code(
                StatusCode::GONE,
                "the send operation was cancelled",
                "SEND_CANCELLED",
            );
        }
        "deleted" => return error_message(StatusCode::GONE, "the sent message was deleted"),
        "completed" => {}
        _ => return ok(StatusCode::ACCEPTED, &out.to_json()),
    }
    let message = out
        .message
        .as_ref()
        .map_or_else(|| "null".to_string(), Message::to_json);
    let failed = op.failed_indices.as_deref().unwrap_or(&[]);
    if !failed.is_empty() {
        let failures = list_json(failed, |i| {
            Obj::new()
                .str("error", "upload failed")
                .raw("file_key_index", &i.to_string())
                .str("filename", &format!("encrypted_{i}.bin"))
                .finish()
        });
        return ok(
            StatusCode::MULTI_STATUS,
            &Obj::new()
                .raw("message", &message)
                .raw("upload_failures", &failures)
                .finish(),
        );
    }
    ok(StatusCode::CREATED, &message)
}

/// POST /api/group-dms/{groupId}/messages. Multipart sends carry
/// attachments, which the uploads domain stores: not ported yet.
pub fn send_message(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(limited(&app.groups.message_limiter, &user, "messages"));
        let mut form = None;
        let mut req = if is_multipart(&ctx) {
            check!(limited(&app.messages.upload_limiter, &user, "uploads"));
            let Ok(f) =
                crate::uploads::multipart::parse_limited_n(&mut ctx, app.groups.max_upload, 10)
                    .await
            else {
                return error_message(StatusCode::BAD_REQUEST, "failed to parse multipart form");
            };
            let reply = f.value("reply_to_id");
            let req = service::SendReq {
                ciphertext: Some(f.value("ciphertext").to_string()),
                sender_device_id: Some(f.value("sender_device_id").to_string()),
                e2ee_metadata: Some(f.value("e2ee_metadata").to_string()),
                client_request_id: f.value("client_request_id").to_string(),
                key_epoch: parse_int64(f.value("key_epoch")),
                reply_to_id: (!reply.is_empty()).then(|| reply.to_string()),
                ..Default::default()
            };
            form = Some(f);
            req
        } else {
            let Some(req) = service::decode_send_strict(&body(&mut ctx).await) else {
                return invalid_body();
            };
            req
        };
        let files = form
            .as_ref()
            .and_then(|f| f.files.get("files"))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let group = ctx.path_value("groupId");
        let mut store = false;
        if !req.client_request_id.is_empty() {
            if req.validate().is_err() {
                return error_message(StatusCode::BAD_REQUEST, "invalid send operation payload");
            }
            let mut prints = Vec::with_capacity(files.len());
            for part in files {
                match super::uploads::fingerprint(part, app.groups.max_upload) {
                    Some(p) => prints.push(p),
                    None => {
                        return error_message(
                            StatusCode::BAD_REQUEST,
                            "invalid send operation payload",
                        );
                    }
                }
            }
            let hash = req.hash_with(&prints);
            let op = match app
                .groups
                .prepare_send(&group, &user, &mut req, &hash, files.len() as i64)
                .await
            {
                Ok(op) => op,
                Err(e) => return fail(&ctx, &e),
            };
            store = true;
            if op.phase != "prepared" {
                let key = req.client_request_id.clone();
                return no_store(match app.groups.send_outcome(&group, &user, &key).await {
                    Ok(out) => write_outcome(&out),
                    Err(e) => fail(&ctx, &e),
                });
            }
        }
        let wrap = |r: Reply| if store { no_store(r) } else { r };
        let mut m = match app.groups.send_message(&group, &user, &req).await {
            Ok(m) => m,
            Err(e) => return wrap(fail(&ctx, &e)),
        };
        let mut failures: Vec<(String, i64)> = Vec::new();
        for (index, part) in files.iter().enumerate() {
            match app.groups.upload(&m.id, part, index as i64).await {
                Ok(a) => m.attachments.push(a),
                Err(_) => failures.push((part.filename.clone(), index as i64)),
            }
        }
        if !req.client_request_id.is_empty() {
            let failed: Vec<i64> = failures.iter().map(|f| f.1).collect();
            if let Err(e) = app
                .groups
                .complete_send(&m.group_id, &user, &req.client_request_id, &failed)
                .await
            {
                return wrap(fail(&ctx, &e));
            }
        }
        if let Err(e) = app.groups.broadcast_message(&m).await {
            return wrap(fail(&ctx, &e));
        }
        if !failures.is_empty() {
            let list: Vec<String> = failures
                .iter()
                .map(|(name, index)| {
                    Obj::new()
                        .str("filename", name)
                        .str("error", "upload failed")
                        .raw("file_key_index", &index.to_string())
                        .finish()
                })
                .collect();
            return wrap(ok(
                StatusCode::MULTI_STATUS,
                &Obj::new()
                    .raw("message", &m.to_json())
                    .raw("upload_failures", &format!("[{}]", list.join(",")))
                    .finish(),
            ));
        }
        wrap(ok(StatusCode::CREATED, &m.to_json()))
    })
}

/// strconv.ParseInt(s, 10, 64) with the error dropped: 0 for bad syntax,
/// the clamped bound when out of range.
fn parse_int64(s: &str) -> i64 {
    if let Ok(v) = s.parse::<i64>() {
        return v;
    }
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return 0;
    }
    if s.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    }
}

/// PATCH /api/group-dms/{groupId}/messages/{messageId}.
pub fn edit_message(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(limited(&app.groups.message_limiter, &user, "messages"));
        let Some(req) = service::decode_edit(&body(&mut ctx).await) else {
            return invalid_body();
        };
        match app
            .groups
            .edit_message(
                &ctx.path_value("groupId"),
                &ctx.path_value("messageId"),
                &user,
                &req,
            )
            .await
        {
            Ok(m) => ok(StatusCode::OK, &m.to_json()),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// DELETE /api/group-dms/{groupId}/messages/{messageId}.
pub fn delete_message(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        match app
            .groups
            .delete_message(
                &ctx.path_value("groupId"),
                &ctx.path_value("messageId"),
                &user,
            )
            .await
        {
            Ok(()) => no_content(),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// POST /api/group-dms/{groupId}/messages/{messageId}/reactions.
pub fn toggle_reaction(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        let Some(emoji) = service::decode_emoji(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let emoji = crate::devices::trim_space(&emoji);
        if emoji.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "emoji is required");
        }
        match app
            .groups
            .toggle_reaction(
                &ctx.path_value("groupId"),
                &ctx.path_value("messageId"),
                &user,
                &emoji,
            )
            .await
        {
            Ok(()) => ok(StatusCode::OK, "{\"status\":\"ok\"}"),
            Err(e) => fail(&ctx, &e),
        }
    })
}

/// groupExpectedEpoch.
fn expected_epoch(epoch: Option<i64>) -> Result<Option<i64>, Reply> {
    match epoch {
        Some(e) if e <= 0 => Err(error_message(
            StatusCode::BAD_REQUEST,
            "key_epoch must be positive",
        )),
        other => Ok(other),
    }
}

/// r.ContentLength != 0: a Content-Length above zero, or none with a
/// Transfer-Encoding (Go's -1).
fn has_body(ctx: &Ctx) -> bool {
    let headers = ctx.request.headers();
    match headers.get(header::CONTENT_LENGTH) {
        Some(v) => v
            .to_str()
            .ok()
            .and_then(|s| s.trim().parse::<u64>().ok())
            .is_none_or(|n| n != 0),
        None => headers.contains_key(header::TRANSFER_ENCODING),
    }
}

fn state_reply(ctx: &Ctx, r: Result<super::ReadState, GoError>) -> Reply {
    match r {
        Ok(s) => ok(StatusCode::OK, &s.to_json()),
        Err(e) => fail(ctx, &e),
    }
}

/// POST /api/group-dms/{groupId}/read.
pub fn mark_read(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        let (mut message, mut epoch) = (None, None);
        if has_body(&ctx) {
            let Some(decoded) = service::decode_mark_read(&body(&mut ctx).await) else {
                return invalid_body();
            };
            (message, epoch) = decoded;
        }
        let epoch = check!(expected_epoch(epoch));
        let r = app
            .groups
            .mark_read(&ctx.path_value("groupId"), &user, message.as_deref(), epoch)
            .await;
        state_reply(&ctx, r)
    })
}

/// POST /api/group-dms/{groupId}/unread.
pub fn mark_unread(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(limited(&app.social.limiter, &user, "group read changes"));
        let Some((message, epoch)) = service::decode_mark_unread(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let epoch = check!(expected_epoch(epoch));
        let r = app
            .groups
            .mark_unread(&ctx.path_value("groupId"), &user, &message, epoch)
            .await;
        state_reply(&ctx, r)
    })
}

/// PATCH /api/group-dms/{groupId}/settings.
pub fn set_muted(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        check!(limited(
            &app.social.limiter,
            &user,
            "group settings changes"
        ));
        let Some((muted, epoch)) = service::decode_muted(&body(&mut ctx).await) else {
            return invalid_body();
        };
        let Some(muted) = muted else {
            return error_message(StatusCode::BAD_REQUEST, "is_muted is required");
        };
        let epoch = check!(expected_epoch(epoch));
        let r = app
            .groups
            .set_muted(&ctx.path_value("groupId"), &user, muted, epoch)
            .await;
        state_reply(&ctx, r)
    })
}

/// GET /api/group-dms/{groupId}/pinned.
pub fn list_pinned(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        check!(account(&ctx, &user));
        match app
            .groups
            .list_pinned(&ctx.path_value("groupId"), &user)
            .await
        {
            Ok(items) => ok(
                StatusCode::OK,
                &format!("{{\"messages\":{}}}", messages_json(&items)),
            ),
            Err(e) => fail(&ctx, &e),
        }
    })
}

async fn set_pinned(app: Arc<App>, ctx: Ctx, pinned: bool) -> Reply {
    let user = check!(user_of(&ctx));
    check!(account(&ctx, &user));
    check!(limited(&app.social.limiter, &user, "group actions"));
    match app
        .groups
        .set_pinned(
            &ctx.path_value("groupId"),
            &user,
            &ctx.path_value("messageId"),
            pinned,
        )
        .await
    {
        Ok(()) => ok(
            StatusCode::OK,
            if pinned {
                "{\"status\":\"pinned\"}"
            } else {
                "{\"status\":\"unpinned\"}"
            },
        ),
        Err(e) => fail(&ctx, &e),
    }
}

/// POST /api/group-dms/{groupId}/messages/{messageId}/pin.
pub fn pin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(set_pinned(app, ctx, true))
}

/// DELETE /api/group-dms/{groupId}/messages/{messageId}/pin.
pub fn unpin(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(set_pinned(app, ctx, false))
}

/// GET /api/group-dms/{groupId}/send-operations/{requestId}.
pub fn send_outcome(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx).map_err(no_store));
        no_store(
            match app
                .groups
                .send_outcome(
                    &ctx.path_value("groupId"),
                    &user,
                    &ctx.path_value("requestId"),
                )
                .await
            {
                Ok(out) => ok(StatusCode::OK, &out.to_json()),
                Err(e) => fail(&ctx, &e),
            },
        )
    })
}

/// POST /api/group-dms/{groupId}/send-operations/{requestId}/cancel.
pub fn cancel_send(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx).map_err(no_store));
        check!(limited(&app.social.limiter, &user, "send cancellation").map_err(no_store));
        no_store(
            match app
                .groups
                .cancel_send(
                    &ctx.path_value("groupId"),
                    &user,
                    &ctx.path_value("requestId"),
                )
                .await
            {
                Ok(out) => ok(StatusCode::OK, &out.to_json()),
                Err(e) => fail(&ctx, &e),
            },
        )
    })
}

/// POST /api/group-dms/{groupId}/send-operations/{requestId}/reconcile.
pub fn reconcile_send(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx).map_err(no_store));
        check!(limited(&app.social.limiter, &user, "send reconciliation").map_err(no_store));
        no_store(
            match app
                .groups
                .reconcile_send(
                    &ctx.path_value("groupId"),
                    &user,
                    &ctx.path_value("requestId"),
                )
                .await
            {
                Ok(out) => write_outcome(&out),
                Err(e) => fail(&ctx, &e),
            },
        )
    })
}

/// GET /api/group-dms/{groupId}/device-roster.
pub fn device_roster(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_store(error_message(StatusCode::UNAUTHORIZED, "unauthorized"));
        };
        no_store(
            match app.groups.roster(&user, &ctx.path_value("groupId")).await {
                Ok(json) => ok(StatusCode::OK, &json),
                Err(e) => fail(&ctx, &e),
            },
        )
    })
}

/// POST /api/group-dms/{groupId}/call-token: the refusals, then the token
/// the voice module mints.
pub fn call_token(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = check!(user_of(&ctx));
        match app
            .groups
            .call_token(&ctx.path_value("groupId"), &user)
            .await
        {
            Ok(()) => {
                match crate::voice::token::group_call_for(&ctx.path_value("groupId"), &user).await {
                    Ok(json) => ok(StatusCode::OK, &json),
                    Err(e) => fail(&ctx, &e),
                }
            }
            Err(e) => fail(&ctx, &e),
        }
    })
}
