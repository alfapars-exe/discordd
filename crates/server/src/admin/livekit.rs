//! The database-only LiveKit admin routes of handlers/admin.go over
//! livekit_admin_service.go and repository/sqlite_livekit_*.go:
//! ListLiveKitInstances, GetLiveKitInstance, DeleteLiveKitInstance and
//! MigrateServerInstance.

use super::internal;
use crate::auth::handlers::{body_limit, query_get, read_body};
use crate::epoch_micros;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, error_message};
use crate::gotime;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use std::sync::Arc;

const COLUMNS: &str = concat!(
    "livekit_instances.id, livekit_instances.url, livekit_instances.is_platform_managed <> 0,
	(SELECT COUNT(*) FROM servers WHERE livekit_instance_id = livekit_instances.id) AS server_count,
	livekit_instances.max_servers, livekit_instances.hetzner_server_id, ",
    epoch_micros!("livekit_instances.created_at"),
    ", livekit_instances.priority, livekit_instances.monthly_quota_minutes, livekit_instances.quota_reset_day,
	livekit_instances.auto_switch_enabled <> 0, livekit_instances.switch_threshold_minutes"
);

struct Instance {
    is_platform_managed: bool,
    server_count: i64,
    max_servers: i64,
    json: String,
}

/// toAdminView in struct order.
fn scan(r: &PgRow) -> Result<Instance, sqlx::Error> {
    let is_platform_managed: bool = r.try_get(2)?;
    let server_count: i64 = r.try_get(3)?;
    let max_servers: i64 = r.try_get(4)?;
    let json = Obj::new()
        .str("id", &r.try_get::<String, _>(0)?)
        .str("url", &r.try_get::<String, _>(1)?)
        .bool("is_platform_managed", is_platform_managed)
        .raw("server_count", &server_count.to_string())
        .raw("max_servers", &max_servers.to_string())
        .str("hetzner_server_id", &r.try_get::<String, _>(5)?)
        .str("created_at", &gotime::rfc3339_nano(r.try_get(6)?))
        .raw("priority", &r.try_get::<i64, _>(7)?.to_string())
        .raw(
            "monthly_quota_minutes",
            &r.try_get::<i64, _>(8)?.to_string(),
        )
        .raw("quota_reset_day", &r.try_get::<i64, _>(9)?.to_string())
        .bool("auto_switch_enabled", r.try_get(10)?)
        .raw(
            "switch_threshold_minutes",
            &r.try_get::<i64, _>(11)?.to_string(),
        )
        .finish();
    Ok(Instance {
        is_platform_managed,
        server_count,
        max_servers,
        json,
    })
}

/// GetByID: bare ErrNotFound when there is no row.
async fn by_id(pool: &PgPool, id: &str) -> Result<Instance, GoError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS} FROM livekit_instances WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| internal("get livekit instance", e))?;
    match row {
        None => Err(GoError::bare(Sentinel::NotFound)),
        Some(r) => scan(&r).map_err(|e| internal("get livekit instance", e)),
    }
}

fn instance_id(ctx: &Ctx) -> Result<String, axum::response::Response> {
    let id = ctx.path_value("id");
    if id.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "instance id is required",
        ));
    }
    Ok(id)
}

/// GET /api/admin/livekit-instances.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {COLUMNS} FROM livekit_instances ORDER BY priority ASC, created_at ASC"
        )))
        .fetch_all(&app.admin.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                return goresp::error(
                    &internal("failed to list platform instances", e),
                    &ctx.request_id,
                );
            }
        };
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            match scan(r) {
                Ok(i) => items.push(i.json),
                Err(e) => {
                    return goresp::error(
                        &internal("failed to list platform instances", e),
                        &ctx.request_id,
                    );
                }
            }
        }
        goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
    })
}

/// GET /api/admin/livekit-instances/{id}.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        match by_id(&app.admin.pool, &id).await {
            Ok(i) => goresp::success(StatusCode::OK, &i.json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/admin/livekit-instances/{id}?migrate_to=.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let target = query_get(ctx.request.uri().query(), "migrate_to");
        let pool = &app.admin.pool;
        let result = async {
            let inst = by_id(pool, &id).await?;
            if !inst.is_platform_managed {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "only platform-managed instances can be deleted via admin API",
                ));
            }
            if inst.server_count > 0 {
                if target.is_empty() {
                    return Err(GoError::new(
                        Sentinel::BadRequest,
                        format!(
                            "instance has {} server(s), specify migrate_to target",
                            inst.server_count
                        ),
                    ));
                }
                if target == id {
                    return Err(GoError::new(
                        Sentinel::BadRequest,
                        "cannot migrate to the same instance",
                    ));
                }
                if let Err(e) = by_id(pool, &target).await {
                    return Err(GoError::chain(
                        e.sentinel,
                        format!("migration target not found: {}", e.message()),
                    ));
                }
                migrate_servers(pool, &id, &target)
                    .await
                    .map_err(|e| internal("failed to migrate servers", e))?;
            }
            let r = sqlx::query("DELETE FROM livekit_instances WHERE id = $1")
                .bind(&id)
                .execute(pool)
                .await
                .map_err(|e| internal("failed to delete livekit instance", e))?;
            if r.rows_affected() == 0 {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to delete livekit instance: not found",
                ));
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"instance deleted\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// MigrateServers: every server of one instance moves to another.
async fn migrate_servers(pool: &PgPool, from: &str, to: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM servers WHERE livekit_instance_id = $1")
            .bind(from)
            .fetch_one(&mut *tx)
            .await?;
    if count == 0 {
        return Ok(());
    }
    sqlx::query("UPDATE servers SET livekit_instance_id = $1 WHERE livekit_instance_id = $2")
        .bind(to)
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE livekit_instances SET server_count = 0 WHERE id = $1")
        .bind(from)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE livekit_instances SET server_count = server_count + $1 WHERE id = $2")
        .bind(count)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// PATCH /api/admin/servers/{serverId}/instance.
pub fn migrate_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server_id = ctx.path_value("serverId");
        if server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "server id is required");
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("livekit_instance_id", Kind::Str)]);
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let target = f[0].string().trim().to_owned();
        if target.is_empty() {
            return error_code(
                StatusCode::BAD_REQUEST,
                "livekit_instance_id is required",
                "VALIDATION_FAILED",
            );
        }
        let pool = &app.admin.pool;
        let result = async {
            let current: Option<Option<String>> =
                sqlx::query_scalar("SELECT livekit_instance_id FROM servers WHERE id = $1")
                    .bind(&server_id)
                    .fetch_optional(pool)
                    .await
                    .map_err(|e| internal("failed to get server", e))?;
            let Some(current) = current else {
                return Err(GoError::bare(Sentinel::NotFound));
            };
            if current.as_deref() == Some(target.as_str()) {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "server is already on this instance",
                ));
            }
            let inst = match by_id(pool, &target).await {
                Ok(i) => i,
                Err(e) => {
                    return Err(GoError::chain(
                        e.sentinel,
                        format!("target instance not found: {}", e.message()),
                    ));
                }
            };
            if inst.max_servers > 0 && inst.server_count >= inst.max_servers {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    format!(
                        "target instance is at capacity ({}/{})",
                        inst.server_count, inst.max_servers
                    ),
                ));
            }
            migrate_one(pool, &server_id, &target).await
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"server instance updated\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// MigrateOneServer.
async fn migrate_one(pool: &PgPool, server_id: &str, to: &str) -> Result<(), GoError> {
    let wrap = |e: sqlx::Error| internal("failed to migrate server instance", e);
    let mut tx = pool.begin().await.map_err(wrap)?;
    let old: Option<Option<String>> =
        sqlx::query_scalar("SELECT livekit_instance_id FROM servers WHERE id = $1")
            .bind(server_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(wrap)?;
    let Some(old) = old else {
        return Err(GoError::chain(
            Sentinel::NotFound,
            "failed to migrate server instance: not found",
        ));
    };
    sqlx::query("UPDATE servers SET livekit_instance_id = $1 WHERE id = $2")
        .bind(to)
        .bind(server_id)
        .execute(&mut *tx)
        .await
        .map_err(wrap)?;
    if let Some(old) = old.filter(|o| !o.is_empty() && o != to) {
        sqlx::query("UPDATE livekit_instances SET server_count = CASE WHEN server_count>0 THEN server_count-1 ELSE 0 END WHERE id = $1")
            .bind(old)
            .execute(&mut *tx)
            .await
            .map_err(wrap)?;
    }
    sqlx::query("UPDATE livekit_instances SET server_count = server_count + 1 WHERE id = $1")
        .bind(to)
        .execute(&mut *tx)
        .await
        .map_err(wrap)?;
    tx.commit().await.map_err(wrap)
}
