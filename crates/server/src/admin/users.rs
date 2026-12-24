//! The database-only admin user and server routes of handlers/admin.go:
//! ListUsers, ListServers (livekit_admin_service.go over the repositories'
//! ListAll*WithStats), PlatformBanUser, PlatformUnbanUser and
//! SetUserPlatformAdmin (admin_user_service.go).
use crate::logx::err_text;

use super::internal;
use crate::auth::handlers::{body_limit, read_body};
use crate::auth::repo::user_by_id;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::gotime;
use crate::messages::delivery::go_float;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::collections::HashSet;
use std::sync::Arc;

/// A timestamptz scanned into a Go string: RFC3339Nano in UTC.
fn ts(row: &PgRow, i: usize) -> Result<Option<String>, sqlx::Error> {
    Ok(row.try_get::<Option<i64>, _>(i)?.map(gotime::rfc3339_nano))
}

/// A numeric scanned into float64: the driver hands over the text and
/// database/sql parses it.
fn float(row: &PgRow, i: usize) -> Result<String, sqlx::Error> {
    let text: String = row.try_get(i)?;
    Ok(go_float(text.parse::<f64>().unwrap_or(0.0)))
}

fn json_opt(v: Option<String>) -> String {
    v.map_or_else(|| "null".to_owned(), |s| goresp::json_string(&s))
}

/// `time.Now().UTC().Format("2006-01-02 15:04:05")` for a Unix time: the
/// form livekit_admin_service.go writes into last_activity for a user or a
/// server with a live voice session. It is not the RFC 3339 form the stored
/// value is scanned into; Go sends the two side by side and so does Rust.
fn voice_now(unix: i64) -> String {
    let (y, m, d) = gotime::civil(unix.div_euclid(86_400));
    let sod = unix.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

fn now_unix() -> i64 {
    (gotime::now_nanos() / 1_000_000_000) as i64
}

/// The last_activity a list row carries: "now" while the row's user or
/// server has a live voice session, else the stored value.
fn last_activity(stored: Option<String>, in_voice: bool, now: Option<&str>) -> Option<String> {
    match now {
        Some(now) if in_voice => Some(now.to_owned()),
        _ => stored,
    }
}

/// voiceProvider.GetAllVoiceStates: (user, channel) of every live voice
/// session; empty before the voice service starts.
fn voice_sessions() -> Vec<(String, String)> {
    crate::voice::get().map_or_else(Vec::new, |v| {
        v.all_states()
            .into_iter()
            .map(|s| (s.user_id, s.channel_id))
            .collect()
    })
}

/// getActiveVoiceUserIDs.
fn active_voice_users() -> HashSet<String> {
    voice_sessions().into_iter().map(|(user, _)| user).collect()
}

/// getActiveVoiceServerIDs: the servers of the channels that hold a voice
/// session. A voice state knows its channel; the server comes from the
/// channel row (channelRepo.GetByID), one read per distinct channel, and a
/// channel that is gone or cannot be read is skipped.
async fn active_voice_servers(pool: &sqlx::PgPool) -> HashSet<String> {
    let channels: HashSet<String> = voice_sessions().into_iter().map(|(_, ch)| ch).collect();
    let mut servers = HashSet::new();
    for channel in channels {
        let row = sqlx::query_scalar::<_, String>("SELECT server_id FROM channels WHERE id = $1")
            .bind(&channel)
            .fetch_optional(pool)
            .await;
        if let Ok(Some(server)) = row {
            servers.insert(server);
        }
    }
    servers
}

/// GET /api/admin/users.
pub fn list_users(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rows = sqlx::query(
            "SELECT u.id, u.username, u.display_name, u.avatar_url, u.is_platform_admin <> 0, u.is_platform_banned <> 0,
			(EXTRACT(EPOCH FROM u.created_at) * 1000000)::bigint, u.status,
			(EXTRACT(EPOCH FROM (SELECT MAX(val) FROM (
				SELECT MAX(m.created_at) AS val FROM messages m WHERE m.user_id = u.id
				UNION ALL
				SELECT u.last_voice_activity
			) sub WHERE val IS NOT NULL)) * 1000000)::bigint,
			(SELECT COUNT(*) FROM messages m2 WHERE m2.user_id = u.id),
			(COALESCE(
				(SELECT SUM(a.file_size) FROM attachments a
				 INNER JOIN messages m3 ON a.message_id = m3.id
				 WHERE m3.user_id = u.id), 0
			) / 1048576.0)::text,
			(SELECT COUNT(*) FROM servers sv
			 LEFT JOIN livekit_instances li ON sv.livekit_instance_id = li.id
			 WHERE sv.owner_id = u.id AND COALESCE(li.is_platform_managed, 0) = 0),
			(SELECT COUNT(*) FROM servers sv2
			 LEFT JOIN livekit_instances li2 ON sv2.livekit_instance_id = li2.id
			 WHERE sv2.owner_id = u.id AND COALESCE(li2.is_platform_managed, 0) = 1),
			(SELECT COUNT(*) FROM server_members sm WHERE sm.user_id = u.id),
			(SELECT COUNT(*) FROM bans b WHERE b.user_id = u.id)
		FROM users u
		WHERE u.is_bot = 0
		ORDER BY u.created_at DESC",
        )
        .fetch_all(&app.admin.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                return goresp::error(
                    &internal(
                        "failed to list all users",
                        format!("failed to list all users with stats: {e}", e = err_text(&e)),
                    ),
                    &ctx.request_id,
                );
            }
        };
        // Users in a voice channel right now are active now: the stored
        // value only records when they joined.
        let active = active_voice_users();
        let now = (!active.is_empty()).then(|| voice_now(now_unix()));
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let one = || -> Result<String, sqlx::Error> {
                let id: String = r.try_get(0)?;
                let seen = last_activity(ts(r, 8)?, active.contains(&id), now.as_deref());
                Ok(Obj::new()
                    .str("id", &id)
                    .str("username", &r.try_get::<String, _>(1)?)
                    .opt_str(
                        "display_name",
                        r.try_get::<Option<String>, _>(2)?.as_deref(),
                    )
                    .opt_str("avatar_url", r.try_get::<Option<String>, _>(3)?.as_deref())
                    .bool("is_platform_admin", r.try_get(4)?)
                    .str("created_at", &ts(r, 6)?.unwrap_or_default())
                    .str("status", &r.try_get::<String, _>(7)?)
                    .raw("last_activity", &json_opt(seen))
                    .raw("message_count", &r.try_get::<i64, _>(9)?.to_string())
                    .raw("storage_mb", &float(r, 10)?)
                    .raw("owned_self_servers", &r.try_get::<i64, _>(11)?.to_string())
                    .raw("owned_mqvi_servers", &r.try_get::<i64, _>(12)?.to_string())
                    .raw("member_server_count", &r.try_get::<i64, _>(13)?.to_string())
                    .raw("ban_count", &r.try_get::<i64, _>(14)?.to_string())
                    .bool("is_platform_banned", r.try_get(5)?)
                    .finish())
            };
            match one() {
                Ok(j) => items.push(j),
                Err(e) => {
                    return goresp::error(
                        &internal(
                            "failed to list all users",
                            format!("scan admin user: {e}", e = err_text(&e)),
                        ),
                        &ctx.request_id,
                    );
                }
            }
        }
        goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
    })
}

/// GET /api/admin/servers.
pub fn list_servers(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rows = sqlx::query(
            "SELECT s.id, s.name, s.icon_url, s.owner_id, COALESCE(u.username, ''),
			(EXTRACT(EPOCH FROM s.created_at) * 1000000)::bigint,
			(CASE
				WHEN s.livekit_instance_id IS NOT NULL AND li.id IS NULL THEN 1
				ELSE COALESCE(li.is_platform_managed, 0)
			END) <> 0,
			s.livekit_instance_id,
			(SELECT COUNT(*) FROM server_members sm WHERE sm.server_id = s.id),
			(SELECT COUNT(*) FROM channels c WHERE c.server_id = s.id),
			(SELECT COUNT(*) FROM messages m
			 INNER JOIN channels c2 ON m.channel_id = c2.id
			 WHERE c2.server_id = s.id),
			(COALESCE(
				(SELECT SUM(a.file_size) FROM attachments a
				 INNER JOIN messages m2 ON a.message_id = m2.id
				 INNER JOIN channels c3 ON m2.channel_id = c3.id
				 WHERE c3.server_id = s.id), 0
			) / 1048576.0)::text,
			(EXTRACT(EPOCH FROM (SELECT MAX(val) FROM (
				SELECT MAX(m3.created_at) AS val FROM messages m3
				 INNER JOIN channels c4 ON m3.channel_id = c4.id
				 WHERE c4.server_id = s.id
				 UNION ALL SELECT s.last_voice_activity
			) activity WHERE val IS NOT NULL)) * 1000000)::bigint
		FROM servers s
		LEFT JOIN users u ON s.owner_id = u.id
		LEFT JOIN livekit_instances li ON s.livekit_instance_id = li.id
		ORDER BY s.created_at DESC",
        )
        .fetch_all(&app.admin.pool)
        .await;
        let rows = match rows {
            Ok(r) => r,
            Err(e) => {
                return goresp::error(
                    &internal(
                        "failed to list all servers",
                        format!(
                            "failed to list all servers with stats: {e}",
                            e = err_text(&e)
                        ),
                    ),
                    &ctx.request_id,
                );
            }
        };
        // Servers with a live voice session are active now.
        let active = active_voice_servers(&app.admin.pool).await;
        let now = (!active.is_empty()).then(|| voice_now(now_unix()));
        let mut items = Vec::with_capacity(rows.len());
        for r in &rows {
            let one = || -> Result<String, sqlx::Error> {
                let id: String = r.try_get(0)?;
                let seen = last_activity(ts(r, 12)?, active.contains(&id), now.as_deref());
                Ok(Obj::new()
                    .str("id", &id)
                    .str("name", &r.try_get::<String, _>(1)?)
                    .opt_str("icon_url", r.try_get::<Option<String>, _>(2)?.as_deref())
                    .str("owner_id", &r.try_get::<String, _>(3)?)
                    .str("owner_username", &r.try_get::<String, _>(4)?)
                    .str("created_at", &ts(r, 5)?.unwrap_or_default())
                    .bool("is_platform_managed", r.try_get(6)?)
                    .opt_str(
                        "livekit_instance_id",
                        r.try_get::<Option<String>, _>(7)?.as_deref(),
                    )
                    .raw("member_count", &r.try_get::<i64, _>(8)?.to_string())
                    .raw("channel_count", &r.try_get::<i64, _>(9)?.to_string())
                    .raw("message_count", &r.try_get::<i64, _>(10)?.to_string())
                    .raw("storage_mb", &float(r, 11)?)
                    .raw("last_activity", &json_opt(seen))
                    .finish())
            };
            match one() {
                Ok(j) => items.push(j),
                Err(e) => {
                    return goresp::error(
                        &internal(
                            "failed to list all servers",
                            format!("scan admin server: {e}", e = err_text(&e)),
                        ),
                        &ctx.request_id,
                    );
                }
            }
        }
        goresp::success(StatusCode::OK, &format!("[{}]", items.join(",")))
    })
}

/// The common head of the three user routes: the admin and the target id.
pub(crate) fn head(ctx: &Ctx) -> Result<(String, String), axum::response::Response> {
    let Some(admin) = ctx.user.as_ref() else {
        return Err(error_message(StatusCode::UNAUTHORIZED, "unauthorized"));
    };
    let target = ctx.path_value("id");
    if target.is_empty() {
        return Err(error_message(
            StatusCode::BAD_REQUEST,
            "user id is required",
        ));
    }
    Ok((admin.id.clone(), target))
}

pub(crate) async fn target(app: &App, id: &str) -> Result<crate::auth::user::User, GoError> {
    let mut conn = app
        .admin
        .pool
        .acquire()
        .await
        .map_err(|e| internal("target user not found", e))?;
    match user_by_id(&mut conn, id).await {
        Ok(Some(u)) => Ok(u),
        Ok(None) => Err(GoError::chain(
            Sentinel::NotFound,
            "target user not found: not found",
        )),
        Err(e) => Err(internal(
            "target user not found",
            format!(
                "target user not found: failed to get user by id: {e}",
                e = err_text(&e)
            ),
        )),
    }
}

/// RowsAffected 0 is pkg.ErrNotFound wrapped by the service.
fn affected(
    r: Result<sqlx::postgres::PgQueryResult, sqlx::Error>,
    wrap: &str,
    repo: &str,
) -> Result<(), GoError> {
    match r {
        Ok(r) if r.rows_affected() == 0 => Err(GoError::chain(
            Sentinel::NotFound,
            format!("{wrap}: not found"),
        )),
        Ok(_) => Ok(()),
        Err(e) => Err(internal(
            wrap,
            format!("{wrap}: {repo}: {e}", e = err_text(&e)),
        )),
    }
}

/// POST /api/admin/users/{id}/ban.
pub fn ban(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (admin, target_id) = match head(&ctx) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(
            &body,
            &[("reason", Kind::Str), ("delete_messages", Kind::Bool)],
        );
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let reason = f[0].string();
        let delete_messages = f[1].boolean();
        let pool = &app.admin.pool;
        let result = async {
            if admin == target_id {
                return Err(GoError::new(Sentinel::BadRequest, "cannot ban yourself"));
            }
            let t = target(&app, &target_id).await?;
            if t.is_platform_admin {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "cannot ban a platform admin",
                ));
            }
            if t.is_platform_banned {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "user is already banned",
                ));
            }
            affected(
                sqlx::query(
                    "UPDATE users SET is_platform_banned = 1, platform_ban_reason = $1, platform_banned_by = $2,
			platform_banned_at = CURRENT_TIMESTAMP, token_version = token_version + 1 WHERE id = $3",
                )
                .bind(&reason)
                .bind(&admin)
                .bind(&target_id)
                .execute(pool)
                .await,
                "failed to ban user",
                "failed to platform ban user",
            )?;
            if delete_messages {
                let steps = [
                    (
                        "DELETE FROM saved_messages WHERE message_id IN (SELECT id FROM messages WHERE user_id = $1)",
                        "failed to delete saved references to user messages",
                    ),
                    (
                        "DELETE FROM saved_messages WHERE dm_message_id IN (SELECT id FROM dm_messages WHERE user_id = $1)",
                        "failed to delete saved references to user DM messages",
                    ),
                    ("DELETE FROM messages WHERE user_id = $1", "failed to delete user messages"),
                    ("DELETE FROM dm_messages WHERE user_id = $1", "failed to delete user DM messages"),
                ];
                for (sql, what) in steps {
                    if let Err(e) = sqlx::query(sql).bind(&target_id).execute(pool).await {
                        return Err(internal(
                            "failed to delete user messages",
                            format!("failed to delete user messages: {what}: {e}", e = err_text(&e)),
                        ));
                    }
                }
            }
            end_banned_sessions(crate::voice::get(), &target_id).await;
            // The ban notice: only with a reason, an address and a
            // configured sender. A failed send is logged and the ban stands.
            if !reason.is_empty()
                && let (Some(to), Some(sender)) = (t.email.as_deref(), app.email.sender.as_ref())
                && let Err(e) = sender.send_platform_ban(to, &reason).await
            {
                crate::logx::Rec::error(
                    "service.admin_user",
                    "failed to send ban notification email",
                )
                .str("target_id", &target_id)
                .err("err", &e.text())
                .log();
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"user banned\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/admin/users/{id}/ban.
pub fn unban(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (admin, target_id) = match head(&ctx) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let result = async {
            if admin == target_id {
                return Err(GoError::new(Sentinel::BadRequest, "cannot unban yourself"));
            }
            let t = target(&app, &target_id).await?;
            if !t.is_platform_banned {
                return Err(GoError::new(Sentinel::BadRequest, "user is not banned"));
            }
            affected(
                sqlx::query(
                    "UPDATE users SET is_platform_banned = 0, platform_ban_reason = '', platform_banned_by = '',
			platform_banned_at = NULL WHERE id = $1",
                )
                .bind(&target_id)
                .execute(&app.admin.pool)
                .await,
                "failed to unban user",
                "failed to platform unban user",
            )?;
            crate::permcache::invalidate_user(&target_id);
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"user unbanned\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/admin/users/{id}/platform-admin.
pub fn set_admin(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (admin, target_id) = match head(&ctx) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("is_admin", Kind::Bool)]);
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let is_admin = f[0].boolean();
        let result = async {
            if admin == target_id {
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    "cannot modify your own admin status",
                ));
            }
            target(&app, &target_id).await?;
            affected(
                sqlx::query("UPDATE users SET is_platform_admin = $1 WHERE id = $2")
                    .bind(i64::from(is_admin))
                    .bind(&target_id)
                    .execute(&app.admin.pool)
                    .await,
                "failed to update admin status",
                "failed to set platform admin",
            )?;
            crate::permcache::invalidate_user(&target_id);
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"admin status updated\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// voiceKit.DisconnectUser, then hub.DisconnectUser
/// (admin_user_service.go:110-111). Go's voice call returns with the
/// session removed, so it is awaited here, before the sockets close: the
/// publish helper would only start it in a task of its own (its second
/// attempt then finds nothing). The lists read `all_states`, so a read
/// right after the answer no longer shows the banned user as active. Then
/// the HTTP auth cache goes, so the ban applies on the next call.
async fn end_banned_sessions(voice: Option<std::sync::Arc<crate::voice::Voice>>, target: &str) {
    if let Some(voice) = voice {
        voice.disconnect_user(target).await;
    }
    crate::hub::publish::disconnect_user(target);
    crate::permcache::invalidate_user(target);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The ban's voice step is done when it returns (a disconnect left to
    /// a task would not have run yet on this one-thread runtime).
    #[tokio::test]
    async fn a_ban_ends_the_voice_session_before_it_goes_on() {
        let voice = crate::auth::account::tests::voice_with_seated("banned-user");
        end_banned_sessions(Some(voice.clone()), "banned-user").await;
        assert!(voice.user_state("banned-user").is_none());
    }

    #[test]
    fn voice_now_is_gos_space_separated_utc_form() {
        assert_eq!(voice_now(0), "1970-01-01 00:00:00");
        // 2026-12-22T14:05:09Z
        assert_eq!(voice_now(1_797_948_309), "2026-12-22 14:05:09");
        // The last second of a leap day.
        assert_eq!(voice_now(1_709_251_199), "2024-02-29 23:59:59");
    }

    #[test]
    fn last_activity_is_now_only_for_a_live_voice_session() {
        let stored = Some("2025-03-04T10:11:12.345678Z".to_owned());
        let now = Some("2026-12-22 14:05:09");
        // In voice: now, whatever is stored (also for a row with no activity).
        assert_eq!(last_activity(stored.clone(), true, now).as_deref(), now);
        assert_eq!(last_activity(None, true, now).as_deref(), now);
        // Not in voice: the stored value, null included.
        assert_eq!(last_activity(stored.clone(), false, now), stored);
        assert_eq!(last_activity(None, false, now), None);
        // Nobody is in voice at all: Go never takes the time.
        assert_eq!(last_activity(stored.clone(), false, None), stored);
    }

    #[test]
    fn no_voice_service_means_nobody_is_in_voice() {
        // voice::get() is None in a unit test process.
        assert!(voice_sessions().is_empty());
        assert!(active_voice_users().is_empty());
    }
}
