//! Owner-managed bot accounts (handlers/bot.go, services/bot_service.go,
//! repository/bot_repository.go): d.botHandler.Create, List, Revoke,
//! RequestTransfer, ListIncomingTransfers and ResolveTransfer.
//!
//! The application registry (manifests, installs, actions, invocations)
//! is in `apps`, the game identities and grants in `games`.

pub mod apps;
pub mod games;

use crate::admin::bots::{BOT_TOKEN_PREFIX, hash_bot_token};
use crate::auth::repo::random_hex;
use crate::auth::user::User;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message, success};
use crate::gotime::{now_nanos, rfc3339_nano, rfc3339_nanos};
use crate::hub::publish;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use sqlx::{Connection, Row};
use std::sync::Arc;

const WEEK_NANOS: i128 = 7 * 24 * 3600 * 1_000_000_000;

fn go_err(ctx: &Ctx, e: GoError) -> Response<Body> {
    goresp::error(&e, &ctx.request_id)
}

fn internal(ctx: &Ctx, what: &str, e: impl std::fmt::Display + 'static) -> Response<Body> {
    eprintln!("ERROR {what}: {e}");
    // pkg.Error(w, err): Go's repository returns the driver error unwrapped.
    crate::logx::diagnostic_error(500, "HTTP_INTERNAL", "internal", &crate::logx::err_text(&e));
    go_err(ctx, GoError::bare(Sentinel::Internal))
}

/// models.GenerateBotToken: the token and its hash.
fn generate_token() -> (String, String) {
    use base64::Engine;
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).expect("random");
    let token = format!(
        "{BOT_TOKEN_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
    );
    let hash = hash_bot_token(&token);
    (token, hash)
}

/// The body read through http.MaxBytesReader(n) and decoded strictly
/// (DisallowUnknownFields, then a second Decode that must hit io.EOF).
async fn strict_body(
    ctx: &mut Ctx,
    limit: usize,
    spec: &[(&str, Kind)],
) -> Option<Vec<gojson::Field>> {
    let body = crate::auth::handlers::read_body(ctx, limit + 1).await;
    if body.len() > limit {
        return None;
    }
    // The second Decode reads on to io.EOF: a body whose read failed
    // (the read deadline, a broken chunk) fails it.
    if crate::linger::body_failed(&ctx.request) {
        return None;
    }
    let (fields, ok) = gojson::decode_single(&body, spec, true);
    ok.then_some(fields)
}

fn no_content() -> Response<Body> {
    let mut res = Response::new(Body::empty());
    *res.status_mut() = StatusCode::NO_CONTENT;
    res
}

/// authenticatedHuman.
fn human(ctx: &Ctx) -> Result<User, Response<Body>> {
    match ctx.user.as_ref() {
        None => Err(error_message(
            StatusCode::UNAUTHORIZED,
            "user not found in context",
        )),
        Some(u) if u.is_bot => Err(error_message(
            StatusCode::FORBIDDEN,
            "bots cannot manage ownership transfers",
        )),
        Some(u) => Ok(u.clone()),
    }
}

/// POST /api/bots.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(owner) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        if owner.is_bot {
            return error_message(StatusCode::FORBIDDEN, "bots cannot create bots");
        }
        let Some(f) = strict_body(
            &mut ctx,
            8192,
            &[("username", Kind::Str), ("display_name", Kind::Str)],
        )
        .await
        else {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        };
        let username = f[0].string().trim().to_string();
        let display_name = f[1].string().trim().to_string();
        let checked = crate::auth::validate::validate_new_user(crate::auth::validate::NewUser {
            username: username.clone(),
            password: "placeholder8".into(),
            display_name: display_name.clone(),
            email: "bot@localhost.invalid".into(),
        });
        if let Err(e) = checked {
            // A plain error: pkg.Error answers 500.
            return internal(&ctx, "create bot", e);
        }
        let (token, hash) = generate_token();
        let bot_id = random_hex(8);
        let stored: Result<(), sqlx::Error> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            sqlx::query(
                "INSERT INTO users (id, username, display_name, password_hash, status, language, is_bot, owner_user_id) \
                 VALUES ($1, $2, $3, '!disabled!', 'online', 'en', 1, $4)",
            )
            .bind(&bot_id)
            .bind(&username)
            .bind(&display_name)
            .bind(&owner.id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO bot_tokens (id, bot_user_id, token_hash, name) VALUES ($1, $2, $3, NULL)",
            )
            .bind(random_hex(16))
            .bind(&bot_id)
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
            tx.commit().await
        }
        .await;
        if let Err(e) = stored {
            return internal(&ctx, "create bot and initial token", e);
        }
        let bot = User {
            id: bot_id,
            username,
            display_name: Some(display_name),
            is_bot: true,
            owner_user_id: Some(owner.id.clone()),
            ..Default::default()
        };
        success(
            StatusCode::CREATED,
            &Obj::new()
                .raw("bot", &bot.to_json())
                .str("token", &token)
                .finish(),
        )
    })
}

/// GET /api/bots.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(owner) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, username, display_name, {} FROM users WHERE owner_user_id = $1 AND is_bot = 1 ORDER BY created_at",
            crate::epoch_micros!("created_at")
        )))
        .bind(&owner.id)
        .fetch_all(&app.auth.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => return internal(&ctx, "list bots", e),
        };
        let games: Result<Vec<String>, _> = sqlx::query_scalar(
            "SELECT g.bot_user_id FROM application_game_identities g \
             JOIN users b ON b.id=g.bot_user_id WHERE b.owner_user_id=$1 AND b.is_bot=1 AND b.deleted_at IS NULL",
        )
        .bind(&owner.id)
        .fetch_all(&app.auth.pool)
        .await;
        let games = match games {
            Ok(g) => g,
            Err(e) => return internal(&ctx, "list bot game identities", e),
        };
        let bots = if rows.is_empty() {
            "null".to_string()
        } else {
            let items: Vec<String> = rows
                .iter()
                .map(|r| {
                    let u = User {
                        id: r.get(0),
                        username: r.get(1),
                        display_name: r.get(2),
                        is_bot: true,
                        owner_user_id: Some(owner.id.clone()),
                        created_at: Some(r.get(3)),
                        ..Default::default()
                    };
                    let json = u.to_json();
                    if games.contains(&u.id) {
                        json.replacen(
                            "\"is_bot\":true,",
                            "\"is_bot\":true,\"is_game_application\":true,",
                            1,
                        )
                    } else {
                        json
                    }
                })
                .collect();
            format!("[{}]", items.join(","))
        };
        success(StatusCode::OK, &Obj::new().raw("bots", &bots).finish())
    })
}

/// POST /api/bots/{botID}/revoke.
pub fn revoke(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(owner) = ctx.user.clone() else {
            return error_message(StatusCode::UNAUTHORIZED, "user not found in context");
        };
        let bot_id = ctx.path_value("botID");
        if bot_id.is_empty() {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        }
        let owned: Result<bool, sqlx::Error> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let n = sqlx::query(
                "UPDATE users SET status=status WHERE id=$1 AND owner_user_id=$2 AND is_bot=1 AND deleted_at IS NULL AND is_platform_admin=0",
            )
            .bind(&bot_id)
            .bind(&owner.id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                tx.commit().await?;
                return Ok(false);
            }
            sqlx::query(
                "UPDATE bot_tokens SET revoked_at = CURRENT_TIMESTAMP WHERE revoked_at IS NULL AND bot_user_id = $1",
            )
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        }
        .await;
        match owned {
            Err(e) => internal(&ctx, "revoke bot tokens", e),
            Ok(false) => go_err(&ctx, GoError::bare(Sentinel::NotFound)),
            Ok(true) => {
                publish::disconnect_user(&bot_id);
                no_content()
            }
        }
    })
}

/// models.ApplicationTransferRequest from the shared SELECT.
const TRANSFER_SELECT: &str = "SELECT tr.id,tr.bot_user_id,b.username,COALESCE(NULLIF(b.display_name,''),b.username),\
     tr.from_user_id,COALESCE(NULLIF(sender.display_name,''),sender.username),tr.to_user_id,";

fn transfer_sql(tail: &str) -> String {
    format!(
        "{TRANSFER_SELECT}{},{} FROM application_transfer_requests tr JOIN users b ON b.id=tr.bot_user_id \
         JOIN users sender ON sender.id=tr.from_user_id {tail}",
        crate::epoch_micros!("tr.created_at"),
        crate::epoch_micros!("tr.expires_at"),
    )
}

fn transfer_json(r: &sqlx::postgres::PgRow) -> String {
    Obj::new()
        .str("id", &r.get::<String, _>(0))
        .str("application_id", &r.get::<String, _>(1))
        .str("application_username", &r.get::<String, _>(2))
        .str("application_name", &r.get::<String, _>(3))
        .str("from_user_id", &r.get::<String, _>(4))
        .str("from_name", &r.get::<String, _>(5))
        .str("to_user_id", &r.get::<String, _>(6))
        .str("created_at", &rfc3339_nano(r.get(7)))
        .str("expires_at", &rfc3339_nano(r.get(8)))
        .finish()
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

/// POST /api/bots/{botID}/transfer-requests.
pub fn request_transfer(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let owner = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(f) = strict_body(&mut ctx, 8192, &[("recipient_username", Kind::Str)]).await
        else {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        };
        let recipient = f[0].string().trim().to_string();
        if recipient.is_empty() {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        }
        let bot_id = ctx.path_value("botID");
        let id = random_hex(16);
        let expires = rfc3339_nanos(now_nanos() + WEEK_NANOS);
        let created: Result<(), TxError> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let to: Option<String> = sqlx::query_scalar(
                "SELECT id FROM users WHERE lower(username)=lower($1) AND is_bot=0 AND deleted_at IS NULL AND id<>$2",
            )
            .bind(&recipient)
            .bind(&owner.id)
            .fetch_optional(&mut *tx)
            .await?;
            let to = to.ok_or(TxError::NotFound)?;
            sqlx::query(
                "DELETE FROM application_transfer_requests WHERE bot_user_id=$1 AND expires_at<=CURRENT_TIMESTAMP",
            )
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?;
            let n = sqlx::query(
                "INSERT INTO application_transfer_requests(id,bot_user_id,from_user_id,to_user_id,expires_at) \
                 SELECT $1,id,owner_user_id,$2,$3::timestamptz FROM users WHERE id=$4 AND owner_user_id=$5 AND is_bot=1 AND deleted_at IS NULL",
            )
            .bind(&id)
            .bind(&to)
            .bind(&expires)
            .bind(&bot_id)
            .bind(&owner.id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(TxError::NotFound);
            }
            tx.commit().await?;
            Ok(())
        }
        .await;
        match created {
            Ok(()) => {}
            Err(TxError::NotFound) => return go_err(&ctx, GoError::bare(Sentinel::NotFound)),
            Err(TxError::Db(e)) => return internal(&ctx, "create transfer request", e),
        }
        let row = sqlx::query(sqlx::AssertSqlSafe(transfer_sql("WHERE tr.id=$1")))
            .bind(&id)
            .fetch_one(&app.auth.pool)
            .await;
        match row {
            Ok(r) => success(StatusCode::CREATED, &transfer_json(&r)),
            Err(e) => internal(&ctx, "read transfer request", e),
        }
    })
}

/// GET /api/application-transfer-requests.
pub fn list_incoming_transfers(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let recipient = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(transfer_sql(
            "WHERE tr.to_user_id=$1 AND tr.expires_at>$2::timestamptz ORDER BY tr.created_at",
        )))
        .bind(&recipient.id)
        .bind(rfc3339_nanos(now_nanos()))
        .fetch_all(&app.auth.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => return internal(&ctx, "list transfer requests", e),
        };
        let list = if rows.is_empty() {
            "null".to_string()
        } else {
            format!(
                "[{}]",
                rows.iter().map(transfer_json).collect::<Vec<_>>().join(",")
            )
        };
        success(StatusCode::OK, &Obj::new().raw("requests", &list).finish())
    })
}

/// POST /api/application-transfer-requests/{requestID}/resolve.
pub fn resolve_transfer(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let recipient = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let Some(f) = strict_body(&mut ctx, 1024, &[("accept", Kind::Bool)]).await else {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        };
        let accept = matches!(f[0], gojson::Field::Bool(true));
        let request_id = ctx.path_value("requestID");
        if request_id.is_empty() {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        }
        let (token, hash) = if accept {
            generate_token()
        } else {
            (String::new(), String::new())
        };
        let now = now_nanos();
        let resolved: Result<String, TxError> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let row = sqlx::query(sqlx::AssertSqlSafe(format!(
                "SELECT bot_user_id,from_user_id,{} FROM application_transfer_requests WHERE id=$1 AND to_user_id=$2",
                crate::epoch_micros!("expires_at")
            )))
            .bind(&request_id)
            .bind(&recipient.id)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(TxError::NotFound)?;
            let (bot_id, from_id, expires): (String, String, i64) =
                (row.get(0), row.get(1), row.get(2));
            if i128::from(expires) * 1000 <= now {
                return Err(TxError::NotFound);
            }
            if !accept {
                sqlx::query("DELETE FROM application_transfer_requests WHERE id=$1")
                    .bind(&request_id)
                    .execute(&mut *tx)
                    .await?;
                tx.commit().await?;
                return Ok(bot_id);
            }
            let n = sqlx::query(
                "UPDATE users SET owner_user_id=$1 WHERE id=$2 AND owner_user_id=$3 AND is_bot=1 AND deleted_at IS NULL",
            )
            .bind(&recipient.id)
            .bind(&bot_id)
            .bind(&from_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if n != 1 {
                return Err(TxError::NotFound);
            }
            sqlx::query(
                "UPDATE bot_tokens SET revoked_at=CURRENT_TIMESTAMP WHERE bot_user_id=$1 AND revoked_at IS NULL",
            )
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "INSERT INTO bot_tokens(id,bot_user_id,token_hash,name) VALUES($1,$2,$3,'ownership transfer')",
            )
            .bind(random_hex(16))
            .bind(&bot_id)
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
            sqlx::query("DELETE FROM application_transfer_requests WHERE bot_user_id=$1")
                .bind(&bot_id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            Ok(bot_id)
        }
        .await;
        let bot_id = match resolved {
            Ok(b) => b,
            Err(TxError::NotFound) => return go_err(&ctx, GoError::bare(Sentinel::NotFound)),
            Err(TxError::Db(e)) => return internal(&ctx, "resolve transfer request", e),
        };
        if !accept {
            return success(StatusCode::OK, &Obj::new().bool("accepted", false).finish());
        }
        publish::disconnect_user(&bot_id);
        success(
            StatusCode::OK,
            &Obj::new()
                .bool("accepted", true)
                .str("token", &token)
                .finish(),
        )
    })
}
