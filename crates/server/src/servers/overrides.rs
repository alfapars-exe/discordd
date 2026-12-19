//! channelPermService's override CRUD (services/channel_permission_service.go):
//! list, set and delete one role's allow/deny bits on a channel, with the
//! scope, hierarchy (N-03) and channel-scoped escalation checks.

use super::repo::{self, Channel, Role};
use super::{Servers, ServersResult, internal, perm};
use crate::goresp::{GoError, Obj, Sentinel};
use sqlx::{PgConnection, Row};

fn fail(text: String) -> GoError {
    eprintln!("ERROR service.channel_permission {text}");
    GoError::bare(Sentinel::Internal)
}

/// models.ChannelOverridablePerms: send, read and manage messages, connect,
/// speak, stream, view, move, mute and deafen members.
pub fn overridable() -> i64 {
    [
        "PermSendMessages",
        "PermReadMessages",
        "PermManageMessages",
        "PermConnectVoice",
        "PermSpeak",
        "PermStream",
        "PermViewChannel",
        "PermMoveMembers",
        "PermMuteMembers",
        "PermDeafenMembers",
    ]
    .iter()
    .map(|n| perm::bit(n).expect("permission name"))
    .fold(0, |a, b| a | b)
}

/// SetOverrideRequest.Validate.
pub fn validate(allow: i64, deny: i64) -> Result<(), String> {
    let ok = overridable();
    if allow & deny != 0 {
        return Err("allow and deny cannot have overlapping permission bits".into());
    }
    if allow & !ok != 0 {
        return Err("allow contains non-overridable permission bits".into());
    }
    if deny & !ok != 0 {
        return Err("deny contains non-overridable permission bits".into());
    }
    Ok(())
}

fn override_json(channel: &str, role: &str, allow: i64, deny: i64) -> String {
    Obj::new()
        .str("channel_id", channel)
        .str("role_id", role)
        .raw("allow", &allow.to_string())
        .raw("deny", &deny.to_string())
        .finish()
}

/// validateOverrideScope: the channel, then the role, each in this server.
async fn scope(
    conn: &mut PgConnection,
    server: &str,
    channel: &str,
    role: &str,
) -> ServersResult<(Channel, Option<Role>)> {
    let ch = match repo::channel_by_id(conn, channel).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to get channel: not found",
            ));
        }
        Err(e) => return Err(fail(format!("failed to get channel: {e}"))),
    };
    if ch.server_id != server {
        return Err(GoError::new(Sentinel::NotFound, "channel not found"));
    }
    if role.is_empty() {
        return Ok((ch, None));
    }
    let r = match repo::role_by_id(conn, role).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to get role: not found",
            ));
        }
        Err(e) => return Err(fail(format!("failed to get role: read role: {e}"))),
    };
    if r.server_id != server {
        return Err(GoError::new(Sentinel::NotFound, "role not found"));
    }
    Ok((ch, Some(r)))
}

/// checkChannelOverrideHierarchy: strictly below the actor's highest role,
/// ADMIN or not.
async fn check_hierarchy(
    conn: &mut PgConnection,
    actor: &str,
    server: &str,
    role: &Role,
) -> ServersResult<()> {
    let roles = repo::member_roles(conn, actor, server)
        .await
        .map_err(|e| fail(format!("failed to get actor roles: {e}")))?;
    let highest = if roles.iter().any(|r| r.is_owner) {
        i64::from(i32::MAX)
    } else {
        roles.iter().map(|r| r.position).fold(0, i64::max)
    };
    if role.position >= highest {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "cannot modify a role with equal or higher position",
        ));
    }
    Ok(())
}

/// channelPermService.ResolveChannelPermissions (uncached): a thread takes
/// its parent text channel's overrides.
pub async fn resolve_channel(
    conn: &mut PgConnection,
    user: &str,
    channel_id: &str,
) -> Result<i64, String> {
    let channel = repo::channel_by_id(conn, channel_id)
        .await
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "not found".to_string())?;
    let policy = if channel.kind == "thread" {
        let parent_id = channel
            .parent_channel_id
            .clone()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| format!("thread channel {channel_id} has no parent"))?;
        let parent = repo::channel_by_id(conn, &parent_id)
            .await
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "failed to get parent channel: not found".to_string())?;
        if parent.kind != "text" || parent.server_id != channel.server_id {
            return Err(format!("thread channel {channel_id} has invalid parent"));
        }
        parent.id
    } else {
        channel.id.clone()
    };
    let roles = repo::member_roles(conn, user, &channel.server_id)
        .await
        .map_err(|e| format!("failed to get user roles: {e}"))?;
    let base = roles.iter().fold(0, |acc, r| acc | r.permissions);
    if perm::has(base, perm::ADMIN) {
        return Ok(perm::ALL);
    }
    let ids: Vec<String> = roles.into_iter().map(|r| r.id).collect();
    if ids.is_empty() {
        return Ok(base);
    }
    let rows = sqlx::query(
        "SELECT allow, deny FROM channel_permissions WHERE channel_id = $1 AND role_id = ANY($2)",
    )
    .bind(&policy)
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| format!("failed to get channel overrides for roles: {e}"))?;
    if rows.is_empty() {
        return Ok(base);
    }
    let (mut allow, mut deny) = (0i64, 0i64);
    for row in &rows {
        allow |= row.try_get::<i64, _>(0).map_err(|e| e.to_string())?;
        deny |= row.try_get::<i64, _>(1).map_err(|e| e.to_string())?;
    }
    Ok(perm::effective_channel(base, allow, deny))
}

async fn delete_row(conn: &mut PgConnection, channel: &str, role: &str) -> sqlx::Result<bool> {
    let done =
        sqlx::query("DELETE FROM channel_permissions WHERE channel_id = $1 AND role_id = $2")
            .bind(channel)
            .bind(role)
            .execute(conn)
            .await?;
    Ok(done.rows_affected() > 0)
}

impl Servers {
    fn override_deleted(&self, server: &str, channel: &str, role: &str) {
        self.hub.to_server(server, "channel_permission_delete", || {
            Obj::new()
                .str("channel_id", channel)
                .str("role_id", role)
                .finish()
        });
        self.hub.channel_permissions_changed(channel);
    }

    /// channelPermService.GetOverrides: `[]`, never null.
    pub async fn overrides(&self, server: &str, channel: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        scope(&mut conn, server, channel, "").await?;
        let rows = sqlx::query(
            "SELECT channel_id, role_id, allow, deny FROM channel_permissions WHERE channel_id = $1",
        )
        .bind(channel)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to get channel overrides: {e}")))?;
        let items = rows
            .iter()
            .map(|r| -> sqlx::Result<String> {
                Ok(override_json(
                    r.try_get(0)?,
                    r.try_get(1)?,
                    r.try_get(2)?,
                    r.try_get(3)?,
                ))
            })
            .collect::<sqlx::Result<Vec<String>>>()
            .map_err(|e| fail(format!("failed to get channel overrides: {e}")))?;
        Ok(format!("[{}]", items.join(",")))
    }

    /// channelPermService.SetOverride: allow=0, deny=0 deletes.
    pub async fn set_override(
        &self,
        server: &str,
        channel: &str,
        role_id: &str,
        actor: &str,
        allow: i64,
        deny: i64,
    ) -> ServersResult<()> {
        if let Err(e) = validate(allow, deny) {
            return Err(fail(format!("invalid override request: {e}")));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let (_, role) = scope(&mut conn, server, channel, role_id).await?;
        let Some(role) = role else {
            return Err(GoError::new(Sentinel::BadRequest, "role id is required"));
        };
        check_hierarchy(&mut conn, actor, server, &role).await?;
        let actor_perms = resolve_channel(&mut conn, actor, channel).await.map_err(|e| {
            fail(format!(
                "failed to resolve actor channel permissions: failed to get channel for permission resolution: {e}"
            ))
        })?;
        if !perm::has(actor_perms, perm::ADMIN) && (allow | deny) & !actor_perms != 0 {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "cannot grant permissions you do not have",
            ));
        }
        if allow == 0 && deny == 0 {
            delete_row(&mut conn, channel, role_id)
                .await
                .map_err(|e| fail(format!("failed to reset channel override: {e}")))?;
            self.override_deleted(server, channel, role_id);
            return Ok(());
        }
        sqlx::query(
            "INSERT INTO channel_permissions (channel_id, role_id, allow, deny) VALUES ($1, $2, $3, $4) \
             ON CONFLICT (channel_id, role_id) DO UPDATE SET allow = excluded.allow, deny = excluded.deny",
        )
        .bind(channel)
        .bind(role_id)
        .bind(allow)
        .bind(deny)
        .execute(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to set channel override: {e}")))?;
        let json = override_json(channel, role_id, allow, deny);
        self.hub
            .to_server(server, "channel_permission_update", || json.clone());
        self.hub.channel_permissions_changed(channel);
        Ok(())
    }

    /// channelPermService.DeleteOverride: no escalation check, a missing row
    /// is a 404.
    pub async fn delete_override(
        &self,
        server: &str,
        channel: &str,
        role_id: &str,
        actor: &str,
    ) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let (_, role) = scope(&mut conn, server, channel, role_id).await?;
        let Some(role) = role else {
            return Err(GoError::new(Sentinel::BadRequest, "role id is required"));
        };
        check_hierarchy(&mut conn, actor, server, &role).await?;
        match delete_row(&mut conn, channel, role_id).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to delete channel override: not found: channel permission override",
                ));
            }
            Err(e) => return Err(fail(format!("failed to delete channel override: {e}"))),
        }
        self.override_deleted(server, channel, role_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overridable_bits_match_go() {
        assert_eq!(overridable() & perm::ADMIN, 0);
        assert_eq!(overridable().count_ones(), 10);
    }
}
