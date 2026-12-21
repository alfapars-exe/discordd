//! handlers/audit_log.go ListServerAudit over services/audit_log_service.go
//! List and repository/sqlite_audit_log.go ListByServer.

use super::internal;
use crate::auth::handlers::{go_atoi, query_get};
use crate::epoch_micros;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::gotime;
use crate::servers::perm;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::Row;
use std::sync::Arc;

/// canViewAudit: admin or any of kick, ban, mute and deafen members.
fn can_view_audit(p: i64) -> bool {
    let bit = |name| perm::bit(name).unwrap_or(0);
    [
        "PermAdmin",
        "PermKickMembers",
        "PermBanMembers",
        "PermMuteMembers",
        "PermDeafenMembers",
    ]
    .iter()
    .any(|n| perm::has(p, bit(n)))
}

/// unmarshalSnapshot: json.Unmarshal into models.UserSnapshot; NULL, "" and
/// anything it refuses give no snapshot. A `null` document gives the zero
/// snapshot, as Unmarshal leaves the struct untouched.
fn snapshot_json(raw: Option<String>) -> Option<String> {
    let raw = raw.filter(|s| !s.is_empty())?;
    gojson::parse_document(raw.as_bytes())?;
    let (f, res) = gojson::decode(
        raw.as_bytes(),
        &[
            ("id", Kind::Str),
            ("username", Kind::Str),
            ("display_name", Kind::Str),
            ("avatar_url", Kind::Str),
        ],
    );
    if res.is_err() {
        return None;
    }
    let mut o = Obj::new()
        .str("id", &f[0].string())
        .str("username", &f[1].string());
    if !f[2].string().is_empty() {
        o = o.str("display_name", &f[2].string());
    }
    if !f[3].string().is_empty() {
        o = o.str("avatar_url", &f[3].string());
    }
    Some(o.finish())
}

/// GET /api/servers/{serverId}/audit.
pub fn list_server_audit(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let server_id = ctx.path_value("serverId");
        if server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "missing server id");
        }
        let raw = ctx.request.uri().query();
        let mut limit = 50;
        let l = query_get(raw, "limit");
        if !l.is_empty()
            && let Some(n) = go_atoi(&l)
            && n > 0
            && n <= 500
        {
            limit = n;
        }
        let b = query_get(raw, "before");
        let before = if b.is_empty() {
            None
        } else {
            gotime::parse_rfc3339(&b)
        };
        let bid = query_get(raw, "before_id");
        let before_id = (!bid.is_empty()).then_some(bid);
        match list(&app, &user_id, &server_id, limit, before, before_id).await {
            Ok(entries) => goresp::success(
                StatusCode::OK,
                &format!("{{\"entries\":[{}]}}", entries.join(",")),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

async fn list(
    app: &App,
    user_id: &str,
    server_id: &str,
    limit: i64,
    before: Option<i128>,
    before_id: Option<String>,
) -> Result<Vec<String>, GoError> {
    let perms = app
        .servers
        .effective_permissions(user_id, server_id)
        .await
        .map_err(|e| internal("resolve user roles", e))?;
    if !can_view_audit(perms) {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "audit channel requires moderator permission",
        ));
    }
    let limit = if limit <= 0 || limit > 500 { 50 } else { limit };
    let cols = concat!(
        "SELECT id, server_id, actor_user_id, target_user_id, event_type, metadata, actor_snapshot, target_snapshot, ",
        epoch_micros!("created_at"),
        " FROM audit_logs WHERE server_id = $1"
    );
    let rows = match (&before_id, before) {
        (Some(id), _) => {
            let sql = format!(
                "{cols} AND ( created_at < (SELECT created_at FROM audit_logs WHERE id = $2)
		            OR ( created_at = (SELECT created_at FROM audit_logs WHERE id = $3) AND id < $4 ) ) ORDER BY created_at DESC, id DESC LIMIT $5"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(server_id)
                .bind(id)
                .bind(id)
                .bind(id)
                .bind(limit)
                .fetch_all(&app.admin.pool)
                .await
        }
        (None, Some(t)) => {
            let sql = format!(
                "{cols} AND created_at < $2::timestamptz ORDER BY created_at DESC, id DESC LIMIT $3"
            );
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(server_id)
                .bind(gotime::rfc3339_nano(t.div_euclid(1000) as i64))
                .bind(limit)
                .fetch_all(&app.admin.pool)
                .await
        }
        (None, None) => {
            let sql = format!("{cols} ORDER BY created_at DESC, id DESC LIMIT $2");
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(server_id)
                .bind(limit)
                .fetch_all(&app.admin.pool)
                .await
        }
    }
    .map_err(|e| internal("list audit logs", e))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let scan = || -> Result<String, sqlx::Error> {
            let actor: Option<String> = row.try_get(6)?;
            let target: Option<String> = row.try_get(7)?;
            let created: Option<i64> = row.try_get(8)?;
            let mut o = Obj::new()
                .str("id", &row.try_get::<String, _>(0)?)
                .str("server_id", &row.try_get::<String, _>(1)?)
                .opt_str(
                    "actor_user_id",
                    row.try_get::<Option<String>, _>(2)?.as_deref(),
                )
                .opt_str(
                    "target_user_id",
                    row.try_get::<Option<String>, _>(3)?.as_deref(),
                )
                .str("event_type", &row.try_get::<String, _>(4)?)
                .str("metadata", &row.try_get::<String, _>(5)?);
            if let Some(s) = snapshot_json(actor) {
                o = o.raw("actor", &s);
            }
            if let Some(s) = snapshot_json(target) {
                o = o.raw("target", &s);
            }
            let created = created.ok_or_else(|| sqlx::Error::Decode("NULL created_at".into()))?;
            Ok(o.str("created_at", &gotime::rfc3339_nano(created)).finish())
        };
        out.push(scan().map_err(|e| internal("scan audit log", e))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_decode_like_json_unmarshal() {
        assert_eq!(snapshot_json(None), None);
        assert_eq!(snapshot_json(Some(String::new())), None);
        assert_eq!(snapshot_json(Some("{".into())), None);
        assert_eq!(snapshot_json(Some("[]".into())), None);
        assert_eq!(
            snapshot_json(Some("null".into())).as_deref(),
            Some("{\"id\":\"\",\"username\":\"\"}")
        );
        assert_eq!(
            snapshot_json(Some(
                "{\"ID\":\"a\",\"username\":\"b\",\"avatar_url\":\"<x>\"}".into()
            ))
            .as_deref(),
            Some("{\"id\":\"a\",\"username\":\"b\",\"avatar_url\":\"\\u003cx\\u003e\"}")
        );
    }

    #[test]
    fn audit_viewers() {
        assert!(can_view_audit(1 << 2));
        assert!(can_view_audit(1 << 9));
        assert!(!can_view_audit(1 << 5));
    }
}
