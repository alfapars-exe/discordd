//! channelPermService's override CRUD (services/channel_permission_service.go):
//! list, set and delete one role's allow/deny bits on a channel, with the
//! scope, hierarchy (N-03) and channel-scoped escalation checks.
use crate::logx::err_text;

use super::repo::{self, Channel, Role};
use super::{Servers, ServersResult, internal, perm};
use crate::goresp::{GoError, Obj, Sentinel};
use sqlx::{PgConnection, Row};

fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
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
        Err(e) => {
            return Err(fail(format!(
                "failed to get channel: {e}",
                e = err_text(&e)
            )));
        }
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
        Err(e) => {
            return Err(fail(format!(
                "failed to get role: read role: {e}",
                e = err_text(&e)
            )));
        }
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
        .map_err(|e| fail(format!("failed to get actor roles: {e}", e = err_text(&e))))?;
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

/// permissionChannel: the server and the channel whose overrides govern
/// `channel_id` (a thread takes its parent text channel's).
async fn policy_channel(
    conn: &mut PgConnection,
    channel_id: &str,
) -> Result<(String, String), String> {
    let channel = repo::channel_by_id(conn, channel_id)
        .await
        .map_err(|e| err_text(&e))?
        .ok_or_else(|| "not found".to_string())?;
    if channel.kind != "thread" {
        return Ok((channel.server_id, channel.id));
    }
    let parent_id = channel
        .parent_channel_id
        .clone()
        .filter(|p| !p.is_empty())
        .ok_or_else(|| format!("thread channel {channel_id} has no parent"))?;
    let parent = repo::channel_by_id(conn, &parent_id)
        .await
        .map_err(|e| err_text(&e))?
        .ok_or_else(|| "failed to get parent channel: not found".to_string())?;
    if parent.kind != "text" || parent.server_id != channel.server_id {
        return Err(format!("thread channel {channel_id} has invalid parent"));
    }
    Ok((channel.server_id, parent.id))
}

/// channelPermService.ResolveChannelPermissions (uncached): a thread takes
/// its parent text channel's overrides.
pub async fn resolve_channel(
    conn: &mut PgConnection,
    user: &str,
    channel_id: &str,
) -> Result<i64, String> {
    resolve_channel_policy(conn, user, channel_id)
        .await
        .map(|(p, _)| p)
}

/// channelPermService.resolveUserPermissions: the bits and the channel whose
/// overrides decided them (the parent for a thread), which the permission
/// cache keeps for invalidation.
pub async fn resolve_channel_policy(
    conn: &mut PgConnection,
    user: &str,
    channel_id: &str,
) -> Result<(i64, String), String> {
    let (server_id, policy) = policy_channel(conn, channel_id).await?;
    let roles = repo::member_roles(conn, user, &server_id)
        .await
        .map_err(|e| format!("failed to get user roles: {e}", e = err_text(&e)))?;
    let base = roles.iter().fold(0, |acc, r| acc | r.permissions);
    if perm::has(base, perm::ADMIN) {
        return Ok((perm::ALL, policy));
    }
    let ids: Vec<String> = roles.into_iter().map(|r| r.id).collect();
    if ids.is_empty() {
        return Ok((base, policy));
    }
    let rows = sqlx::query(
        "SELECT allow, deny FROM channel_permissions WHERE channel_id = $1 AND role_id = ANY($2)",
    )
    .bind(&policy)
    .bind(&ids)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| {
        format!(
            "failed to get channel overrides for roles: {e}",
            e = err_text(&e)
        )
    })?;
    if rows.is_empty() {
        return Ok((base, policy));
    }
    let (mut allow, mut deny) = (0i64, 0i64);
    for row in &rows {
        allow |= row.try_get::<i64, _>(0).map_err(|e| err_text(&e))?;
        deny |= row.try_get::<i64, _>(1).map_err(|e| err_text(&e))?;
    }
    Ok((perm::effective_channel(base, allow, deny), policy))
}

/// channelPermService.ResolveChannelPermissionsBulk (uncached): every user
/// in three queries whatever their number (the channel, the users' roles,
/// the channel's overrides filtered per role set in memory). A user with no
/// role in the server resolves to 0; an administrator ignores overrides.
pub async fn resolve_channel_bulk(
    conn: &mut PgConnection,
    channel_id: &str,
    users: &[String],
) -> Result<std::collections::HashMap<String, i64>, String> {
    if users.is_empty() {
        return Ok(Default::default());
    }
    resolve_channel_bulk_policy(conn, channel_id, users)
        .await
        .map(|(m, _)| m)
}

/// channelPermService.resolveUsersPermissions: the bulk resolution plus the
/// policy channel, for the permission cache. `users` must not be empty.
pub async fn resolve_channel_bulk_policy(
    conn: &mut PgConnection,
    channel_id: &str,
    users: &[String],
) -> Result<(std::collections::HashMap<String, i64>, String), String> {
    use std::collections::HashMap;
    let mut resolved = HashMap::with_capacity(users.len());
    let (server_id, policy) = policy_channel(conn, channel_id).await.map_err(|e| {
        format!(
            "failed to get channel for bulk permission resolution: {e}",
            e = err_text(&e)
        )
    })?;
    let rows = sqlx::query(
        "SELECT ur.user_id, r.id, r.permissions FROM roles r INNER JOIN user_roles ur ON r.id = ur.role_id \
         WHERE ur.server_id = $1 AND ur.user_id = ANY($2) ORDER BY r.position DESC",
    )
    .bind(&server_id)
    .bind(users)
    .fetch_all(&mut *conn)
    .await
    .map_err(|e| format!("failed to get roles for users: {e}", e = err_text(&e)))?;
    let mut roles: HashMap<String, Vec<(String, i64)>> = HashMap::new();
    for row in &rows {
        let user: String = row.try_get(0).map_err(|e| err_text(&e))?;
        let role: String = row.try_get(1).map_err(|e| err_text(&e))?;
        let bits: i64 = row.try_get(2).map_err(|e| err_text(&e))?;
        roles.entry(user).or_default().push((role, bits));
    }
    let rows =
        sqlx::query("SELECT role_id, allow, deny FROM channel_permissions WHERE channel_id = $1")
            .bind(&policy)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| {
                format!(
                    "failed to get channel overrides for bulk resolution: failed to get channel permissions: {e}",
                    e = err_text(&e)
                )
            })?;
    let mut by_role: HashMap<String, (i64, i64)> = HashMap::new();
    for row in &rows {
        let role: String = row.try_get(0).map_err(|e| err_text(&e))?;
        let entry = by_role.entry(role).or_default();
        entry.0 |= row.try_get::<i64, _>(1).map_err(|e| err_text(&e))?;
        entry.1 |= row.try_get::<i64, _>(2).map_err(|e| err_text(&e))?;
    }
    for user in users {
        let held = roles.get(user).map(Vec::as_slice).unwrap_or(&[]);
        resolved.insert(user.clone(), bulk_effective(held, &by_role));
    }
    Ok((resolved, policy))
}

/// One user's effective bits from their (role id, permissions) pairs and the
/// channel's per-role override bits.
fn bulk_effective(
    roles: &[(String, i64)],
    overrides: &std::collections::HashMap<String, (i64, i64)>,
) -> i64 {
    let base = roles.iter().fold(0, |acc, (_, p)| acc | p);
    let (mut allow, mut deny) = (0i64, 0i64);
    if !perm::has(base, perm::ADMIN) {
        for (role, _) in roles {
            if let Some((a, d)) = overrides.get(role) {
                allow |= a;
                deny |= d;
            }
        }
    }
    perm::effective_channel(base, allow, deny)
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
        .map_err(|e| fail(format!("failed to get channel overrides: failed to get channel permissions: {e}", e = err_text(&e))))?;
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
            .map_err(|e| {
                fail(format!(
                    "failed to get channel overrides: failed to get channel permissions: {e}",
                    e = err_text(&e)
                ))
            })?;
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
            return Err(fail(format!(
                "invalid override request: {e}",
                e = err_text(&e)
            )));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let (_, role) = scope(&mut conn, server, channel, role_id).await?;
        let Some(role) = role else {
            return Err(GoError::new(Sentinel::BadRequest, "role id is required"));
        };
        check_hierarchy(&mut conn, actor, server, &role).await?;
        let actor_perms = resolve_channel(&mut conn, actor, channel).await.map_err(|e| {
            fail(format!(
                "failed to resolve actor channel permissions: failed to get channel for permission resolution: {e}", e = err_text(&e)))
        })?;
        if !perm::has(actor_perms, perm::ADMIN) && (allow | deny) & !actor_perms != 0 {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "cannot grant permissions you do not have",
            ));
        }
        if allow == 0 && deny == 0 {
            delete_row(&mut conn, channel, role_id).await.map_err(|e| {
                fail(format!(
                    "failed to reset channel override: failed to delete channel permission: {e}",
                    e = err_text(&e)
                ))
            })?;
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
        .map_err(|e| fail(format!("failed to set channel override: failed to set channel permission: {e}", e = err_text(&e))))?;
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
            Err(e) => {
                return Err(fail(format!(
                    "failed to delete channel override: failed to delete channel permission: {e}",
                    e = err_text(&e)
                )));
            }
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

    // resolveUsersPermissions' per-user step: the union of the user's role
    // bits, the union of the overrides of those roles only, admin ignoring
    // overrides, no roles resolving to 0.
    #[test]
    fn bulk_effective_matches_the_single_user_rule() {
        use std::collections::HashMap;
        let (view, read, send) = (perm::VIEW_CHANNEL, 1i64 << 11, 1i64 << 5);
        let overrides: HashMap<String, (i64, i64)> = [
            ("every".to_string(), (0, view | read)),
            ("mod".to_string(), (view | read, 0)),
            ("other".to_string(), (send, 0)),
        ]
        .into();
        let role = |id: &str, bits: i64| (id.to_string(), bits);
        assert_eq!(bulk_effective(&[], &overrides), 0);
        let everyone = [role("every", view | read | send)];
        assert_eq!(bulk_effective(&everyone, &overrides), send);
        let moderator = [role("every", view | read | send), role("mod", 0)];
        assert_eq!(bulk_effective(&moderator, &overrides), view | read | send);
        let admin = [role("every", view), role("adm", perm::ADMIN)];
        assert_eq!(bulk_effective(&admin, &overrides), perm::ALL);
        let plain = [role("none", read)];
        assert_eq!(bulk_effective(&plain, &overrides), read);
        for roles in [&everyone[..], &moderator[..], &plain[..]] {
            let base = roles.iter().fold(0, |a, (_, p)| a | p);
            let (allow, deny) = roles
                .iter()
                .filter_map(|(r, _)| overrides.get(r))
                .fold((0, 0), |(a, d), (x, y)| (a | x, d | y));
            assert_eq!(
                bulk_effective(roles, &overrides),
                perm::effective_channel(base, allow, deny)
            );
        }
    }
}
