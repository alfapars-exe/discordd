//! The database-only LiveKit admin routes of handlers/admin.go over
//! livekit_admin_service.go and repository/sqlite_livekit_*.go:
//! ListLiveKitInstances, GetLiveKitInstance, DeleteLiveKitInstance and
//! MigrateServerInstance, plus the voice-service routes: Create, Update,
//! the quota report and settings, and the metrics (live, history and time
//! series).
use crate::logx::err_text;

use super::internal;
use crate::auth::handlers::{body_limit, query_get, query_get_bytes, read_body};
use crate::epoch_micros;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, Wrap, error_code, error_message};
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
    .map_err(|e| internal("failed to get livekit instance", e))?;
    match row {
        None => Err(GoError::bare(Sentinel::NotFound)),
        Some(r) => scan(&r).map_err(|e| internal("failed to get livekit instance", e)),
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
                    &internal(
                        "failed to list platform instances: failed to list livekit instances",
                        e,
                    ),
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
                        &internal(
                            "failed to list platform instances: failed to list livekit instances",
                            e,
                        ),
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
pub(crate) async fn migrate_one(pool: &PgPool, server_id: &str, to: &str) -> Result<(), GoError> {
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

// ------------------------------------------------- create / update / quota

fn voice() -> Arc<crate::voice::Voice> {
    crate::voice::get().expect("voice service started")
}

fn bad_request(text: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, text)
}

/// POST /api/admin/livekit-instances.
pub fn create(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(
            &body,
            &[
                ("url", Kind::Str),
                ("api_key", Kind::Str),
                ("api_secret", Kind::Str),
                ("max_servers", Kind::Int),
                ("hetzner_server_id", Kind::Str),
                ("is_platform_managed", Kind::OptBool),
            ],
        );
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let v = voice();
        let result = async {
            if !v.allow_instance_creation {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "creating additional LiveKit instances is disabled by deployment policy",
                ));
            }
            let url = f[0].string().trim().to_string();
            if url.is_empty() {
                return Err(bad_request("url is required"));
            }
            let api_key = f[1].string().trim().to_string();
            if api_key.is_empty() {
                return Err(bad_request("api_key is required"));
            }
            let api_secret = f[2].string().trim().to_string();
            if api_secret.is_empty() {
                return Err(bad_request("api_secret is required"));
            }
            let max_servers = f[3].int().unwrap_or(0);
            if max_servers < 0 {
                return Err(bad_request("max_servers must be >= 0"));
            }
            let hetzner = f[4].string();
            let platform = match &f[5] {
                gojson::Field::Bool(b) => *b,
                _ => true,
            };
            let enc_key = crate::gocrypto::encrypt(&api_key, &v.key);
            let enc_secret = crate::gocrypto::encrypt(&api_secret, &v.key);
            let id = crate::auth::repo::random_hex(8);
            let wrap = |e: sqlx::Error| {
                internal(
                    "failed to create livekit instance",
                    format!("failed to create livekit instance: {e}", e = err_text(&e)),
                )
            };
            sqlx::query(
                "INSERT INTO livekit_instances (
			id, url, api_key, api_secret, is_platform_managed,
			server_count, max_servers, hetzner_server_id,
			priority, monthly_quota_minutes, quota_reset_day,
			auto_switch_enabled, switch_threshold_minutes
		)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
            )
            .bind(&id)
            .bind(&url)
            .bind(&enc_key)
            .bind(&enc_secret)
            .bind(i64::from(platform))
            .bind(0i64)
            .bind(max_servers)
            .bind(&hetzner)
            .bind(100i64)
            .bind(5000i64)
            .bind(1i64)
            .bind(0i64)
            .bind(20i64)
            .execute(&v.pool)
            .await
            .map_err(wrap)?;
            let created: i64 = sqlx::query_scalar(concat!(
                "SELECT ",
                epoch_micros!("created_at"),
                " FROM livekit_instances WHERE id = $1"
            ))
            .bind(&id)
            .fetch_one(&v.pool)
            .await
            .map_err(|e| internal("failed to create livekit instance", e))?;
            Ok(Obj::new()
                .str("id", &id)
                .str("url", &url)
                .bool("is_platform_managed", platform)
                .raw("server_count", "0")
                .raw("max_servers", &max_servers.to_string())
                .str("hetzner_server_id", &hetzner)
                .str("created_at", &gotime::rfc3339_nano(created))
                .raw("priority", "100")
                .raw("monthly_quota_minutes", "5000")
                .raw("quota_reset_day", "1")
                .bool("auto_switch_enabled", false)
                .raw("switch_threshold_minutes", "20")
                .finish())
        }
        .await;
        match result {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// The quota fields shared by both validators, in their order.
fn validate_quota(f: &[gojson::Field]) -> Result<(), GoError> {
    if f[0].int().is_some_and(|v| v < 0) {
        return Err(bad_request("priority must be >= 0"));
    }
    if f[1].int().is_some_and(|v| v < 0) {
        return Err(bad_request("monthly_quota_minutes must be >= 0"));
    }
    if f[2].int().is_some_and(|v| !(1..=28).contains(&v)) {
        return Err(bad_request("quota_reset_day must be between 1 and 28"));
    }
    if f[4].int().is_some_and(|v| v < 0) {
        return Err(bad_request("switch_threshold_minutes must be >= 0"));
    }
    Ok(())
}

/// PATCH /api/admin/livekit-instances/{id}.
pub fn update(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(
            &body,
            &[
                ("url", Kind::OptStr),
                ("api_key", Kind::OptStr),
                ("api_secret", Kind::OptStr),
                ("max_servers", Kind::OptInt),
                ("hetzner_server_id", Kind::OptStr),
                ("is_platform_managed", Kind::OptBool),
                ("priority", Kind::OptInt),
                ("monthly_quota_minutes", Kind::OptInt),
                ("quota_reset_day", Kind::OptInt),
                ("auto_switch_enabled", Kind::OptBool),
                ("switch_threshold_minutes", Kind::OptInt),
            ],
        );
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let v = voice();
        let result = async {
            let opt = |i: usize| match &f[i] {
                gojson::Field::Str(s) => Some(s.trim().to_string()),
                _ => None,
            };
            let (url, api_key, api_secret) = (opt(0), opt(1), opt(2));
            if url.as_deref() == Some("") {
                return Err(bad_request("url cannot be empty"));
            }
            if api_key.as_deref() == Some("") {
                return Err(bad_request("api_key cannot be empty"));
            }
            if api_secret.as_deref() == Some("") {
                return Err(bad_request("api_secret cannot be empty"));
            }
            if f[3].int().is_some_and(|v| v < 0) {
                return Err(bad_request("max_servers must be >= 0"));
            }
            validate_quota(&f[6..])?;
            by_id(&v.pool, &id).await?;
            let hetzner = match &f[4] {
                gojson::Field::Str(s) => Some(s.clone()),
                _ => None,
            };
            let platform = match &f[5] {
                gojson::Field::Bool(b) => Some(i64::from(*b)),
                _ => None,
            };
            let r = sqlx::query(
                "UPDATE livekit_instances SET
			url = COALESCE($1, url), api_key = COALESCE($2, api_key), api_secret = COALESCE($3, api_secret),
			max_servers = COALESCE($4, max_servers), hetzner_server_id = COALESCE($5, hetzner_server_id),
			is_platform_managed = COALESCE($6, is_platform_managed)
		WHERE id = $7",
            )
            .bind(url)
            .bind(api_key.map(|k| crate::gocrypto::encrypt(&k, &v.key)))
            .bind(api_secret.map(|s| crate::gocrypto::encrypt(&s, &v.key)))
            .bind(f[3].int())
            .bind(hetzner)
            .bind(platform)
            .bind(&id)
            .execute(&v.pool)
            .await
            .map_err(|e| {
                internal(
                    "failed to update livekit instance",
                    format!("failed to update livekit instance: {e}", e = err_text(&e)),
                )
            })?;
            if r.rows_affected() == 0 {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to update livekit instance: not found",
                ));
            }
            Ok(by_id(&v.pool, &id).await?.json)
        }
        .await;
        match result {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// ListInstancesWithQuota for the local year and month, as quota views.
async fn quota_views(pool: &PgPool) -> Result<Vec<(String, String)>, GoError> {
    let today = crate::voice::localtime::today();
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {COLUMNS}, COALESCE(u.used_seconds, 0) AS used_seconds
		FROM livekit_instances
		LEFT JOIN livekit_monthly_usage u
		  ON u.instance_id = livekit_instances.id
		  AND u.year = $1
		  AND u.month = $2
		ORDER BY priority ASC, created_at ASC"
    )))
    .bind(today.0)
    .bind(i64::from(today.1))
    .fetch_all(pool)
    .await
    .map_err(|e| {
        internal(
            "",
            format!("failed to list instances with quota: {e}", e = err_text(&e)),
        )
    })?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let inst = scan(r).map_err(|e| {
            internal(
                "",
                format!("failed to scan instance with quota: {e}", e = err_text(&e)),
            )
        })?;
        let id: String = r.try_get(0).unwrap_or_default();
        let quota: i64 = r.try_get(8).unwrap_or(0);
        let reset: i64 = r.try_get(9).unwrap_or(0);
        let used: i64 = r.try_get(12).unwrap_or(0);
        let (mut used_min, mut remaining, mut days) = (0, 0, 0);
        if inst.is_platform_managed {
            used_min = used / 60;
            remaining = (quota - used_min).max(0);
            days = crate::voice::localtime::days_until_reset(today, reset);
        }
        let body = inst.json.strip_suffix('}').unwrap_or(&inst.json);
        out.push((
            id,
            format!(
                "{body},\"used_minutes\":{used_min},\"remaining_minutes\":{remaining},\"days_until_reset\":{days}}}"
            ),
        ));
    }
    Ok(out)
}

/// GET /api/admin/livekit/quota.
pub fn quota_report(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        match quota_views(&voice().pool)
            .await
            .wrap("failed to list instances with quota")
        {
            // make([]..., len(instances)): [] when there is none.
            Ok(v) => {
                let items: Vec<String> = v.into_iter().map(|(_, j)| j).collect();
                goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
            }
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/admin/livekit-instances/{id}/quota.
pub fn quota_settings(_app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(
            &body,
            &[
                ("priority", Kind::OptInt),
                ("monthly_quota_minutes", Kind::OptInt),
                ("quota_reset_day", Kind::OptInt),
                ("auto_switch_enabled", Kind::OptBool),
                ("switch_threshold_minutes", Kind::OptInt),
            ],
        );
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let pool = voice().pool.clone();
        let result = async {
            validate_quota(&f)?;
            let names = [
                "priority",
                "monthly_quota_minutes",
                "quota_reset_day",
                "auto_switch_enabled",
                "switch_threshold_minutes",
            ];
            let mut sets = Vec::new();
            let mut args = Vec::new();
            for (i, name) in names.iter().enumerate() {
                let value = match &f[i] {
                    gojson::Field::Int(n) => *n,
                    gojson::Field::Bool(b) => i64::from(*b),
                    _ => continue,
                };
                sets.push(format!("{name} = ${}", sets.len() + 1));
                args.push(value);
            }
            if !sets.is_empty() {
                let sql = format!(
                    "UPDATE livekit_instances SET {} WHERE id = ${}",
                    sets.join(", "),
                    sets.len() + 1
                );
                let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
                for a in args {
                    q = q.bind(a);
                }
                let r = q.bind(&id).execute(&pool).await.map_err(|e| {
                    internal(
                        "",
                        format!("failed to update quota settings: {e}", e = err_text(&e)),
                    )
                })?;
                if r.rows_affected() == 0 {
                    return Err(GoError::bare(Sentinel::NotFound));
                }
            }
            let views = quota_views(&pool).await.map_err(|e| {
                GoError::chain(
                    e.sentinel,
                    format!("failed to refresh quota view: {}", e.message()),
                )
            })?;
            views
                .into_iter()
                .find(|(vid, _)| *vid == id)
                .map(|(_, j)| j)
                .ok_or_else(|| GoError::bare(Sentinel::NotFound))
        }
        .await;
        match result {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// How long the live-metrics route waits for the Hetzner API. Go has no
/// limit of its own there, but its server stops writing an answer after
/// WriteTimeout (15 s), so a later result could not be sent anyway.
const HETZNER_LIMIT: std::time::Duration = std::time::Duration::from_secs(15);

/// GET /api/admin/livekit-instances/{id}/metrics.
pub fn metrics(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let v = voice();
        if let Err(e) = by_id(&v.pool, &id).await {
            return goresp::error(&e, &ctx.request_id);
        }
        let (url, hetzner_server_id): (String, String) =
            sqlx::query_as("SELECT url, hetzner_server_id FROM livekit_instances WHERE id = $1")
                .bind(&id)
                .fetch_optional(&v.pool)
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
        let client = crate::ops::hetzner::client();
        match live_metrics(&url, &hetzner_server_id, client, gotime::now_nanos()).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GetInstanceMetrics once the instance is known: the /metrics scrape and,
/// when the instance names a Hetzner server and `client` exists, the
/// Hetzner read. Ok is the answer's `data`.
async fn live_metrics(
    url: &str,
    hetzner_server_id: &str,
    client: Option<&crate::ops::hetzner::Client>,
    now: i128,
) -> Result<String, GoError> {
    {
        let fetched_at = gotime::rfc3339_nanos(now);
        let m = crate::voice::metrics::fetch(url).await;
        // The Hetzner Cloud API is an independent source for CPU and
        // bandwidth; its failure only leaves hetzner_avail false.
        let mut hetzner = None;
        if !hetzner_server_id.is_empty()
            && let Some(client) = client
        {
            hetzner = crate::ops::hetzner::realtime_fetch(
                client,
                hetzner_server_id,
                (now / 1_000_000_000) as i64,
                std::time::Instant::now() + HETZNER_LIMIT,
            )
            .await
            .ok();
        }
        let (cpu_pct, bw_in, bw_out) = hetzner.unwrap_or_default();
        // encoding/json refuses NaN and the infinities (which ParseFloat
        // reads from "NaN" and "Inf"), and response.JSON then answers 500.
        if let Some(bad) = [cpu_pct, bw_in, bw_out]
            .into_iter()
            .find(|f| !f.is_finite())
        {
            let value = match bad {
                f if f.is_nan() => "NaN",
                f if f > 0.0 => "+Inf",
                _ => "-Inf",
            };
            return Err(GoError::chain(
                Sentinel::Internal,
                format!("json: unsupported value: {value}"),
            ));
        }
        let number = crate::music::go_float;
        let (streamers, viewers) = crate::voice::screen_share_stats();
        let json = Obj::new()
            .raw("goroutines", &m.goroutines.to_string())
            .raw("memory_used", &m.memory_used.to_string())
            .raw("room_count", &m.room_count.to_string())
            .raw("participant_count", &m.participant_count.to_string())
            .raw("track_publish_count", &m.track_publish_count.to_string())
            .raw(
                "track_subscribe_count",
                &m.track_subscribe_count.to_string(),
            )
            .raw("bytes_in", &m.bytes_in.to_string())
            .raw("bytes_out", &m.bytes_out.to_string())
            .raw("packets_in", &m.packets_in.to_string())
            .raw("packets_out", &m.packets_out.to_string())
            .raw("nack_total", &m.nack_total.to_string())
            .raw("cpu_pct", &number(cpu_pct))
            .raw("bw_in_bps", &number(bw_in))
            .raw("bw_out_bps", &number(bw_out))
            .bool("hetzner_avail", hetzner.is_some())
            .raw("screen_share_count", &streamers.to_string())
            .raw("screen_share_viewers", &viewers.to_string())
            .str("fetched_at", &fetched_at)
            .bool("available", m.available || hetzner.is_some())
            .finish();
        Ok(json)
    }
}

/// metricsHistoryService's period check, then the instance lookup.
/// `raw` is the query value's bytes: %q writes one that is not UTF-8 as
/// \xhh.
async fn history_period(
    pool: &PgPool,
    id: &str,
    raw: Vec<u8>,
) -> Result<(String, String), GoError> {
    let (period, days) = match raw.as_slice() {
        b"" | b"24h" => ("24h", 1),
        b"7d" => ("7d", 7),
        b"30d" => ("30d", 30),
        _ => {
            return Err(bad_request(&format!(
                "invalid period {} (expected 24h, 7d, or 30d)",
                crate::social::go_quote_bytes(&raw)
            )));
        }
    };
    let period = period.to_string();
    by_id(pool, id).await?;
    // periodCutoff: time.Now() in the local zone, read back as UTC.
    Ok((
        period,
        crate::voice::localtime::local_text_ago(days * 86_400),
    ))
}

/// GET /api/admin/livekit-instances/{id}/metrics/history.
pub fn metrics_history(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let v = voice();
        let raw = query_get_bytes(ctx.request.uri().query(), "period");
        let (period, cutoff) = match history_period(&v.pool, &id, raw).await {
            Ok(p) => p,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        let row = sqlx::query(
            "SELECT
			COUNT(*),
			COALESCE(MAX(participant_count), 0),
			COALESCE(AVG(participant_count), 0)::float8,
			COALESCE(MAX(room_count), 0),
			COALESCE(AVG(room_count), 0)::float8,
			COALESCE(MAX(memory_bytes), 0),
			COALESCE(AVG(memory_bytes), 0)::float8,
			COALESCE(MAX(cpu_pct), 0)::float8,
			COALESCE(AVG(cpu_pct), 0)::float8,
			COALESCE(MAX(bandwidth_in_bps), 0)::float8,
			COALESCE(AVG(bandwidth_in_bps), 0)::float8,
			COALESCE(MAX(bandwidth_out_bps), 0)::float8,
			COALESCE(AVG(bandwidth_out_bps), 0)::float8,
			COALESCE(MAX(goroutines), 0),
			COALESCE(AVG(goroutines), 0)::float8
		FROM livekit_metrics_history
		WHERE instance_id = $1
		  AND available = 1
		  AND collected_at >= $2::text::timestamptz",
        )
        .bind(&id)
        .bind(&cutoff)
        .fetch_one(&v.pool)
        .await;
        let row = match row {
            Ok(r) => r,
            Err(e) => {
                let e = internal(
                    "failed to get metrics history summary: failed to get metrics summary",
                    e,
                );
                return goresp::error(&e, &ctx.request_id);
            }
        };
        let f = |i: usize| crate::messages::delivery::go_float(row.get::<f64, _>(i));
        let n = |i: usize| row.get::<i64, _>(i).to_string();
        let json = Obj::new()
            .str("period", &period)
            .raw("sample_count", &n(0))
            .raw("peak_participants", &n(1))
            .raw("avg_participants", &f(2))
            .raw("peak_rooms", &n(3))
            .raw("avg_rooms", &f(4))
            .raw("peak_memory_bytes", &n(5))
            .raw(
                "avg_memory_bytes",
                &(row.get::<f64, _>(6) as u64).to_string(),
            )
            .raw("peak_cpu_pct", &f(7))
            .raw("avg_cpu_pct", &f(8))
            .raw("peak_bandwidth_in_bps", &f(9))
            .raw("avg_bandwidth_in_bps", &f(10))
            .raw("peak_bandwidth_out_bps", &f(11))
            .raw("avg_bandwidth_out_bps", &f(12))
            .raw("peak_goroutines", &n(13))
            .raw("avg_goroutines", &f(14))
            .finish();
        goresp::success(StatusCode::OK, &json)
    })
}

/// GET /api/admin/livekit-instances/{id}/metrics/timeseries: raw samples
/// for 24h, hourly averages for 7d and 6-hour averages for 30d.
pub fn metrics_timeseries(_app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = match instance_id(&ctx) {
            Ok(id) => id,
            Err(resp) => return resp,
        };
        let v = voice();
        let raw = query_get_bytes(ctx.request.uri().query(), "period");
        let (period, cutoff) = match history_period(&v.pool, &id, raw).await {
            Ok(p) => p,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        let bucket = match period.as_str() {
            "24h" => "collected_at",
            "7d" => "date_trunc('hour',collected_at)",
            _ => "date_bin(INTERVAL '6 hours',collected_at,TIMESTAMPTZ '2000-01-01 00:00:00+00')",
        };
        let sql = if period == "24h" {
            format!(
                "SELECT {}, cpu_pct, bandwidth_in_bps, bandwidth_out_bps,
				participant_count, memory_bytes, screen_share_count
			FROM livekit_metrics_history
			WHERE instance_id = $1 AND available = 1 AND collected_at >= $2::text::timestamptz
			ORDER BY collected_at ASC",
                epoch_micros!("collected_at")
            )
        } else {
            format!(
                "SELECT (EXTRACT(EPOCH FROM {bucket}) * 1000000)::bigint,AVG(cpu_pct),AVG(bandwidth_in_bps),AVG(bandwidth_out_bps),CAST(AVG(participant_count) AS INTEGER)::bigint,CAST(AVG(memory_bytes) AS BIGINT),CAST(AVG(screen_share_count) AS INTEGER)::bigint FROM livekit_metrics_history WHERE instance_id=$1 AND available=1 AND collected_at>=$2::text::timestamptz GROUP BY 1 ORDER BY 1"
            )
        };
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&id)
            .bind(&cutoff)
            .fetch_all(&v.pool)
            .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                let e = internal(
                    "failed to get metrics time series: failed to get metrics time series",
                    e,
                );
                return goresp::error(&e, &ctx.request_id);
            }
        };
        let mut points = Vec::new();
        for r in &rows {
            let f = |i: usize| crate::messages::delivery::go_float(r.get::<f64, _>(i));
            points.push(
                Obj::new()
                    .str("ts", &gotime::rfc3339_nano(r.get(0)))
                    .raw("cpu_pct", &f(1))
                    .raw("bw_in", &f(2))
                    .raw("bw_out", &f(3))
                    .raw("participants", &r.get::<i64, _>(4).to_string())
                    .raw("memory_bytes", &r.get::<i64, _>(5).to_string())
                    .raw("screen_shares", &r.get::<i64, _>(6).to_string())
                    .finish(),
            );
        }
        let json = if points.is_empty() {
            "null".to_string()
        } else {
            format!("[{}]", points.join(","))
        };
        goresp::success(StatusCode::OK, &json)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::hetzner::tests::{Fake, METRICS_OK, json, response};

    const SCRAPE: &str = "go_goroutines 42\nprocess_resident_memory_bytes 1.5e+06\n\
        livekit_room_total 2\nlivekit_participant_total 5\n\
        livekit_track_published_total{kind=\"audio\"} 3\nlivekit_track_published_total{kind=\"video\"} 1\n\
        livekit_track_subscribed_total 7\n\
        livekit_packet_bytes{direction=\"incoming\"} 1000\nlivekit_packet_bytes{direction=\"outgoing\"} 2000\n\
        livekit_packet_total{direction=\"incoming\"} 10\nlivekit_packet_total{direction=\"outgoing\"} 20\n\
        livekit_nack_total{a=\"1\"} 4\n";

    fn livekit(status: u16) -> (Fake, String) {
        let fake = Fake::start(vec![response(
            status,
            &[("Content-Type", "text/plain")],
            SCRAPE,
        )]);
        let url = format!("ws://127.0.0.1:{}", fake.port);
        (fake, url)
    }

    fn server(id: i64, cores: i64) -> Vec<u8> {
        json(
            200,
            &format!(r#"{{"server":{{"id":{id},"server_type":{{"cores":{cores}}}}}}}"#),
        )
    }

    // 2026-12-22T10:11:12.5Z.
    const NOW: i128 = 1_797_934_272_500_000_000;

    fn expected(counters: bool, cpu: &str, bw_in: &str, bw_out: &str, hetzner: bool) -> String {
        let numbers = if counters {
            "\"goroutines\":42,\"memory_used\":1500000,\"room_count\":2,\"participant_count\":5,\
             \"track_publish_count\":4,\"track_subscribe_count\":7,\"bytes_in\":1000,\"bytes_out\":2000,\
             \"packets_in\":10,\"packets_out\":20,\"nack_total\":4"
        } else {
            "\"goroutines\":0,\"memory_used\":0,\"room_count\":0,\"participant_count\":0,\
             \"track_publish_count\":0,\"track_subscribe_count\":0,\"bytes_in\":0,\"bytes_out\":0,\
             \"packets_in\":0,\"packets_out\":0,\"nack_total\":0"
        };
        format!(
            "{{{numbers},\"cpu_pct\":{cpu},\"bw_in_bps\":{bw_in},\"bw_out_bps\":{bw_out},\"hetzner_avail\":{hetzner},\
             \"screen_share_count\":0,\"screen_share_viewers\":0,\"fetched_at\":\"{}\",\"available\":{}}}",
            gotime::rfc3339_nanos(NOW),
            counters || hetzner
        )
    }

    /// GetInstanceMetrics with both sources: the scrape's counters and the
    /// Hetzner numbers of the last five minutes.
    #[tokio::test]
    async fn the_route_joins_the_scrape_and_hetzner() {
        let (lk, url) = livekit(200);
        let hetzner = Fake::start(vec![server(91_001, 4), json(200, METRICS_OK)]);
        let got = live_metrics(&url, "91001", Some(&hetzner.client()), NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(true, "87.5", "1000.5", "7", true))
        );
        assert!(lk.requests()[0].starts_with("GET /metrics HTTP/1.1"));
        let asked = hetzner.requests();
        assert!(asked[0].starts_with("GET /v1/servers/91001 HTTP/1.1"));
        assert!(asked[1].starts_with(
            "GET /v1/servers/91001/metrics?end=2026-12-22T10%3A11%3A12Z&start=2026-12-22T10%3A06%3A12Z&type=cpu&type=network "
        ));
    }

    /// Hetzner up, LiveKit down: still available, with zero counters.
    /// LiveKit up, Hetzner failing or not asked: hetzner_avail false.
    #[tokio::test]
    async fn either_source_alone_is_enough() {
        let (_lk, url) = livekit(503);
        let hetzner = Fake::start(vec![server(91_002, 2), json(200, METRICS_OK)]);
        let got = live_metrics(&url, "91002", Some(&hetzner.client()), NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(false, "175", "1000.5", "7", true))
        );

        let (_lk, url) = livekit(200);
        let failing = Fake::start(vec![json(
            403,
            r#"{"error":{"code":"forbidden","message":"no"}}"#,
        )]);
        let got = live_metrics(&url, "91003", Some(&failing.client()), NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(true, "0", "0", "0", false))
        );

        // No server id, or no token: the API is not asked.
        let (_lk, url) = livekit(200);
        let unused = Fake::start(vec![json(200, "{}")]);
        let got = live_metrics(&url, "", Some(&unused.client()), NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(true, "0", "0", "0", false))
        );
        let (_lk, url) = livekit(200);
        let got = live_metrics(&url, "91004", None, NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(true, "0", "0", "0", false))
        );
        assert!(unused.requests().is_empty());

        // Both down: every number zero, available false.
        let (_lk, url) = livekit(500);
        let got = live_metrics(&url, "", None, NOW).await;
        assert_eq!(
            got.map_err(|e| e.message()),
            Ok(expected(false, "0", "0", "0", false))
        );
    }

    /// A series value ParseFloat reads as NaN or an infinity cannot be
    /// encoded: Go's json.Marshal fails and the route answers 500.
    #[tokio::test]
    async fn a_value_json_cannot_hold_is_an_internal_error() {
        // (A server id each: the route caches the vCPU count per server.)
        for (id, raw, text) in [
            (91_005, "NaN", "NaN"),
            (91_006, "Inf", "+Inf"),
            (91_007, "-Infinity", "-Inf"),
        ] {
            let (_lk, url) = livekit(200);
            let body = format!(
                r#"{{"metrics":{{"time_series":{{"network.0.bandwidth.in":{{"values":[[1,"{raw}"]]}}}}}}}}"#
            );
            let hetzner = Fake::start(vec![server(id, 4), json(200, &body)]);
            let err = live_metrics(&url, &id.to_string(), Some(&hetzner.client()), NOW)
                .await
                .expect_err("an error");
            assert!(matches!(err.sentinel, Sentinel::Internal), "{raw}");
            assert!(
                err.message()
                    .ends_with(&format!("json: unsupported value: {text}")),
                "{raw}: {}",
                err.message()
            );
        }
    }
}
