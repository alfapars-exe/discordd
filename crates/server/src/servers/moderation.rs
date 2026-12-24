//! memberService's moderation (services/member_moderation.go): kick, ban,
//! unban, the ban list and timeouts, with the hierarchy check they share,
//! the audit metadata builder and the post-removal seams.
use crate::logx::err_text;

use super::repo::{self, Role};
use super::{Servers, ServersResult, internal, json_array};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::rfc3339_nano;
use crate::social::go_quote;
use sqlx::{Connection, PgConnection, Row};

fn fail(text: String) -> GoError {
    super::members::fail(text)
}

fn highest_position(roles: &[Role]) -> i64 {
    if roles.iter().any(|r| r.is_owner) {
        return i64::from(i32::MAX);
    }
    roles.iter().map(|r| r.position).fold(0, i64::max)
}

/// time.Now().UTC() in whole seconds and the nanoseconds past them.
pub fn now_unix() -> (i64, u32) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs() as i64, d.subsec_nanos())
}

/// The "2006-01-02 15:04:05" form the ban and timeout repositories bind.
pub(super) fn sql_seconds(secs: i64) -> String {
    rfc3339_nano(secs * 1_000_000)
        .trim_end_matches('Z')
        .replacen('T', " ", 1)
}

/// buildModerationMetadata: the reason escaped by hand and then by %q, the
/// expiry in RFC3339 (whole seconds).
pub fn moderation_metadata(reason: &str, expires_secs: Option<i64>) -> String {
    let mut parts = Vec::new();
    if !reason.is_empty() {
        let escaped = reason.replace('\\', "\\\\").replace('"', "\\\"");
        parts.push(format!("\"reason\":{}", go_quote(&escaped)));
    }
    if let Some(secs) = expires_secs {
        parts.push(format!(
            "\"expires_at\":{}",
            go_quote(&rfc3339_nano(secs * 1_000_000))
        ));
    }
    if parts.is_empty() {
        return "{}".into();
    }
    format!("{{{}}}", parts.join(","))
}

/// memberService.checkHierarchy: no membership check on either side.
async fn check_hierarchy(
    db: &mut PgConnection,
    server: &str,
    actor: &str,
    target: &str,
) -> ServersResult<()> {
    let target_roles = repo::member_roles(db, target, server)
        .await
        .map_err(|e| fail(format!("failed to get target roles: {e}", e = err_text(&e))))?;
    if target_roles.iter().any(|r| r.is_owner) {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "the server owner cannot be kicked or banned",
        ));
    }
    let actor_roles = repo::member_roles(db, actor, server)
        .await
        .map_err(|e| fail(format!("failed to get actor roles: {e}", e = err_text(&e))))?;
    if highest_position(&actor_roles) <= highest_position(&target_roles) {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "insufficient role hierarchy",
        ));
    }
    Ok(())
}

/// sqliteServerRepo.RemoveMember: membership, event RSVPs and role
/// assignments in one transaction. Ok(false) when there was no membership.
async fn remove_member(db: &mut PgConnection, server: &str, user: &str) -> sqlx::Result<bool> {
    let mut tx = db.begin().await?;
    let done = sqlx::query("DELETE FROM server_members WHERE server_id = $1 AND user_id = $2")
        .bind(server)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query(
        "DELETE FROM server_event_rsvps WHERE user_id=$1 AND event_id IN \
         (SELECT id FROM server_events WHERE server_id=$2)",
    )
    .bind(user)
    .bind(server)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND server_id = $2")
        .bind(user)
        .bind(server)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// models.Ban as json.Marshal writes it.
fn ban_json(row: &sqlx::postgres::PgRow) -> sqlx::Result<String> {
    // Go scans reason into a string and created_at into a time.Time.
    let reason: Option<String> = row.try_get(3)?;
    let created: Option<i64> = row.try_get(5)?;
    let expires: Option<i64> = row.try_get(6)?;
    let mut o = Obj::new()
        .str("server_id", &row.try_get::<String, _>(0)?)
        .str("user_id", &row.try_get::<String, _>(1)?)
        .str("username", &row.try_get::<String, _>(2)?)
        .str(
            "reason",
            &reason.ok_or_else(|| sqlx::Error::Decode("NULL reason".into()))?,
        )
        .str("banned_by", &row.try_get::<String, _>(4)?)
        .str(
            "created_at",
            &rfc3339_nano(created.ok_or_else(|| sqlx::Error::Decode("NULL created_at".into()))?),
        );
    if let Some(e) = expires {
        o = o.str("expires_at", &rfc3339_nano(e));
    }
    Ok(o.finish())
}

impl Servers {
    fn moderation_audit(
        &self,
        server: &str,
        actor: &str,
        target: &str,
        event: &'static str,
        metadata: String,
    ) {
        self.audit.write(crate::audit::Entry {
            server_id: server.to_string(),
            actor_user_id: Some(actor.to_string()),
            target_user_id: Some(target.to_string()),
            event_type: event,
            metadata,
            ..Default::default()
        });
    }

    /// memberService.removeFromServer: voice, member_leave, server_delete
    /// to the user, then the hub's subscription.
    fn removed_from_server(&self, server: &str, target: &str) {
        self.hub.member_sanctioned(server, target);
        self.hub.to_server(server, "member_leave", || {
            Obj::new()
                .str("server_id", server)
                .str("user_id", target)
                .finish()
        });
        self.hub.to_user(target, "server_delete", || {
            Obj::new().str("id", server).finish()
        });
        self.hub.membership_removed(server, target);
    }

    /// memberService.Kick.
    pub async fn kick(&self, server: &str, actor: &str, target: &str) -> ServersResult<()> {
        if actor == target {
            return Err(GoError::new(Sentinel::BadRequest, "cannot kick yourself"));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        check_hierarchy(&mut conn, server, actor, target).await?;
        match remove_member(&mut conn, server, target).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to kick user: not found",
                ));
            }
            Err(e) => return Err(fail(format!("failed to kick user: {e}", e = err_text(&e)))),
        }
        // invalidateUserPerms: the voice access recheck.
        drop(conn);
        crate::voice::permissions_invalidated(target).await;
        self.removed_from_server(server, target);
        self.moderation_audit(server, actor, target, "member_kick", String::new());
        Ok(())
    }

    /// memberService.Ban: the ban row first, then a best-effort removal.
    pub async fn ban(
        &self,
        server: &str,
        actor: &str,
        target: &str,
        reason: &str,
        expires_secs: Option<i64>,
    ) -> ServersResult<()> {
        if actor == target {
            return Err(GoError::new(Sentinel::BadRequest, "cannot ban yourself"));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        check_hierarchy(&mut conn, server, actor, target).await?;
        let user = match crate::auth::repo::user_by_id(&mut conn, target).await {
            Ok(Some(u)) => u,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get target user: not found",
                ));
            }
            Err(e) => {
                return Err(fail(format!(
                    "failed to get target user: {e}",
                    e = err_text(&e)
                )));
            }
        };
        sqlx::query(
            "INSERT INTO bans (server_id, user_id, username, reason, banned_by, expires_at) \
             VALUES ($1, $2, $3, $4, $5, CAST($6 AS TIMESTAMPTZ)) ON CONFLICT (server_id,user_id) \
             DO UPDATE SET username=excluded.username,reason=excluded.reason,banned_by=excluded.banned_by,\
             expires_at=excluded.expires_at,created_at=excluded.created_at",
        )
        .bind(server)
        .bind(target)
        .bind(&user.username)
        .bind(reason)
        .bind(actor)
        .bind(expires_secs.map(sql_seconds))
        .execute(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to create ban: failed to create ban: {e}", e = err_text(&e))))?;
        match remove_member(&mut conn, server, target).await {
            Ok(true) => {}
            Ok(false) => {
                eprintln!(
                    "ERROR service.member failed to remove member after ban server_id={server} target_id={target} err=not found"
                );
                ban_remove_failed(server, target, "not found");
            }
            Err(e) => {
                eprintln!(
                    "ERROR service.member failed to remove member after ban server_id={server} target_id={target} err={e}"
                );
                ban_remove_failed(server, target, &crate::logx::err_text(&e));
            }
        }
        // invalidateUserPerms: the voice access recheck.
        drop(conn);
        crate::voice::permissions_invalidated(target).await;
        self.removed_from_server(server, target);
        self.moderation_audit(
            server,
            actor,
            target,
            "member_ban",
            moderation_metadata(reason, expires_secs),
        );
        Ok(())
    }

    /// memberService.Unban: no hierarchy check, expired rows included.
    pub async fn unban(&self, server: &str, actor: &str, target: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let done = sqlx::query("DELETE FROM bans WHERE server_id = $1 AND user_id = $2")
            .bind(server)
            .bind(target)
            .execute(&mut *conn)
            .await
            .map_err(|e| fail(format!("failed to delete ban: {e}", e = err_text(&e))))?;
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        self.moderation_audit(server, actor, target, "member_unban", String::new());
        Ok(())
    }

    /// memberService.GetBans: the bans still in effect, newest first.
    pub async fn bans(&self, server: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let rows = sqlx::query(concat!(
            "SELECT server_id, user_id, username, reason, banned_by, ",
            crate::epoch_micros!("created_at"),
            ", ",
            crate::epoch_micros!("expires_at"),
            " FROM bans WHERE server_id = $1 AND (expires_at IS NULL OR expires_at > CURRENT_TIMESTAMP) \
             ORDER BY created_at DESC"
        ))
        .bind(server)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to get bans by server: {e}", e = err_text(&e))))?;
        let items = rows
            .iter()
            .map(ban_json)
            .collect::<sqlx::Result<Vec<String>>>()
            .map_err(|e| fail(format!("scan ban: {e}", e = err_text(&e))))?;
        Ok(json_array(items))
    }

    /// memberService.Timeout: an upsert that extends an existing timeout.
    pub async fn timeout(
        &self,
        server: &str,
        actor: &str,
        target: &str,
        expires_secs: i64,
        reason: &str,
    ) -> ServersResult<()> {
        if actor == target {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "cannot timeout yourself",
            ));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        check_hierarchy(&mut conn, server, actor, target).await?;
        sqlx::query(
            "INSERT INTO member_timeouts (server_id, user_id, expires_at, applied_by, reason) \
             VALUES ($1, $2, CAST($3 AS TIMESTAMPTZ), $4, $5) ON CONFLICT (server_id,user_id) DO UPDATE SET \
             expires_at=excluded.expires_at,applied_by=excluded.applied_by,reason=excluded.reason,\
             created_at=excluded.created_at",
        )
        .bind(server)
        .bind(target)
        .bind(sql_seconds(expires_secs))
        .bind(actor)
        .bind(reason)
        .execute(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to apply timeout: upsert member_timeout: {e}", e = err_text(&e))))?;
        self.hub.member_sanctioned(server, target);
        self.hub.to_server(server, "member_timeout", || {
            Obj::new()
                .str("server_id", server)
                .str("user_id", target)
                .str("expires_at", &rfc3339_nano(expires_secs * 1_000_000))
                .str("reason", reason)
                .finish()
        });
        self.moderation_audit(
            server,
            actor,
            target,
            "member_timeout",
            moderation_metadata(reason, Some(expires_secs)),
        );
        Ok(())
    }

    /// memberService.RemoveTimeout: the same gates as Timeout; lifting an
    /// absent timeout is a no-op.
    pub async fn remove_timeout(
        &self,
        server: &str,
        actor: &str,
        target: &str,
    ) -> ServersResult<()> {
        if actor == target {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "cannot remove your own timeout",
            ));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        check_hierarchy(&mut conn, server, actor, target).await?;
        sqlx::query("DELETE FROM member_timeouts WHERE server_id = $1 AND user_id = $2")
            .bind(server)
            .bind(target)
            .execute(&mut *conn)
            .await
            .map_err(|e| fail(format!("delete member_timeout: {e}", e = err_text(&e))))?;
        self.hub.to_server(server, "member_timeout_remove", || {
            Obj::new()
                .str("server_id", server)
                .str("user_id", target)
                .finish()
        });
        self.moderation_audit(
            server,
            actor,
            target,
            "member_timeout_remove",
            String::new(),
        );
        Ok(())
    }
}

/// memberLogger.Error("failed to remove member after ban", …).
fn ban_remove_failed(server: &str, target: &str, err: &str) {
    crate::logx::Rec::error("service.member", "failed to remove member after ban")
        .str("server_id", server)
        .str("target_id", target)
        .err("err", err)
        .forward();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_escapes_like_go() {
        assert_eq!(moderation_metadata("", None), "{}");
        assert_eq!(
            moderation_metadata(r#"a"b\c"#, Some(0)),
            r#"{"reason":"a\\\"b\\\\c","expires_at":"1970-01-01T00:00:00Z"}"#
        );
        assert_eq!(sql_seconds(86_400 + 61), "1970-01-02 00:01:01");
    }
}
