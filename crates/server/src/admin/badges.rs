//! handlers/badge.go over services/badge_service.go and
//! repository/sqlite_badge.go. The icon upload (multipart) waits for the
//! uploads domain and stays 501.
use crate::logx::err_text;

use super::internal;
use crate::auth::handlers::{body_limit, read_body};
use crate::auth::validate::contains_steering_chars;
use crate::epoch_micros;
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::gotime;
use crate::hub::{Frame, publish};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use std::sync::Arc;

const MAX_NAME: usize = 20;
const MAX_PER_USER: i64 = 3;

/// models.Badge.
struct Badge {
    id: String,
    name: String,
    icon: String,
    icon_type: String,
    color1: String,
    color2: Option<String>,
    created_by: String,
    created_at: String,
}

impl Badge {
    fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("name", &self.name)
            .str("icon", &self.icon)
            .str("icon_type", &self.icon_type)
            .str("color1", &self.color1)
            .opt_str("color2", self.color2.as_deref())
            .str("created_by", &self.created_by)
            .str("created_at", &self.created_at)
            .finish()
    }

    fn scan(row: &PgRow, at: usize) -> Result<Badge, sqlx::Error> {
        Ok(Badge {
            id: row.try_get(at)?,
            name: row.try_get(at + 1)?,
            icon: row.try_get(at + 2)?,
            icon_type: row.try_get(at + 3)?,
            color1: row.try_get(at + 4)?,
            color2: row.try_get(at + 5)?,
            created_by: row.try_get(at + 6)?,
            created_at: gotime::rfc3339_nano(row.try_get(at + 7)?),
        })
    }
}

const BADGE_COLS: &str = concat!(
    "id, name, icon, icon_type, color1, color2, created_by, ",
    epoch_micros!("created_at")
);

/// generateID: 8 random bytes as hex.
fn generate_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// GetByID: None when there is no row.
async fn badge_by_id(pool: &PgPool, id: &str) -> Result<Option<Badge>, String> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {BADGE_COLS} FROM badges WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| format!("get badge by id: {e}", e = err_text(&e)))?;
    row.map(|r| Badge::scan(&r, 0).map_err(|e| format!("get badge by id: {e}", e = err_text(&e))))
        .transpose()
}

struct BadgeRequest {
    name: String,
    icon: String,
    icon_type: String,
    color1: String,
    color2: Option<String>,
}

fn decode_request(body: &[u8]) -> Option<BadgeRequest> {
    let (f, res) = gojson::decode(
        body,
        &[
            ("name", Kind::Str),
            ("icon", Kind::Str),
            ("icon_type", Kind::Str),
            ("color1", Kind::Str),
            ("color2", Kind::OptStr),
        ],
    );
    res.ok()?;
    Some(BadgeRequest {
        name: f[0].string(),
        icon: f[1].string(),
        icon_type: f[2].string(),
        color1: f[3].string(),
        color2: match &f[4] {
            Field::Str(s) => Some(s.clone()),
            _ => None,
        },
    })
}

fn check_name(name: &str) -> Result<(), GoError> {
    if name.is_empty() {
        return Err(GoError::new(Sentinel::BadRequest, "badge name is required"));
    }
    if name.chars().count() > MAX_NAME {
        return Err(GoError::new(
            Sentinel::BadRequest,
            format!("badge name too long (max {MAX_NAME})"),
        ));
    }
    if contains_steering_chars(name) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "badge name contains disallowed control or formatting characters",
        ));
    }
    Ok(())
}

fn admin_id(ctx: &Ctx) -> Option<String> {
    ctx.user.as_ref().map(|u| u.id.clone())
}

fn invalid_body() -> axum::response::Response {
    error_message(StatusCode::BAD_REQUEST, "invalid request body")
}

/// GET /api/badges.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {BADGE_COLS} FROM badges ORDER BY created_at DESC"
        )))
        .fetch_all(&app.admin.pool)
        .await
        .map_err(|e| internal("list badges", e));
        let rows = match rows {
            Ok(r) => r,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            match Badge::scan(r, 0) {
                Ok(b) => items.push(b.to_json()),
                Err(e) => return goresp::error(&internal("scan badge", e), &ctx.request_id),
            }
        }
        goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
    })
}

/// POST /api/badges.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(admin) = admin_id(&ctx) else {
            return super::unauthorized_in_context();
        };
        let limit = body_limit(&ctx);
        let Some(req) = decode_request(&read_body(&mut ctx, limit).await) else {
            return invalid_body();
        };
        let result = async {
            check_name(&req.name)?;
            if req.icon_type != "builtin" && req.icon_type != "custom" {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "icon_type must be 'builtin' or 'custom'",
                ));
            }
            if req.color1.is_empty() {
                return Err(GoError::new(Sentinel::BadRequest, "color1 is required"));
            }
            let now = gotime::now_nanos();
            let badge = Badge {
                id: generate_id(),
                name: req.name,
                icon: req.icon,
                icon_type: req.icon_type,
                color1: req.color1,
                color2: req.color2,
                created_by: admin,
                created_at: gotime::rfc3339_nanos(now),
            };
            sqlx::query(
                "INSERT INTO badges (id, name, icon, icon_type, color1, color2, created_by, created_at)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz)",
            )
            .bind(&badge.id)
            .bind(&badge.name)
            .bind(&badge.icon)
            .bind(&badge.icon_type)
            .bind(&badge.color1)
            .bind(&badge.color2)
            .bind(&badge.created_by)
            .bind(gotime::rfc3339_nano(now.div_euclid(1000) as i64))
            .execute(&app.admin.pool)
            .await
            .map_err(|e| internal("create badge", format!("create badge: {e}", e = err_text(&e))))?;
            Ok(badge)
        }
        .await;
        match result {
            Ok(b) => goresp::success(StatusCode::CREATED, &b.to_json()),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/badges/{id}.
pub fn update(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if admin_id(&ctx).is_none() {
            return super::unauthorized_in_context();
        }
        let id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let Some(req) = decode_request(&read_body(&mut ctx, limit).await) else {
            return invalid_body();
        };
        let pool = &app.admin.pool;
        let result = async {
            let mut b = badge_by_id(pool, &id)
                .await
                .map_err(|e| internal("update badge", e))?
                .ok_or_else(|| GoError::new(Sentinel::NotFound, "badge not found"))?;
            check_name(&req.name)?;
            b.name = req.name;
            b.icon = req.icon;
            b.icon_type = req.icon_type;
            b.color1 = req.color1;
            b.color2 = req.color2;
            let r = sqlx::query(
                "UPDATE badges SET name = $1, icon = $2, icon_type = $3, color1 = $4, color2 = $5 WHERE id = $6",
            )
            .bind(&b.name)
            .bind(&b.icon)
            .bind(&b.icon_type)
            .bind(&b.color1)
            .bind(&b.color2)
            .bind(&b.id)
            .execute(pool)
            .await
            .map_err(|e| internal("update badge", e))?;
            if r.rows_affected() == 0 {
                return Err(internal("update badge", "sql: no rows in result set"));
            }
            Ok(b)
        }
        .await;
        match result {
            Ok(b) => goresp::success(StatusCode::OK, &b.to_json()),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/badges/{id}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if admin_id(&ctx).is_none() {
            return super::unauthorized_in_context();
        }
        let id = ctx.path_value("id");
        let pool = &app.admin.pool;
        let result = async {
            badge_by_id(pool, &id)
                .await
                .map_err(|e| internal("delete badge", e))?
                .ok_or_else(|| GoError::new(Sentinel::NotFound, "badge not found"))?;
            sqlx::query("DELETE FROM badges WHERE id = $1")
                .bind(&id)
                .execute(pool)
                .await
                .map_err(|e| internal("delete badge", e))?;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"badge deleted\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/badges/{id}/assign.
pub fn assign(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(admin) = admin_id(&ctx) else {
            return super::unauthorized_in_context();
        };
        let badge_id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("user_id", Kind::Str)]);
        if res.is_err() {
            return invalid_body();
        }
        let user_id = f[0].string();
        if user_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "user_id is required");
        }
        let pool = &app.admin.pool;
        let result = async {
            let badge = badge_by_id(pool, &badge_id)
                .await
                .map_err(|e| internal("assign badge", e))?
                .ok_or_else(|| GoError::new(Sentinel::NotFound, "badge not found"))?;
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM user_badges WHERE user_id = $1")
                    .bind(&user_id)
                    .fetch_one(pool)
                    .await
                    .map_err(|e| internal("assign badge count: count user badges", e))?;
            if count >= MAX_PER_USER {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    format!("user already has maximum number of badges ({MAX_PER_USER})"),
                ));
            }
            let now = gotime::now_nanos();
            let id = generate_id();
            sqlx::query(
                "INSERT INTO user_badges (id, user_id, badge_id, assigned_by, assigned_at)
		VALUES ($1, $2, $3, $4, $5::timestamptz)",
            )
            .bind(&id)
            .bind(&user_id)
            .bind(&badge_id)
            .bind(&admin)
            .bind(gotime::rfc3339_nano(now.div_euclid(1000) as i64))
            .execute(pool)
            .await
            .map_err(|e| internal("assign badge", e))?;
            let ub = Obj::new()
                .str("id", &id)
                .str("user_id", &user_id)
                .str("badge_id", &badge_id)
                .str("assigned_by", &admin)
                .str("assigned_at", &gotime::rfc3339_nanos(now))
                .raw("badge", &badge.to_json())
                .finish();
            // map[string]any{"user_id", "user_badge"}: sorted keys.
            let event = Obj::new()
                .raw("user_badge", &ub)
                .str("user_id", &user_id)
                .finish();
            publish::to_all(Frame {
                op: "badge_assign",
                data: &event,
                ..Frame::default()
            });
            Ok(ub)
        }
        .await;
        match result {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/badges/{id}/assign/{userId}.
pub fn unassign(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if admin_id(&ctx).is_none() {
            return super::unauthorized_in_context();
        }
        let badge_id = ctx.path_value("id");
        let user_id = ctx.path_value("userId");
        let r = sqlx::query("DELETE FROM user_badges WHERE user_id = $1 AND badge_id = $2")
            .bind(&user_id)
            .bind(&badge_id)
            .execute(&app.admin.pool)
            .await;
        match r {
            Ok(r) if r.rows_affected() > 0 => {
                let event = Obj::new()
                    .str("badge_id", &badge_id)
                    .str("user_id", &user_id)
                    .finish();
                publish::to_all(Frame {
                    op: "badge_unassign",
                    data: &event,
                    ..Frame::default()
                });
                goresp::success(StatusCode::OK, "{\"message\":\"badge unassigned\"}")
            }
            // sql.ErrNoRows carries no sentinel: 500.
            Ok(_) => goresp::error(
                &internal(
                    "unassign badge: unassign badge",
                    "sql: no rows in result set",
                ),
                &ctx.request_id,
            ),
            Err(e) => goresp::error(
                &internal("unassign badge: unassign badge", e),
                &ctx.request_id,
            ),
        }
    })
}

/// GET /api/users/{userId}/badges.
pub fn user_badges(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user_id = ctx.path_value("userId");
        let rows = sqlx::query(concat!(
            "SELECT ub.id, ub.user_id, ub.badge_id, ub.assigned_by, ",
            epoch_micros!("ub.assigned_at"),
            ", b.id, b.name, b.icon, b.icon_type, b.color1, b.color2, b.created_by, ",
            epoch_micros!("b.created_at"),
            " FROM user_badges ub JOIN badges b ON b.id = ub.badge_id WHERE ub.user_id = $1 ORDER BY ub.assigned_at ASC"
        ))
        .bind(&user_id)
        .fetch_all(&app.admin.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => return goresp::error(&internal("get user badges", e), &ctx.request_id),
        };
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let one = || -> Result<String, sqlx::Error> {
                let b = Badge::scan(r, 5)?;
                Ok(Obj::new()
                    .str("id", &r.try_get::<String, _>(0)?)
                    .str("user_id", &r.try_get::<String, _>(1)?)
                    .str("badge_id", &r.try_get::<String, _>(2)?)
                    .str("assigned_by", &r.try_get::<String, _>(3)?)
                    .str("assigned_at", &gotime::rfc3339_nano(r.try_get(4)?))
                    .raw("badge", &b.to_json())
                    .finish())
            };
            match one() {
                Ok(j) => items.push(j),
                Err(e) => {
                    return goresp::error(&internal("scan user badge", e), &ctx.request_id);
                }
            }
        }
        goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
    })
}
