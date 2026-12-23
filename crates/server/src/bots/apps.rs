//! The application registry (handlers/application_registry.go,
//! services/bot_service.go, repository/application_registry.go):
//! d.botHandler.PutManifest, ListManifests, Install, ListInstallations,
//! ListAvailableActions, RevokeInstallation, InvokeAction, InvokeTest,
//! CompleteInvocation and GetInvocation.
//!
//! Go hands a missing row (sql.ErrNoRows) straight to pkg.Error, so an
//! unknown action, message, invocation or test target answers 500; only the
//! statements that count affected rows answer 404. There is no expiry job:
//! GetInvocation reports a pending invocation past expires_at as "expired"
//! without storing it.

use super::{go_err, human, internal, no_content};
use crate::auth::repo::random_hex;
use crate::auth::user::User;
use crate::gojson::{self, Field, Kind, Members, Value};
use crate::goresp::{GoError, Obj, Sentinel, error_message, json_string, success};
use crate::gotime::{now_nanos, rfc3339_nano, rfc3339_nanos};
use crate::hub::{Frame, publish};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::{Connection, Row};
use std::sync::Arc;

const SCOPE_READ_MESSAGE: &str = "read_message";
const SCOPE_SEND_RESPONSE: &str = "send_response";
const OP_INVOCATION: &str = "application_action_invocation";
const INVOCATION_TTL_NANOS: i128 = 2 * 60 * 1_000_000_000;

/// applicationActionName: ^[a-z0-9_]{1,32}$.
fn action_name_ok(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// requestUser.
fn request_user(ctx: &Ctx) -> Result<User, Response<Body>> {
    ctx.user
        .clone()
        .ok_or_else(|| error_message(StatusCode::UNAUTHORIZED, "user not found in context"))
}

fn bad_request(ctx: &Ctx) -> Response<Body> {
    go_err(ctx, GoError::bare(Sentinel::BadRequest))
}

fn not_found(ctx: &Ctx) -> Response<Body> {
    go_err(ctx, GoError::bare(Sentinel::NotFound))
}

/// A UTC time as pgx stores it: truncated to microseconds.
fn micros_time(nanos: i128) -> String {
    rfc3339_nanos(nanos - nanos.rem_euclid(1000))
}

/// The body read through http.MaxBytesReader(limit): None past the limit,
/// and for a body whose read failed (decodeApplicationBody's second Decode
/// reads on to io.EOF).
async fn limited_body(ctx: &mut Ctx, limit: usize) -> Option<Vec<u8>> {
    let body = crate::auth::handlers::read_body(ctx, limit + 1).await;
    (body.len() <= limit && !crate::linger::body_failed(&ctx.request)).then_some(body)
}

// ---------------------------------------------------------------- strict decoding

/// The object members of a strictly decoded document (DisallowUnknownFields,
/// then io.EOF): None for any decode error, Some(empty) for `null`.
fn strict_members(body: &[u8]) -> Option<Members> {
    match gojson::parse_document(body)? {
        Value::Null => Some(Members::default()),
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// A Go `string` field: null leaves it.
fn set_str(dst: &mut String, v: Value) -> Option<()> {
    match v {
        Value::Str(s) => *dst = s,
        Value::Null => {}
        _ => return None,
    }
    Some(())
}

#[derive(Clone, Default)]
struct ActionIn {
    name: String,
    label: String,
}

/// json decoding of one models.ApplicationAction element onto its slot.
fn decode_action(slot: &mut ActionIn, v: Value) -> Option<()> {
    let members = match v {
        Value::Null => return Some(()),
        Value::Object(m) => m,
        _ => return None,
    };
    const NAMES: [&str; 6] = [
        "id",
        "application_id",
        "name",
        "label",
        "context",
        "position",
    ];
    for (key, value) in members {
        let mut scratch = String::new();
        match gojson::field_index(&NAMES, &key)? {
            2 => set_str(&mut slot.name, value)?,
            3 => set_str(&mut slot.label, value)?,
            5 => match value {
                Value::Num(n) => {
                    gojson::go_int(&n)?;
                }
                Value::Null => {}
                _ => return None,
            },
            _ => set_str(&mut scratch, value)?,
        }
    }
    Some(())
}

/// A `[]T` field decoded as encoding/json does: null makes it nil, an array
/// decodes element by element onto the slice's existing elements.
fn decode_slice<T: Clone + Default>(
    dst: &mut Vec<T>,
    v: Value,
    elem: impl Fn(&mut T, Value) -> Option<()>,
) -> Option<()> {
    match v {
        Value::Null => dst.clear(),
        Value::Array(items) => {
            let n = items.len();
            for (i, item) in items.into_iter().enumerate() {
                if i >= dst.len() {
                    dst.push(T::default());
                }
                elem(&mut dst[i], item)?;
            }
            dst.truncate(n);
        }
        _ => return None,
    }
    Some(())
}

struct ManifestIn {
    description: String,
    test_mode: bool,
    actions: Vec<ActionIn>,
}

fn decode_manifest(body: &[u8]) -> Option<ManifestIn> {
    let mut out = ManifestIn {
        description: String::new(),
        test_mode: false,
        actions: Vec::new(),
    };
    for (key, value) in strict_members(body)? {
        match gojson::field_index(&["description", "test_mode", "actions"], &key)? {
            0 => set_str(&mut out.description, value)?,
            1 => match value {
                Value::Bool(b) => out.test_mode = b,
                Value::Null => {}
                _ => return None,
            },
            _ => decode_slice(&mut out.actions, value, decode_action)?,
        }
    }
    Some(out)
}

fn decode_scopes(body: &[u8]) -> Option<Vec<String>> {
    let mut scopes: Vec<String> = Vec::new();
    for (key, value) in strict_members(body)? {
        gojson::field_index(&["scopes"], &key)?;
        decode_slice(&mut scopes, value, set_str)?;
    }
    Some(scopes)
}

// ---------------------------------------------------------------- JSON

/// models.ApplicationAction.
fn action_json(r: &sqlx::postgres::PgRow) -> String {
    Obj::new()
        .str("id", &r.get::<String, _>(0))
        .str("application_id", &r.get::<String, _>(1))
        .str("name", &r.get::<String, _>(2))
        .str("label", &r.get::<String, _>(3))
        .str("context", &r.get::<String, _>(4))
        .raw("position", &r.get::<i64, _>(5).to_string())
        .finish()
}

const ACTION_COLS: &str = "a.id,a.bot_user_id,a.name,a.label,a.context,a.position";

/// A Go slice: `null` when empty, else the items.
fn slice_json(items: Vec<String>) -> String {
    if items.is_empty() {
        "null".into()
    } else {
        format!("[{}]", items.join(","))
    }
}

/// A slice made with make(..., 0, n): `[]` when empty.
fn list_json(items: Vec<String>) -> String {
    format!("[{}]", items.join(","))
}

/// ManifestByBot.
async fn manifest_by_bot(pool: &sqlx::PgPool, bot_id: &str) -> Result<String, sqlx::Error> {
    let m = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT bot_user_id,description,test_mode,{} FROM application_manifests WHERE bot_user_id=$1",
        crate::epoch_micros!("updated_at")
    )))
    .bind(bot_id)
    .fetch_one(pool)
    .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {ACTION_COLS} FROM application_actions a WHERE a.bot_user_id=$1 ORDER BY a.position,a.id"
    )))
    .bind(bot_id)
    .fetch_all(pool)
    .await?;
    Ok(Obj::new()
        .str("application_id", &m.get::<String, _>(0))
        .str("description", &m.get::<String, _>(1))
        .bool("test_mode", m.get::<i64, _>(2) != 0)
        .str("updated_at", &rfc3339_nano(m.get(3)))
        .raw(
            "actions",
            &slice_json(rows.iter().map(action_json).collect()),
        )
        .finish())
}

/// ApplicationInstallation.
async fn installation(
    pool: &sqlx::PgPool,
    server_id: &str,
    bot_id: &str,
) -> Result<String, String> {
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT i.bot_user_id,COALESCE(NULLIF(b.display_name,''),b.username),i.server_id,i.scopes,i.installed_by,{},{} \
         FROM application_installations i JOIN users b ON b.id=i.bot_user_id WHERE i.server_id=$1 AND i.bot_user_id=$2",
        crate::epoch_micros!("i.installed_at"),
        crate::epoch_micros!("i.revoked_at"),
    )))
    .bind(server_id)
    .bind(bot_id)
    .fetch_one(pool)
    .await
    .map_err(|e| e.to_string())?;
    let encoded: String = r.get(3);
    let scopes: Vec<String> = serde_json::from_str::<Option<Vec<String>>>(&encoded)
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    let scopes_json = if encoded.trim() == "null" {
        "null".to_string()
    } else {
        list_json(scopes.iter().map(|s| json_string(s)).collect())
    };
    let mut o = Obj::new()
        .str("application_id", &r.get::<String, _>(0))
        .str("application_name", &r.get::<String, _>(1))
        .str("server_id", &r.get::<String, _>(2))
        .raw("scopes", &scopes_json)
        .str("installed_by", &r.get::<String, _>(4))
        .str("installed_at", &rfc3339_nano(r.get(5)));
    if let Some(t) = r.get::<Option<i64>, _>(6) {
        o = o.str("revoked_at", &rfc3339_nano(t));
    }
    Ok(o.finish())
}

/// InvocationByID: the models.ApplicationInvocation JSON and its status
/// and expiry, or None for sql.ErrNoRows.
async fn invocation_by_id(
    pool: &sqlx::PgPool,
    actor_id: &str,
    id: &str,
    expire: bool,
) -> Result<Option<String>, sqlx::Error> {
    let Some(r) = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT id,action_id,bot_user_id,actor_user_id,server_id,channel_id,message_id,is_test,status,result_text,error_code,{},{},{} \
         FROM application_invocations WHERE id=$1 AND actor_user_id=$2",
        crate::epoch_micros!("created_at"),
        crate::epoch_micros!("expires_at"),
        crate::epoch_micros!("completed_at"),
    )))
    .bind(id)
    .bind(actor_id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let mut status: String = r.get(8);
    let expires: i64 = r.get(12);
    if expire && status == "pending" && now_nanos() > i128::from(expires) * 1000 {
        status = "expired".into();
    }
    let mut o = Obj::new()
        .str("id", &r.get::<String, _>(0))
        .str("action_id", &r.get::<String, _>(1))
        .str("application_id", &r.get::<String, _>(2))
        .str("actor_user_id", &r.get::<String, _>(3));
    for (i, key) in [(4, "server_id"), (5, "channel_id"), (6, "message_id")] {
        if let Some(v) = r.get::<Option<String>, _>(i) {
            o = o.str(key, &v);
        }
    }
    o = o
        .bool("is_test", r.get::<i64, _>(7) != 0)
        .str("status", &status);
    for (i, key) in [(9, "result_text"), (10, "error_code")] {
        if let Some(v) = r.get::<Option<String>, _>(i) {
            o = o.str(key, &v);
        }
    }
    o = o
        .str("created_at", &rfc3339_nano(r.get(11)))
        .str("expires_at", &rfc3339_nano(expires));
    if let Some(t) = r.get::<Option<i64>, _>(13) {
        o = o.str("completed_at", &rfc3339_nano(t));
    }
    Ok(Some(o.finish()))
}

/// models.ApplicationInvocationContext.
fn context_json(invocation: &str, action_name: &str, content: Option<&str>) -> String {
    let mut o = Obj::new()
        .raw("invocation", invocation)
        .str("action_name", action_name);
    if let Some(c) = content {
        o = o.str("message_content", c);
    }
    o.finish()
}

enum TxError {
    NotFound,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for TxError {
    fn from(e: sqlx::Error) -> Self {
        TxError::Db(e)
    }
}

// ---------------------------------------------------------------- manifests

/// PUT /api/bots/{botID}/manifest.
pub fn put_manifest(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let owner = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(body) = limited_body(&mut ctx, 32 << 10).await else {
            return bad_request(&ctx);
        };
        let Some(mut m) = decode_manifest(&body) else {
            return bad_request(&ctx);
        };
        // PutApplicationManifest.
        let description = m.description.trim().to_string();
        if description.len() > 500 || m.actions.len() > 10 {
            return bad_request(&ctx);
        }
        let mut seen = std::collections::HashSet::new();
        for a in &mut m.actions {
            a.name = a.name.trim().to_string();
            a.label = a.label.trim().to_string();
            if !action_name_ok(&a.name)
                || a.label.is_empty()
                || a.label.len() > 64
                || !seen.insert(a.name.clone())
            {
                return bad_request(&ctx);
            }
        }
        let bot_id = ctx.path_value("botID");
        let pool = &app.auth.pool;
        let stored: Result<(), TxError> = async {
            let mut conn = pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let n = sqlx::query(
                "INSERT INTO application_manifests(bot_user_id,description,test_mode,updated_at) \
                 SELECT id,$1,$2,CURRENT_TIMESTAMP FROM users WHERE id=$3 AND owner_user_id=$4 AND is_bot=1 AND deleted_at IS NULL \
                 ON CONFLICT(bot_user_id) DO UPDATE SET description=excluded.description,test_mode=excluded.test_mode,updated_at=CURRENT_TIMESTAMP",
            )
            .bind(&description)
            .bind(i64::from(m.test_mode))
            .bind(&bot_id)
            .bind(&owner.id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(TxError::NotFound);
            }
            sqlx::query("DELETE FROM application_actions WHERE bot_user_id=$1")
                .bind(&bot_id)
                .execute(&mut *tx)
                .await?;
            for (i, a) in m.actions.iter().enumerate() {
                sqlx::query(
                    "INSERT INTO application_actions(id,bot_user_id,name,label,context,position) VALUES($1,$2,$3,$4,$5,$6)",
                )
                .bind(random_hex(16))
                .bind(&bot_id)
                .bind(&a.name)
                .bind(&a.label)
                .bind("message")
                .bind(i as i64)
                .execute(&mut *tx)
                .await?;
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        match stored {
            Ok(()) => {}
            Err(TxError::NotFound) => return not_found(&ctx),
            Err(TxError::Db(e)) => return internal(&ctx, "put application manifest", e),
        }
        match manifest_by_bot(pool, &bot_id).await {
            Ok(json) => success(StatusCode::OK, &json),
            Err(e) => internal(&ctx, "read application manifest", e),
        }
    })
}

/// GET /api/application-manifests.
pub fn list_manifests(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let owner = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let pool = &app.auth.pool;
        let listed: Result<Vec<String>, sqlx::Error> = async {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT m.bot_user_id FROM application_manifests m JOIN users b ON b.id=m.bot_user_id \
                 WHERE b.owner_user_id=$1 AND b.deleted_at IS NULL ORDER BY m.updated_at DESC",
            )
            .bind(&owner.id)
            .fetch_all(pool)
            .await?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                out.push(manifest_by_bot(pool, &id).await?);
            }
            Ok(out)
        }
        .await;
        match listed {
            Ok(items) => success(
                StatusCode::OK,
                &Obj::new().raw("applications", &list_json(items)).finish(),
            ),
            Err(e) => internal(&ctx, "list application manifests", e),
        }
    })
}

// ---------------------------------------------------------------- installations

/// normalizeApplicationScopes.
fn normalize_scopes(scopes: &[String]) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for s in scopes {
        let s = s.trim();
        if !(s == SCOPE_READ_MESSAGE || s == SCOPE_SEND_RESPONSE) || out.iter().any(|o| o == s) {
            return None;
        }
        out.push(s.to_string());
    }
    if out.is_empty() {
        return None;
    }
    out.sort();
    Some(out)
}

/// PUT /api/servers/{serverId}/applications/{botID}.
pub fn install(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match request_user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(body) = limited_body(&mut ctx, 4 << 10).await else {
            return bad_request(&ctx);
        };
        let Some(scopes) = decode_scopes(&body) else {
            return bad_request(&ctx);
        };
        let Some(scopes) = normalize_scopes(&scopes) else {
            return bad_request(&ctx);
        };
        let encoded = list_json(scopes.iter().map(|s| json_string(s)).collect());
        let server_id = ctx.path_value("serverId");
        let bot_id = ctx.path_value("botID");
        let pool = &app.auth.pool;
        let stored: Result<(), TxError> = async {
            let mut conn = pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let n = sqlx::query(
                "INSERT INTO application_installations(bot_user_id,server_id,scopes,installed_by,installed_at,revoked_at) \
                 SELECT m.bot_user_id,s.id,$1,$2,CURRENT_TIMESTAMP,NULL FROM application_manifests m JOIN servers s ON s.id=$3 WHERE m.bot_user_id=$4 \
                 ON CONFLICT(bot_user_id,server_id) DO UPDATE SET scopes=excluded.scopes,installed_by=excluded.installed_by,installed_at=CURRENT_TIMESTAMP,revoked_at=NULL",
            )
            .bind(&encoded)
            .bind(&actor.id)
            .bind(&server_id)
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(TxError::NotFound);
            }
            sqlx::query("INSERT INTO server_members(server_id,user_id) VALUES($1,$2) ON CONFLICT DO NOTHING")
                .bind(&server_id)
                .bind(&bot_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        match stored {
            Ok(()) => {}
            Err(TxError::NotFound) => return not_found(&ctx),
            Err(TxError::Db(e)) => return internal(&ctx, "install application", e),
        }
        let read = installation(pool, &server_id, &bot_id).await;
        // The membership runtime learns of the install once the repository
        // call (write and read-back) succeeded.
        match read {
            Ok(json) => {
                publish::add_client_server_id(&bot_id, &server_id);
                success(StatusCode::OK, &json)
            }
            Err(e) => internal(&ctx, "read application installation", e),
        }
    })
}

/// GET /api/servers/{serverId}/applications.
pub fn list_installations(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server_id = ctx.path_value("serverId");
        let pool = &app.auth.pool;
        let listed: Result<Vec<String>, String> = async {
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT bot_user_id FROM application_installations WHERE server_id=$1 ORDER BY installed_at",
            )
            .bind(&server_id)
            .fetch_all(pool)
            .await
            .map_err(|e| e.to_string())?;
            let mut out = Vec::with_capacity(ids.len());
            for id in ids {
                out.push(installation(pool, &server_id, &id).await?);
            }
            Ok(out)
        }
        .await;
        match listed {
            Ok(items) => success(
                StatusCode::OK,
                &Obj::new().raw("applications", &list_json(items)).finish(),
            ),
            Err(e) => internal(&ctx, "list application installations", e),
        }
    })
}

/// GET /api/servers/{serverId}/application-actions.
pub fn list_available_actions(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server_id = ctx.path_value("serverId");
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {ACTION_COLS} FROM application_actions a JOIN application_installations i ON i.bot_user_id=a.bot_user_id \
             WHERE i.server_id=$1 AND i.revoked_at IS NULL ORDER BY i.installed_at,a.position,a.id"
        )))
        .bind(&server_id)
        .fetch_all(&app.auth.pool)
        .await;
        match rows {
            Ok(rows) => success(
                StatusCode::OK,
                &Obj::new()
                    .raw(
                        "actions",
                        &slice_json(rows.iter().map(action_json).collect()),
                    )
                    .finish(),
            ),
            Err(e) => internal(&ctx, "list application actions", e),
        }
    })
}

/// DELETE /api/servers/{serverId}/applications/{botID}.
pub fn revoke_installation(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server_id = ctx.path_value("serverId");
        let bot_id = ctx.path_value("botID");
        let revoked: Result<(), TxError> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let n = sqlx::query(
                "UPDATE application_installations SET revoked_at=CURRENT_TIMESTAMP WHERE server_id=$1 AND bot_user_id=$2 AND revoked_at IS NULL",
            )
            .bind(&server_id)
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(TxError::NotFound);
            }
            sqlx::query("DELETE FROM server_members WHERE server_id=$1 AND user_id=$2")
                .bind(&server_id)
                .bind(&bot_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(())
        }
        .await;
        match revoked {
            Ok(()) => {
                publish::remove_client_server_id(&bot_id, &server_id);
                no_content()
            }
            Err(TxError::NotFound) => not_found(&ctx),
            Err(TxError::Db(e)) => internal(&ctx, "revoke application installation", e),
        }
    })
}

// ---------------------------------------------------------------- invocations

/// The ResolveChannelPermissions error as pkg.Error reports it.
fn resolve_error(ctx: &Ctx, e: &str) -> Response<Body> {
    if e == "not found" || e == "failed to get parent channel: not found" {
        go_err(
            ctx,
            GoError::chain(
                Sentinel::NotFound,
                format!("failed to get channel for permission resolution: {e}"),
            ),
        )
    } else {
        internal(ctx, "resolve channel permissions", e.to_string())
    }
}

/// Sends the invocation context to the bot (BroadcastToUser).
fn deliver(bot_id: &str, server_id: &str, data: &str) {
    publish::to_user(
        bot_id,
        Frame {
            op: OP_INVOCATION,
            data,
            server_id,
            ..Frame::default()
        },
    );
}

/// POST /api/servers/{serverId}/channels/{channelId}/messages/{messageId}/application-actions/{actionId}.
pub fn invoke_action(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match request_user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        if actor.is_bot {
            return go_err(&ctx, GoError::bare(Sentinel::Forbidden));
        }
        let server_id = ctx.path_value("serverId");
        let channel_id = ctx.path_value("channelId");
        let message_id = ctx.path_value("messageId");
        let action_id = ctx.path_value("actionId");
        let pool = &app.auth.pool;
        let perms = match pool.acquire().await {
            Ok(mut conn) => crate::permcache::channel(&mut conn, &actor.id, &channel_id).await,
            Err(e) => Err(e.to_string()),
        };
        let perms = match perms {
            Ok(p) => p,
            Err(e) => return resolve_error(&ctx, &e),
        };
        const READ_MESSAGES: i64 = 1 << 11;
        if perms & crate::servers::perm::VIEW_CHANNEL == 0 || perms & READ_MESSAGES == 0 {
            return go_err(&ctx, GoError::bare(Sentinel::Forbidden));
        }
        // CreateInvocation.
        let found = sqlx::query(
            "SELECT a.bot_user_id,a.name,i.scopes,COALESCE(m.content,'') FROM application_actions a \
             JOIN application_installations i ON i.bot_user_id=a.bot_user_id AND i.server_id=$1 AND i.revoked_at IS NULL \
             JOIN channels c ON c.id=$2 AND c.server_id=i.server_id JOIN messages m ON m.id=$3 AND m.channel_id=c.id \
             WHERE a.id=$4",
        )
        .bind(&server_id)
        .bind(&channel_id)
        .bind(&message_id)
        .bind(&action_id)
        .fetch_optional(pool)
        .await;
        let row = match found {
            Ok(Some(r)) => r,
            Ok(None) => return internal(&ctx, "create invocation", "sql: no rows in result set"),
            Err(e) => return internal(&ctx, "create invocation", e),
        };
        let (bot_id, action_name, encoded, content): (String, String, String, String) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        let scopes: Vec<String> = match serde_json::from_str::<Option<Vec<String>>>(&encoded) {
            Ok(s) => s.unwrap_or_default(),
            Err(e) => return internal(&ctx, "create invocation", e),
        };
        let has = |s: &str| scopes.iter().any(|x| x == s);
        let id = random_hex(16);
        let inserted = sqlx::query(
            "INSERT INTO application_invocations(id,action_id,bot_user_id,actor_user_id,server_id,channel_id,message_id,allow_response,expires_at) \
             VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9::timestamptz)",
        )
        .bind(&id)
        .bind(&action_id)
        .bind(&bot_id)
        .bind(&actor.id)
        .bind(&server_id)
        .bind(&channel_id)
        .bind(&message_id)
        .bind(i64::from(has(SCOPE_SEND_RESPONSE)))
        .bind(micros_time(now_nanos() + INVOCATION_TTL_NANOS))
        .execute(pool)
        .await;
        if let Err(e) = inserted {
            return internal(&ctx, "create invocation", e);
        }
        let invocation = match invocation_by_id(pool, &actor.id, &id, false).await {
            Ok(Some(j)) => j,
            Ok(None) => return internal(&ctx, "read invocation", "sql: no rows in result set"),
            Err(e) => return internal(&ctx, "read invocation", e),
        };
        let content = has(SCOPE_READ_MESSAGE).then_some(content.as_str());
        deliver(
            &bot_id,
            &server_id,
            &context_json(&invocation, &action_name, content),
        );
        success(StatusCode::ACCEPTED, &invocation)
    })
}

/// POST /api/bots/{botID}/actions/{actionId}/test.
pub fn invoke_test(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let owner = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let bot_id = ctx.path_value("botID");
        let action_id = ctx.path_value("actionId");
        let pool = &app.auth.pool;
        // CreateTestInvocation.
        let name: Result<Option<String>, _> = sqlx::query_scalar(
            "SELECT a.name FROM application_actions a JOIN application_manifests m ON m.bot_user_id=a.bot_user_id \
             JOIN users b ON b.id=m.bot_user_id WHERE a.id=$1 AND a.bot_user_id=$2 AND b.owner_user_id=$3 AND m.test_mode=1 AND b.deleted_at IS NULL",
        )
        .bind(&action_id)
        .bind(&bot_id)
        .bind(&owner.id)
        .fetch_optional(pool)
        .await;
        let action_name = match name {
            Ok(Some(n)) => n,
            Ok(None) => {
                return internal(&ctx, "create test invocation", "sql: no rows in result set");
            }
            Err(e) => return internal(&ctx, "create test invocation", e),
        };
        let id = random_hex(16);
        let inserted = sqlx::query(
            "INSERT INTO application_invocations(id,action_id,bot_user_id,actor_user_id,is_test,allow_response,expires_at) \
             VALUES($1,$2,$3,$4,1,1,$5::timestamptz)",
        )
        .bind(&id)
        .bind(&action_id)
        .bind(&bot_id)
        .bind(&owner.id)
        .bind(micros_time(now_nanos() + INVOCATION_TTL_NANOS))
        .execute(pool)
        .await;
        if let Err(e) = inserted {
            return internal(&ctx, "create test invocation", e);
        }
        let invocation = match invocation_by_id(pool, &owner.id, &id, false).await {
            Ok(Some(j)) => j,
            Ok(None) => return internal(&ctx, "read invocation", "sql: no rows in result set"),
            Err(e) => return internal(&ctx, "read invocation", e),
        };
        deliver(&bot_id, "", &context_json(&invocation, &action_name, None));
        success(StatusCode::ACCEPTED, &invocation)
    })
}

/// GET /api/application-invocations/{invocationId}.
pub fn get_invocation(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let id = ctx.path_value("invocationId");
        match invocation_by_id(&app.auth.pool, &actor.id, &id, true).await {
            Ok(Some(j)) => success(StatusCode::OK, &j),
            Ok(None) => internal(&ctx, "get invocation", "sql: no rows in result set"),
            Err(e) => internal(&ctx, "get invocation", e),
        }
    })
}

/// The statement Go's CompleteInvocation runs. Its `(? IS NULL OR …)` leaves
/// the type of that parameter undetermined, so PostgreSQL refuses to
/// prepare it (42P18) and every completion that passes validation fails
/// with a 500 and changes nothing. The statement is sent the same way:
/// the parameter goes out with no declared type.
const COMPLETE_SQL: &str = "UPDATE application_invocations SET status=$1,result_text=$2,error_code=$3,completed_at=$4::timestamptz \
     WHERE id=$5 AND bot_user_id=$6 AND status='pending' AND expires_at>$7::timestamptz \
     AND (is_test=1 OR EXISTS (SELECT 1 FROM application_installations i WHERE i.bot_user_id=application_invocations.bot_user_id AND i.server_id=application_invocations.server_id AND i.revoked_at IS NULL)) \
     AND ($8 IS NULL OR allow_response=1)";

/// A text parameter sent with no declared type (OID 0), as pgx sends `?`.
struct Untyped(Option<String>);

impl sqlx::Type<sqlx::Postgres> for Untyped {
    fn type_info() -> sqlx::postgres::PgTypeInfo {
        sqlx::postgres::PgTypeInfo::with_oid(sqlx::postgres::types::Oid(0))
    }
    fn compatible(_: &sqlx::postgres::PgTypeInfo) -> bool {
        true
    }
}

impl sqlx::Encode<'_, sqlx::Postgres> for Untyped {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        match &self.0 {
            Some(s) => <&str as sqlx::Encode<sqlx::Postgres>>::encode_by_ref(&s.as_str(), buf),
            None => Ok(sqlx::encode::IsNull::Yes),
        }
    }
}

/// POST /api/application-invocations/{invocationId}/complete.
pub fn complete_invocation(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let bot = match request_user(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        if !bot.is_bot {
            return go_err(&ctx, GoError::bare(Sentinel::Forbidden));
        }
        let Some(f) = super::strict_body(
            &mut ctx,
            8 << 10,
            &[
                ("status", Kind::Str),
                ("result_text", Kind::OptStr),
                ("error_code", Kind::OptStr),
            ],
        )
        .await
        else {
            return bad_request(&ctx);
        };
        let opt = |f: &Field| match f {
            Field::Str(s) => Some(s.clone()),
            _ => None,
        };
        let status = f[0].string();
        let (result_text, error_code) = (opt(&f[1]), opt(&f[2]));
        // CompleteApplicationInvocation.
        if status != "succeeded" && status != "failed" {
            return bad_request(&ctx);
        }
        if result_text.as_ref().is_some_and(|t| t.len() > 2000) {
            return bad_request(&ctx);
        }
        if error_code.as_ref().is_some_and(|c| !action_name_ok(c)) {
            return bad_request(&ctx);
        }
        let id = ctx.path_value("invocationId");
        let now = micros_time(now_nanos());
        let done = sqlx::query(COMPLETE_SQL)
            .bind(&status)
            .bind(&result_text)
            .bind(&error_code)
            .bind(&now)
            .bind(&id)
            .bind(&bot.id)
            .bind(&now)
            .bind(Untyped(result_text.clone()))
            .execute(&app.auth.pool)
            .await;
        match done {
            Ok(r) if r.rows_affected() == 1 => no_content(),
            Ok(_) => not_found(&ctx),
            Err(e) => internal(&ctx, "complete invocation", e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_bodies() {
        assert!(decode_manifest(b"").is_none());
        assert!(decode_manifest(b"[]").is_none());
        assert!(decode_manifest(b"{\"x\":1}").is_none());
        assert!(decode_manifest(b"{\"actions\":[{\"x\":1}]}").is_none());
        assert!(decode_manifest(b"{\"actions\":[{\"position\":1.5}]}").is_none());
        assert!(decode_manifest(b"{} {}").is_none());
        let m = decode_manifest(b"null").unwrap();
        assert!(m.actions.is_empty());
        let m = decode_manifest(
            br#"{"Description":"v2","actions":[{"name":"echo","label":"Echo"}],"actions":[{"name":"ping"},{"name":"pong","label":"Pong"}]}"#,
        )
        .unwrap();
        assert_eq!(m.description, "v2");
        assert_eq!(
            m.actions
                .iter()
                .map(|a| (a.name.as_str(), a.label.as_str()))
                .collect::<Vec<_>>(),
            [("ping", "Echo"), ("pong", "Pong")]
        );
        assert_eq!(
            decode_scopes(b"{\"SCOPES\":[\"a\",null]}").unwrap(),
            ["a", ""]
        );
        assert!(decode_scopes(b"{\"scopes\":\"a\"}").is_none());
    }

    #[test]
    fn scopes_and_names() {
        assert_eq!(
            normalize_scopes(&[" send_response ".into(), "read_message".into()]).unwrap(),
            ["read_message", "send_response"]
        );
        assert!(normalize_scopes(&[]).is_none());
        assert!(normalize_scopes(&["read_message".into(), " read_message".into()]).is_none());
        assert!(action_name_ok("rate_limited"));
        assert!(!action_name_ok("Bad"));
        assert!(!action_name_ok(&"a".repeat(33)));
    }
}
