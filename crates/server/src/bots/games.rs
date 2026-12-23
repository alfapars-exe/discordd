//! Game application identities and the per-user messaging grants
//! (handlers/application_game_grants.go, services/application_game_grants.go,
//! repository/application_game_grants.go): d.botHandler.RegisterGameIdentity,
//! ListGameGrants, PutGameGrant and RevokeGameGrant.

use super::{go_err, human, internal, strict_body};
use crate::gojson::{self, Field, Kind, Value};
use crate::goresp::{GoError, Obj, Sentinel, success};
use crate::gotime::{now_nanos, rfc3339_nano, rfc3339_nanos};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::{Connection, Row};
use std::sync::Arc;

/// applicationGameGrantSelect, with the times as epoch microseconds.
fn grant_sql(tail: &str) -> String {
    format!(
        "SELECT g.bot_user_id,COALESCE(NULLIF(b.display_name,''),b.username),b.username,\
         g.messaging_enabled,g.revision,{},{},{} \
         FROM application_game_grants g JOIN users b ON b.id=g.bot_user_id \
         WHERE g.user_id=$1 AND b.is_bot=1 AND b.deleted_at IS NULL{tail}",
        crate::epoch_micros!("g.authorized_at"),
        crate::epoch_micros!("g.updated_at"),
        crate::epoch_micros!("g.revoked_at"),
    )
}

/// models.ApplicationGameGrant.
fn grant_json(r: &sqlx::postgres::PgRow) -> String {
    let mut o = Obj::new()
        .str("application_id", &r.get::<String, _>(0))
        .str("application_name", &r.get::<String, _>(1))
        .str("application_username", &r.get::<String, _>(2))
        .bool("messaging_enabled", r.get::<i64, _>(3) != 0)
        .raw("revision", &r.get::<i64, _>(4).to_string())
        .str("authorized_at", &rfc3339_nano(r.get(5)))
        .str("updated_at", &rfc3339_nano(r.get(6)));
    if let Some(t) = r.get::<Option<i64>, _>(7) {
        o = o.str("revoked_at", &rfc3339_nano(t));
    }
    o.finish()
}

/// POST /api/bots/{botID}/game-identity.
pub fn register_game_identity(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        // An empty body (io.EOF) or one empty object / null, nothing else;
        // a body whose read failed is neither.
        let body = crate::auth::handlers::read_body(&mut ctx, 1025).await;
        let blank = body
            .iter()
            .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
        let ok = body.len() <= 1024
            && !crate::linger::body_failed(&ctx.request)
            && (blank
                || match gojson::parse_document(&body) {
                    Some(Value::Null) => true,
                    Some(Value::Object(m)) => m.is_empty(),
                    _ => false,
                });
        if !ok {
            return go_err(&ctx, GoError::bare(Sentinel::BadRequest));
        }
        let bot_id = ctx.path_value("botID");
        let n = sqlx::query(
            "INSERT INTO application_game_identities(bot_user_id) \
             SELECT b.id FROM users b JOIN users owner ON owner.id=b.owner_user_id \
             WHERE b.id=$1 AND b.owner_user_id=$2 AND b.is_bot=1 AND b.deleted_at IS NULL \
             AND owner.is_bot=0 AND owner.deleted_at IS NULL \
             ON CONFLICT(bot_user_id) DO UPDATE SET bot_user_id=excluded.bot_user_id",
        )
        .bind(&bot_id)
        .bind(&user.id)
        .execute(&app.auth.pool)
        .await;
        match n {
            Ok(r) if r.rows_affected() == 1 => success(
                StatusCode::OK,
                &Obj::new()
                    .str("application_id", &bot_id)
                    .bool("is_game_application", true)
                    .finish(),
            ),
            Ok(_) => go_err(&ctx, GoError::bare(Sentinel::NotFound)),
            Err(e) => internal(&ctx, "register game identity", e),
        }
    })
}

/// GET /api/application-game-grants.
pub fn list_game_grants(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(grant_sql(
            " ORDER BY g.authorized_at,g.bot_user_id",
        )))
        .bind(&user.id)
        .fetch_all(&app.auth.pool)
        .await;
        match rows {
            Ok(rows) => {
                let items: Vec<String> = rows.iter().map(grant_json).collect();
                success(
                    StatusCode::OK,
                    &Obj::new()
                        .raw("grants", &format!("[{}]", items.join(",")))
                        .finish(),
                )
            }
            Err(e) => internal(&ctx, "list game grants", e),
        }
    })
}

/// PUT /api/application-game-grants/{botID}.
pub fn put_game_grant(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    change_game_grant(app, ctx, false)
}

/// DELETE /api/application-game-grants/{botID}.
pub fn revoke_game_grant(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    change_game_grant(app, ctx, true)
}

enum TxError {
    NotFound,
    Conflict,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for TxError {
    fn from(e: sqlx::Error) -> Self {
        TxError::Db(e)
    }
}

fn change_game_grant(app: Arc<App>, mut ctx: Ctx, revoke: bool) -> HandlerFuture {
    Box::pin(async move {
        let user = match human(&ctx) {
            Ok(u) => u,
            Err(res) => return res,
        };
        let bad = |ctx: &Ctx| go_err(ctx, GoError::bare(Sentinel::BadRequest));
        let Some(f) = strict_body(
            &mut ctx,
            2 << 10,
            &[
                ("expected_revision", Kind::OptInt),
                ("messaging_enabled", Kind::OptBool),
            ],
        )
        .await
        else {
            return bad(&ctx);
        };
        let expected = f[0].int();
        let enabled = match f[1] {
            Field::Bool(b) => Some(b),
            _ => None,
        };
        let Some(expected) = expected else {
            return bad(&ctx);
        };
        if (!revoke && enabled.is_none()) || (revoke && enabled.is_some()) {
            return bad(&ctx);
        }
        // ChangeGameGrant.
        if expected < 0 || (revoke && expected == 0) {
            return bad(&ctx);
        }
        let mut enabled = enabled.unwrap_or(false);
        let bot_id = ctx.path_value("botID");
        let changed: Result<String, TxError> = async {
            let mut conn = app.auth.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            // lockGameIdentity.
            let locked = sqlx::query(
                "UPDATE application_game_identities SET bot_user_id=bot_user_id WHERE bot_user_id=$1",
            )
            .bind(&bot_id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            if locked != 1 {
                return Err(TxError::NotFound);
            }
            let eligible: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM users a JOIN users b ON b.id=$1 WHERE a.id=$2 \
                 AND a.is_bot=0 AND a.deleted_at IS NULL AND b.is_bot=1 AND b.deleted_at IS NULL AND b.is_platform_banned=0)",
            )
            .bind(&bot_id)
            .bind(&user.id)
            .fetch_one(&mut *tx)
            .await?;
            if !eligible {
                return Err(TxError::NotFound);
            }
            let now_n = now_nanos();
            // time.Now().UTC() as pgx stores it: whole microseconds.
            let now = rfc3339_nanos(now_n - now_n.rem_euclid(1000));
            let n = if expected == 0 {
                sqlx::query(
                    "INSERT INTO application_game_grants(user_id,bot_user_id,messaging_enabled,revision,authorized_at,updated_at) \
                     VALUES($1,$2,$3,1,$4::timestamptz,$5::timestamptz) ON CONFLICT(user_id,bot_user_id) DO NOTHING",
                )
                .bind(&user.id)
                .bind(&bot_id)
                .bind(i64::from(enabled))
                .bind(&now)
                .bind(&now)
                .execute(&mut *tx)
                .await?
                .rows_affected()
            } else {
                let revoked_at = if revoke {
                    enabled = false;
                    Some(now.clone())
                } else {
                    None
                };
                sqlx::query(
                    "UPDATE application_game_grants SET messaging_enabled=$1,revision=revision+1,\
                     updated_at=$2::timestamptz,revoked_at=$3::timestamptz WHERE user_id=$4 AND bot_user_id=$5 AND revision=$6",
                )
                .bind(i64::from(enabled))
                .bind(&now)
                .bind(revoked_at)
                .bind(&user.id)
                .bind(&bot_id)
                .bind(expected)
                .execute(&mut *tx)
                .await?
                .rows_affected()
            };
            if n != 1 {
                return Err(TxError::Conflict);
            }
            let row = sqlx::query(sqlx::AssertSqlSafe(grant_sql(" AND g.bot_user_id=$2")))
                .bind(&user.id)
                .bind(&bot_id)
                .fetch_one(&mut *tx)
                .await?;
            let json = grant_json(&row);
            tx.commit().await?;
            Ok(json)
        }
        .await;
        match changed {
            Ok(json) => success(StatusCode::OK, &json),
            Err(TxError::NotFound) => go_err(&ctx, GoError::bare(Sentinel::NotFound)),
            Err(TxError::Conflict) => go_err(&ctx, GoError::bare(Sentinel::Conflict)),
            Err(TxError::Db(e)) => internal(&ctx, "change game grant", e),
        }
    })
}
