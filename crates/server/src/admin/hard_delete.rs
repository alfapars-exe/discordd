//! The platform admin's destructive deletes: Admin.HardDeleteUser
//! (handlers/admin.go, services/admin_user_service.go,
//! repository/sqlite_user_moderation.go hardDeleteUserStmts) and
//! Admin.AdminDeleteServer (services/admin_server_service.go).
//!
//! Both collect the upload files that die with the rows first, delete in one
//! transaction through the same server cascade the owner's delete uses, and
//! remove the files only once that committed. A reason, when given, is
//! e-mailed to the person affected (best effort).
use crate::logx::err_text;

use super::internal;
use super::users::{head, target};
use crate::auth::handlers::{body_limit, read_body};
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::hub::{Frame, publish};
use crate::servers::lifecycle::{CascadeError, delete_cascade, server_file_urls};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::{Connection, PgConnection};
use std::sync::Arc;

/// `var req struct{ Reason string }; _ = json.NewDecoder(r.Body).Decode(&req)`:
/// any decode error leaves what was decoded (a type error) or nothing.
async fn reason(ctx: &mut Ctx) -> String {
    let limit = body_limit(ctx);
    let body = read_body(ctx, limit).await;
    let (f, _) = gojson::decode(&body, &[("reason", Kind::Str)]);
    f[0].string()
}

/// GetOwnedServerFileURLs: every owned server's files, then the user's own
/// entrance clips.
async fn owned_file_urls(conn: &mut PgConnection, user: &str) -> Result<Vec<String>, String> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM servers WHERE owner_id = $1")
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| format!("failed to query owned servers: {e}", e = err_text(&e)))?;
    let mut urls = Vec::new();
    for id in &ids {
        urls.extend(server_file_urls(conn, id).await.map_err(|e| err_text(&e))?);
    }
    let clips: Vec<String> =
        sqlx::query_scalar("SELECT file_url FROM user_entrance_sounds WHERE user_id = $1")
            .bind(user)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| format!("failed to query entrance sound urls: {e}", e = err_text(&e)))?;
    urls.extend(clips);
    Ok(urls)
}

/// hardDeleteUserStmts after the retained-identity check: (what, SQL) in
/// Go's order; `$1` is the user, `$2` (where used) the admin.
const BEFORE_SERVERS: &[(&str, &str)] = &[
    (
        "failed to remove email verification data",
        "DELETE FROM account_email_tokens WHERE user_id=$1",
    ),
    (
        "failed to remove email unsubscribe tokens",
        "DELETE FROM email_unsubscribe_tokens WHERE user_id=$1",
    ),
    (
        "failed to remove account lifecycle",
        "DELETE FROM account_lifecycle WHERE user_id=$1",
    ),
    (
        "failed to remove account security data",
        "DELETE FROM account_mfa WHERE user_id=$1",
    ),
    (
        "failed to clean up bans for user",
        "DELETE FROM bans WHERE user_id = $1",
    ),
];

const AFTER_SERVERS: &[(&str, &str)] = &[
    (
        "failed to delete deliveries for authored server events",
        "DELETE FROM server_event_deliveries WHERE event_id IN (SELECT id FROM server_events WHERE creator_id = $1)",
    ),
    (
        "failed to delete RSVPs for authored server events",
        "DELETE FROM server_event_rsvps WHERE event_id IN (SELECT id FROM server_events WHERE creator_id = $1)",
    ),
    (
        "failed to delete server events created by user",
        "DELETE FROM server_events WHERE creator_id = $1",
    ),
    (
        "failed to delete server event deliveries for user",
        "DELETE FROM server_event_deliveries WHERE user_id = $1",
    ),
    (
        "failed to delete server event RSVPs for user",
        "DELETE FROM server_event_rsvps WHERE user_id = $1",
    ),
    (
        "failed to delete stream notification decisions for user",
        "DELETE FROM stream_start_deliveries WHERE recipient_id=$1 OR actor_id=$1",
    ),
    (
        "failed to delete reports for user",
        "DELETE FROM reports WHERE reporter_id = $1 OR reported_user_id = $1",
    ),
    (
        "failed to clear resolved_by on reports",
        "UPDATE reports SET resolved_by = NULL WHERE resolved_by = $1",
    ),
    (
        "failed to delete feedback tickets for user",
        "DELETE FROM feedback_tickets WHERE user_id = $1",
    ),
    (
        "failed to delete feedback replies for user",
        "DELETE FROM feedback_replies WHERE user_id = $1",
    ),
    (
        "failed to reassign badges created by user",
        "UPDATE badges SET created_by = $2 WHERE created_by = $1",
    ),
    (
        "failed to reassign badge assignments made by user",
        "UPDATE user_badges SET assigned_by = $2 WHERE assigned_by = $1",
    ),
    (
        "failed to delete DM read states for user",
        "DELETE FROM dm_reads WHERE user_id = $1",
    ),
    (
        "failed to delete notifications for user",
        "DELETE FROM notifications WHERE user_id = $1 OR actor_id = $1",
    ),
    (
        "failed to delete private media labels",
        "DELETE FROM private_media_labels WHERE user_id = $1",
    ),
    (
        "failed to delete spam decisions for user",
        "DELETE FROM spam_inbox WHERE user_id = $1",
    ),
    (
        "failed to delete saved messages for user",
        "DELETE FROM saved_messages WHERE user_id = $1",
    ),
    (
        "failed to delete user notes for user",
        "DELETE FROM user_notes WHERE owner_user_id = $1 OR target_user_id = $1",
    ),
    (
        "failed to clear created_by on server emojis",
        "UPDATE server_emojis SET created_by = NULL WHERE created_by = $1",
    ),
    (
        "failed to clear created_by on server stickers",
        "UPDATE server_stickers SET created_by = NULL WHERE created_by = $1",
    ),
    (
        "failed to delete entrance selections for user",
        "DELETE FROM user_entrance_selection WHERE user_id = $1",
    ),
    (
        "failed to delete entrance mutes for user",
        "DELETE FROM server_entrance_mutes WHERE user_id = $1",
    ),
    (
        "failed to delete entrance sounds for user",
        "DELETE FROM user_entrance_sounds WHERE user_id = $1",
    ),
    (
        "failed to delete equipped cosmetics for user",
        "DELETE FROM user_equipped WHERE user_id = $1",
    ),
    (
        "failed to delete cosmetic plain servers for user",
        "DELETE FROM user_cosmetic_plain_servers WHERE user_id = $1",
    ),
    (
        "failed to delete cosmetic grants for user",
        "DELETE FROM user_cosmetics WHERE user_id = $1",
    ),
    (
        "failed to clear granted_by on cosmetic grants",
        "UPDATE user_cosmetics SET granted_by = NULL WHERE granted_by = $1",
    ),
    (
        "failed to clear created_by on cosmetic items",
        "UPDATE cosmetic_items SET created_by = NULL WHERE created_by = $1",
    ),
];

/// Runs one statement of the list (binding the admin only where used).
async fn exec(
    conn: &mut PgConnection,
    sql: &'static str,
    user: &str,
    admin: &str,
) -> sqlx::Result<u64> {
    let mut q = sqlx::query(sql).bind(user);
    if sql.contains("$2") {
        q = q.bind(admin);
    }
    Ok(q.execute(conn).await?.rows_affected())
}

/// hardDeleteUserStmts inside the caller's transaction: Err is the error
/// text below "failed to delete user: ", with its sentinel.
async fn hard_delete_stmts(
    conn: &mut PgConnection,
    user: &str,
    admin: &str,
) -> Result<(), (Sentinel, String)> {
    let plain = |e: String| (Sentinel::Internal, e);
    let retained: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE id=$1 AND deleted_at IS NOT NULL)",
    )
    .bind(user)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| plain(err_text(&e)))?;
    if retained {
        return Err((Sentinel::Forbidden, "forbidden".into()));
    }
    for (what, sql) in BEFORE_SERVERS {
        exec(conn, sql, user, admin)
            .await
            .map_err(|e| plain(format!("{what}: {e}", e = err_text(&e))))?;
    }
    let owned: Vec<String> = sqlx::query_scalar("SELECT id FROM servers WHERE owner_id = $1")
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            plain(format!(
                "failed to list owned servers: failed to query owned servers: {e}",
                e = err_text(&e)
            ))
        })?;
    for server in &owned {
        match delete_cascade(conn, server).await {
            Ok(()) => {}
            Err(CascadeError::NotFound) => {
                return Err((
                    Sentinel::NotFound,
                    format!("failed to delete owned server {server}: not found"),
                ));
            }
            Err(CascadeError::Failed(t)) => {
                return Err(plain(format!(
                    "failed to delete owned server {server}: {t}"
                )));
            }
        }
    }
    for (what, sql) in AFTER_SERVERS {
        exec(conn, sql, user, admin)
            .await
            .map_err(|e| plain(format!("{what}: {e}", e = err_text(&e))))?;
    }
    for sql in [
        "DELETE FROM sessions WHERE user_id=$1",
        "DELETE FROM auth_sessions WHERE user_id=$1",
    ] {
        exec(conn, sql, user, admin)
            .await
            .map_err(|e| plain(err_text(&e)))?;
    }
    let n = exec(conn, "DELETE FROM users WHERE id = $1", user, admin)
        .await
        .map_err(|e| plain(format!("failed to hard delete user: {e}", e = err_text(&e))))?;
    if n == 0 {
        return Err((Sentinel::NotFound, "not found".into()));
    }
    Ok(())
}

/// DELETE /api/admin/users/{id}.
pub fn hard_delete_user(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let (admin, target_id) = match head(&ctx) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        let reason = reason(&mut ctx).await;
        let result = async {
            if admin == target_id {
                return Err(GoError::new(Sentinel::BadRequest, "cannot delete yourself"));
            }
            let target = target(&app, &target_id).await?;
            if target.is_platform_admin {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "cannot delete a platform admin",
                ));
            }
            if !reason.is_empty()
                && let (Some(to), Some(sender)) =
                    (target.email.as_deref(), app.email.sender.as_ref())
                && let Err(e) = sender.send_account_delete(to, &reason).await
            {
                // adminUserLogger.Error(…, "err", pkg.ErrText(emailErr)).
                crate::logx::Rec::error(
                    "service.admin_user",
                    "failed to send delete notification email",
                )
                .str("target_id", &target_id)
                .err("err", &e.text())
                .log();
            }
            // voiceKit.DisconnectUser: voice is not ported (no rooms to leave).
            publish::disconnect_user(&target_id);
            let mut conn = app
                .admin
                .pool
                .acquire()
                .await
                .map_err(|e| internal("failed to delete user", e))?;
            let urls = match owned_file_urls(&mut conn, &target_id).await {
                Ok(u) => u,
                Err(e) => {
                    crate::logx::Rec::warn(
                        "service.admin_user",
                        "failed to collect owned-server files before user delete; files will leak",
                    )
                    .str("target_id", &target_id)
                    .err("err", &crate::logx::err_text(&e))
                    .log();
                    Vec::new()
                }
            };
            let mut tx = conn.begin().await.map_err(|e| {
                internal(
                    "failed to delete user",
                    format!("failed to begin transaction: {e}", e = err_text(&e)),
                )
            })?;
            if let Err((sentinel, text)) = hard_delete_stmts(&mut tx, &target_id, &admin).await {
                return Err(GoError::chain(
                    sentinel,
                    format!("failed to delete user: {text}"),
                ));
            }
            tx.commit().await.map_err(|e| {
                internal(
                    "failed to delete user",
                    format!("failed to commit transaction: {e}", e = err_text(&e)),
                )
            })?;
            crate::uploads::remove_files_by_url(&app.admin.upload_dir, &urls).await;
            crate::permcache::invalidate_user(&target_id);
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"user deleted\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/admin/servers/{serverId}.
pub fn admin_delete_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(admin) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let server_id = ctx.path_value("serverId");
        if server_id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "server id is required");
        }
        let reason = reason(&mut ctx).await;
        let result = async {
            let mut conn = app
                .admin
                .pool
                .acquire()
                .await
                .map_err(|e| internal("server not found", e))?;
            let server = crate::servers::repo::server_by_id(&mut conn, &server_id)
                .await
                .map_err(|e| {
                    internal(
                        "server not found",
                        format!("failed to get server: {e}", e = err_text(&e)),
                    )
                })?
                .ok_or_else(|| GoError::chain(Sentinel::NotFound, "server not found: not found"))?;
            let urls = match server_file_urls(&mut conn, &server_id).await {
                Ok(u) => u,
                Err(e) => {
                    crate::logx::Rec::error(
                        "service.admin_server",
                        "failed to fetch file urls before server delete",
                    )
                    .str("server_id", &server_id)
                    .err("err", &crate::logx::err_text(&e))
                    .log();
                    Vec::new()
                }
            };
            let mut tx = conn.begin().await.map_err(|e| {
                internal(
                    "failed to delete server",
                    format!("failed to begin transaction: {e}", e = err_text(&e)),
                )
            })?;
            match delete_cascade(&mut tx, &server_id).await {
                Ok(()) => {}
                Err(CascadeError::NotFound) => {
                    return Err(GoError::chain(
                        Sentinel::NotFound,
                        "failed to delete server: failed to delete server: not found",
                    ));
                }
                Err(CascadeError::Failed(t)) => {
                    return Err(internal(
                        "failed to delete server",
                        format!("failed to delete server: failed to delete server: {t}"),
                    ));
                }
            }
            tx.commit().await.map_err(|e| {
                internal(
                    "failed to delete server",
                    format!("failed to commit transaction: {e}", e = err_text(&e)),
                )
            })?;
            let data = Obj::new().str("id", &server_id).finish();
            publish::to_server(
                &server_id,
                Frame {
                    op: "server_delete",
                    data: &data,
                    ..Default::default()
                },
            );
            crate::uploads::remove_files_by_url(&app.admin.upload_dir, &urls).await;
            if !reason.is_empty()
                && let Some(sender) = app.email.sender.as_ref()
                && let Ok(Some(owner)) =
                    crate::auth::repo::user_by_id(&mut conn, &server.owner_id).await
                && let Some(to) = owner.email.as_deref()
                && let Err(e) = sender.send_server_delete(to, &server.name, &reason).await
            {
                // adminServerLogger.Error(…, "err", pkg.ErrText(emailErr)).
                crate::logx::Rec::error(
                    "service.admin_server",
                    "failed to send server delete notification",
                )
                .str("owner_id", &server.owner_id)
                .err("err", &e.text())
                .log();
            }
            crate::logx::Rec::info("service.admin_server", "admin deleted server")
                .str("admin_id", &admin)
                .str("server_id", &server_id)
                .str("server_name", &server.name)
                .log();
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"server deleted\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}
