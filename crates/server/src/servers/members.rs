//! memberService's reads (services/member_service.go): the member view
//! (models.MemberWithRoles), the roster and one member, plus the
//! server-scoped profile audience checks (services/profile_privacy.go
//! CanViewInServer and CanViewInServerMany) that decide which profile-card
//! fields a viewer may see.
use crate::logx::err_text;

use super::repo::{self, Role};
use super::{Servers, ServersResult, internal};
use crate::auth::user::User;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::{ZERO_TIME, rfc3339_nano};
use crate::users::prefs;
use sqlx::{PgConnection, Row};
use std::collections::{HashMap, HashSet};

/// sqliteServerRepo.ListSmallSharedServerUserIDs' limit.
const SMALL_SERVER_MAX: i64 = 200;

/// models.MemberWithRoles.
#[derive(Debug, Clone, Default)]
pub struct Member {
    pub id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub nickname: Option<String>,
    pub status: String,
    pub custom_status: Option<String>,
    /// None is Go's zero time.
    pub created_at: Option<i64>,
    pub roles: Vec<Role>,
    pub timeout_expires_at: Option<i64>,
    pub last_seen_at: Option<i64>,
    pub avatar_animated_url: Option<String>,
    pub banner_url: Option<String>,
    pub banner_animated_url: Option<String>,
    pub bio: Option<String>,
    pub pronouns: Option<String>,
    pub accent_color: Option<String>,
    pub profile_fields_redacted: bool,
}

impl Member {
    /// models.ToMemberWithRoles: invisible mode hides the offline-transition
    /// time.
    pub fn from_user(u: &User, roles: Vec<Role>) -> Member {
        Member {
            id: u.id.clone(),
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            avatar_url: u.avatar_url.clone(),
            status: u.status.clone(),
            custom_status: u.custom_status.clone(),
            created_at: u.created_at,
            roles,
            last_seen_at: u.last_seen_at.filter(|_| u.pref_status != "offline"),
            avatar_animated_url: u.avatar_animated_url.clone(),
            banner_url: u.banner_url.clone(),
            banner_animated_url: u.banner_animated_url.clone(),
            bio: u.bio.clone(),
            pronouns: u.pronouns.clone(),
            accent_color: u.accent_color.clone(),
            ..Default::default()
        }
    }

    /// MemberWithRoles.RedactProfileFields.
    pub fn redact(&mut self) {
        self.avatar_animated_url = None;
        self.banner_url = None;
        self.banner_animated_url = None;
        self.bio = None;
        self.pronouns = None;
        self.accent_color = None;
        self.profile_fields_redacted = true;
    }

    pub fn to_json(&self) -> String {
        let effective = self.roles.iter().fold(0, |acc, r| acc | r.permissions);
        let roles: Vec<String> = self.roles.iter().map(Role::to_json).collect();
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("username", &self.username)
            .opt_str("display_name", self.display_name.as_deref())
            .opt_str("avatar_url", self.avatar_url.as_deref());
        if let Some(n) = &self.nickname {
            o = o.str("nickname", n);
        }
        o = o
            .str("status", &self.status)
            .opt_str("custom_status", self.custom_status.as_deref())
            .str(
                "created_at",
                &self
                    .created_at
                    .map_or_else(|| ZERO_TIME.into(), rfc3339_nano),
            )
            .raw("roles", &format!("[{}]", roles.join(",")))
            .raw("effective_permissions", &effective.to_string());
        if let Some(t) = self.timeout_expires_at {
            o = o.str("timeout_expires_at", &rfc3339_nano(t));
        }
        if let Some(t) = self.last_seen_at {
            o = o.str("last_seen_at", &rfc3339_nano(t));
        }
        o = o
            .opt_str("avatar_animated_url", self.avatar_animated_url.as_deref())
            .opt_str("banner_url", self.banner_url.as_deref())
            .opt_str("banner_animated_url", self.banner_animated_url.as_deref())
            .opt_str("bio", self.bio.as_deref())
            .opt_str("pronouns", self.pronouns.as_deref())
            .opt_str("accent_color", self.accent_color.as_deref());
        if self.profile_fields_redacted {
            o = o.bool("profile_fields_redacted", true);
        }
        o.finish()
    }
}

/// A 5xx whose wrapped text Go logs and the client never sees.
pub(super) fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

// ---------------------------------------------------------------- repository

/// sqliteUserRepo.ListServerMemberProfiles, ORDER BY username.
async fn member_profiles(db: &mut PgConnection, server: &str) -> sqlx::Result<Vec<Member>> {
    let rows = sqlx::query(concat!(
        "SELECT u.id, u.username, u.display_name, u.avatar_url, u.status, u.pref_status, u.custom_status, ",
        crate::epoch_micros!("u.created_at"),
        ", ",
        crate::epoch_micros!("u.last_seen_at"),
        ", u.avatar_animated_url, u.banner_url, u.banner_animated_url, u.bio, u.pronouns, u.accent_color ",
        "FROM server_members m JOIN users u ON u.id = m.user_id WHERE m.server_id = $1 ORDER BY u.username"
    ))
    .bind(server)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            // Go scans status and created_at into a string and a time.Time.
            let status: Option<String> = r.try_get(4)?;
            let created: Option<i64> = r.try_get(7)?;
            let pref_status: String = r.try_get(5)?;
            let last_seen: Option<i64> = r.try_get(8)?;
            Ok(Member {
                id: r.try_get(0)?,
                username: r.try_get(1)?,
                display_name: r.try_get(2)?,
                avatar_url: r.try_get(3)?,
                status: status.ok_or_else(|| sqlx::Error::Decode("NULL status".into()))?,
                custom_status: r.try_get(6)?,
                created_at: Some(
                    created.ok_or_else(|| sqlx::Error::Decode("NULL created_at".into()))?,
                ),
                last_seen_at: last_seen.filter(|_| pref_status != "offline"),
                avatar_animated_url: r.try_get(9)?,
                banner_url: r.try_get(10)?,
                banner_animated_url: r.try_get(11)?,
                bio: r.try_get(12)?,
                pronouns: r.try_get(13)?,
                accent_color: r.try_get(14)?,
                ..Default::default()
            })
        })
        .collect()
}

/// sqliteRoleRepo.GetRolesForUsers: one query, grouped by user.
async fn roles_for_server_members(
    db: &mut PgConnection,
    server: &str,
    users: &[String],
) -> sqlx::Result<HashMap<String, Vec<Role>>> {
    let mut out: HashMap<String, Vec<Role>> = HashMap::new();
    if users.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(concat!(
        "SELECT ur.user_id, r.id, r.server_id, r.name, r.color, r.position, r.permissions, ",
        "r.is_default, r.is_owner, r.mentionable, ",
        crate::epoch_micros!("r.created_at"),
        " FROM roles r INNER JOIN user_roles ur ON r.id = ur.role_id ",
        "WHERE ur.server_id = $1 AND ur.user_id = ANY($2) ORDER BY r.position DESC"
    ))
    .bind(server)
    .bind(users)
    .fetch_all(db)
    .await?;
    for row in &rows {
        let user: String = row.try_get(0)?;
        out.entry(user)
            .or_default()
            .push(Role::from_row_at(row, 1)?);
    }
    Ok(out)
}

/// sqliteServerRepo.GetNicknamesForServer.
async fn nicknames(db: &mut PgConnection, server: &str) -> sqlx::Result<HashMap<String, String>> {
    let rows = sqlx::query(
        "SELECT user_id, nickname FROM server_members \
         WHERE server_id = $1 AND nickname IS NOT NULL AND nickname != ''",
    )
    .bind(server)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
        .collect()
}

/// sqliteServerRepo.GetNickname: NULL and "" are both unset.
pub(super) async fn nickname(
    db: &mut PgConnection,
    server: &str,
    user: &str,
) -> sqlx::Result<Option<String>> {
    let nick: Option<Option<String>> = sqlx::query_scalar(
        "SELECT nickname FROM server_members WHERE server_id = $1 AND user_id = $2",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(db)
    .await?;
    Ok(nick.flatten().filter(|n| !n.is_empty()))
}

/// sqliteMemberTimeoutRepo.ListActive: (user, expires_at).
async fn active_timeouts(db: &mut PgConnection, server: &str) -> sqlx::Result<Vec<(String, i64)>> {
    let rows = sqlx::query(concat!(
        "SELECT user_id, ",
        crate::epoch_micros!("expires_at"),
        " FROM member_timeouts WHERE server_id = $1 AND expires_at > CURRENT_TIMESTAMP"
    ))
    .bind(server)
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get(0)?, r.try_get(1)?)))
        .collect()
}

/// sqliteMemberTimeoutRepo.Get: the active expiry, if any.
pub(super) async fn active_timeout(
    db: &mut PgConnection,
    server: &str,
    user: &str,
) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(concat!(
        "SELECT ",
        crate::epoch_micros!("expires_at"),
        " FROM member_timeouts WHERE server_id = $1 AND user_id = $2 AND expires_at > CURRENT_TIMESTAMP"
    ))
    .bind(server)
    .bind(user)
    .fetch_optional(db)
    .await
}

/// memberReader.GetByID: no membership check; a missing user is the bare
/// ErrNotFound, nickname and timeout failures are dropped.
pub(super) async fn member_by_id(
    db: &mut PgConnection,
    server: &str,
    user: &str,
) -> ServersResult<Member> {
    let found = crate::auth::repo::user_by_id(db, user)
        .await
        .map_err(internal)?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
    let roles = repo::member_roles(db, user, server).await.map_err(|e| {
        fail(format!(
            "failed to get roles for user: {e}",
            e = err_text(&e)
        ))
    })?;
    let mut member = Member::from_user(&found, roles);
    if let Ok(Some(n)) = nickname(db, server, user).await {
        member.nickname = Some(n);
    }
    if let Ok(Some(t)) = active_timeout(db, server, user).await {
        member.timeout_expires_at = Some(t);
    }
    Ok(member)
}

// ---------------------------------------------------------------- audience

/// sqlitePreferencesRepo.GetManyStrict: a missing row is `{}`, a row the
/// device-local filter rejects fails the batch.
async fn preferences_strict(
    db: &mut PgConnection,
    users: &[String],
) -> ServersResult<HashMap<String, String>> {
    let mut out: HashMap<String, String> = users
        .iter()
        .map(|u| (u.clone(), "{}".to_string()))
        .collect();
    let rows = sqlx::query("SELECT user_id, data FROM user_preferences WHERE user_id = ANY($1)")
        .bind(users)
        .fetch_all(db)
        .await
        .map_err(|e| crate::goresp::internal("read preferences batch", e))?;
    for row in &rows {
        let id: String = row
            .try_get(0)
            .map_err(|e| crate::goresp::internal("scan preferences batch", e))?;
        let raw: String = row
            .try_get(1)
            .map_err(|e| crate::goresp::internal("scan preferences batch", e))?;
        let data =
            prefs::filter(raw.as_bytes()).ok_or_else(|| fail("filter preferences batch".into()))?;
        out.insert(id, data);
    }
    Ok(out)
}

/// sqliteFriendshipRepo.ListBlockedUserIDs: blocks in either direction.
async fn blocked_among(
    db: &mut PgConnection,
    user: &str,
    candidates: &[String],
) -> sqlx::Result<HashSet<String>> {
    let rows = sqlx::query(
        "SELECT user_id, friend_id FROM friendships WHERE status = 'blocked' AND (\
         (user_id = $1 AND friend_id = ANY($2)) OR (friend_id = $1 AND user_id = ANY($2)))",
    )
    .bind(user)
    .bind(candidates)
    .fetch_all(db)
    .await?;
    let mut out = HashSet::new();
    for row in &rows {
        let blocker: String = row.try_get(0)?;
        let blocked: String = row.try_get(1)?;
        out.insert(if blocker == user { blocked } else { blocker });
    }
    Ok(out)
}

/// sqliteServerRepo.ListSmallSharedServerUserIDs.
async fn small_shared(
    db: &mut PgConnection,
    viewer: &str,
    targets: &[String],
) -> sqlx::Result<HashSet<String>> {
    let ids: Vec<String> = targets.iter().filter(|t| *t != viewer).cloned().collect();
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT target.user_id FROM server_members AS viewer \
         JOIN server_members AS target ON target.server_id = viewer.server_id \
         JOIN (SELECT server_id FROM server_members GROUP BY server_id HAVING COUNT(*) <= $1) \
         AS small_servers ON small_servers.server_id = viewer.server_id \
         WHERE viewer.user_id = $2 AND target.user_id = ANY($3)",
    )
    .bind(SMALL_SERVER_MAX)
    .bind(viewer)
    .bind(&ids)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

/// profileAudiencePolicy.CanViewInServer.
pub(super) async fn can_view_in_server(
    db: &mut PgConnection,
    viewer: &str,
    target: &str,
    server: &str,
) -> ServersResult<bool> {
    if viewer.is_empty() || target.is_empty() || server.is_empty() {
        return Err(fail(
            "profile audience: viewer, target and server IDs are required".into(),
        ));
    }
    let viewer_member = repo::is_member(db, server, viewer)
        .await
        .map_err(internal)?;
    let target_member = repo::is_member(db, server, target)
        .await
        .map_err(internal)?;
    if !viewer_member || !target_member {
        return Ok(false);
    }
    crate::users::Users::can_view(db, viewer, target).await
}

/// profileAudiencePolicy.CanViewInServerMany: None when the viewer is not a
/// member (every target hidden).
async fn can_view_in_server_many(
    db: &mut PgConnection,
    viewer: &str,
    targets: &[String],
    server: &str,
) -> ServersResult<HashMap<String, bool>> {
    if viewer.is_empty() || server.is_empty() {
        return Err(fail(
            "profile audience: viewer and server IDs are required".into(),
        ));
    }
    if !repo::is_member(db, server, viewer)
        .await
        .map_err(internal)?
    {
        return Ok(HashMap::new());
    }
    let member_ids: HashSet<String> =
        sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = $1")
            .bind(server)
            .fetch_all(&mut *db)
            .await
            .map_err(|e| fail(format!("failed to list member ids: {e}", e = err_text(&e))))?
            .into_iter()
            .collect();
    let mut checked: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for id in targets {
        if id.is_empty() {
            return Err(fail("profile audience: target ID is required".into()));
        }
        if !seen.insert(id.clone()) {
            continue;
        }
        if member_ids.contains(id) && id != viewer {
            checked.push(id.clone());
        }
    }
    let mut result = HashMap::new();
    if !member_ids.contains(viewer) {
        return Ok(result);
    }
    if checked.is_empty() {
        for id in targets {
            result.insert(id.clone(), id == viewer);
        }
        return Ok(result);
    }
    let prefs_by_user = preferences_strict(db, &checked).await?;
    let friends: HashSet<String> = crate::social::repo::list_friends(db, viewer)
        .await
        .map_err(internal)?
        .into_iter()
        .filter(|f| f.status == "accepted")
        .map(|f| f.user_id)
        .collect();
    let blocked = blocked_among(db, viewer, &checked)
        .await
        .map_err(internal)?;
    let mut audiences: HashMap<&str, &'static str> = HashMap::new();
    let mut needs_small = false;
    for id in &checked {
        let data = prefs_by_user.get(id).ok_or_else(|| {
            fail("profile audience: batch preference result is incomplete".into())
        })?;
        let audience = prefs::profile_audience(data.as_bytes())
            .ok_or_else(|| fail("profile audience: invalid target preferences".into()))?;
        if !friends.contains(id) && audience == "small_servers" {
            needs_small = true;
        }
        audiences.insert(id, audience);
    }
    let small = if needs_small {
        small_shared(db, viewer, &checked).await.map_err(internal)?
    } else {
        HashSet::new()
    };
    for id in targets {
        let visible = if id == viewer {
            true
        } else if !member_ids.contains(id) || blocked.contains(id) {
            false
        } else if friends.contains(id) {
            true
        } else {
            let audience = audiences.get(id.as_str()).copied().unwrap_or("");
            audience == "all_servers" || (audience == "small_servers" && small.contains(id))
        };
        result.insert(id.clone(), visible);
    }
    Ok(result)
}

impl Servers {
    /// memberService.GetAll, then MemberHandler.List's audience filter.
    pub async fn members(&self, server: &str, viewer: Option<&User>) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut members = member_profiles(&mut conn, server).await.map_err(|e| {
            fail(format!(
                "failed to list server members: list member profiles: {e}",
                e = err_text(&e)
            ))
        })?;
        let ids: Vec<String> = members.iter().map(|m| m.id.clone()).collect();
        let mut roles = roles_for_server_members(&mut conn, server, &ids)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to get roles for server members: failed to get roles for users: {e}",
                    e = err_text(&e)
                ))
            })?;
        let nicks = nicknames(&mut conn, server).await.unwrap_or_else(|e| {
            crate::logx::Rec::error("service.member", "failed to load nicknames for server")
                .str("server_id", server)
                .err("err", &crate::logx::err_text(&e))
                .log();
            HashMap::new()
        });
        let timeouts: HashMap<String, i64> = match active_timeouts(&mut conn, server).await {
            Ok(list) => list.into_iter().collect(),
            Err(e) => {
                crate::logx::Rec::error(
                    "service.member",
                    "failed to load active timeouts for server",
                )
                .str("server_id", server)
                .err("err", &crate::logx::err_text(&e))
                .log();
                HashMap::new()
            }
        };
        for m in &mut members {
            m.roles = roles.remove(&m.id).unwrap_or_default();
            m.nickname = nicks.get(&m.id).cloned();
            m.timeout_expires_at = timeouts.get(&m.id).copied();
        }
        let viewer = match viewer {
            Some(v) if !v.is_bot => v,
            _ => return Err(GoError::bare(Sentinel::Unauthorized)),
        };
        let visible = can_view_in_server_many(&mut conn, &viewer.id, &ids, server).await?;
        for m in &mut members {
            if !visible.get(&m.id).copied().unwrap_or(false) {
                m.redact();
            }
        }
        let items: Vec<String> = members.iter().map(Member::to_json).collect();
        Ok(format!("[{}]", items.join(",")))
    }

    /// memberService.GetByID, then MemberHandler.Get's audience filter.
    pub async fn member(
        &self,
        server: &str,
        id: &str,
        viewer: Option<&User>,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut member = member_by_id(&mut conn, server, id).await?;
        let viewer = match viewer {
            Some(v) if !v.is_bot => v,
            _ => return Err(GoError::bare(Sentinel::Unauthorized)),
        };
        if !can_view_in_server(&mut conn, &viewer.id, id, server).await? {
            member.redact();
        }
        Ok(member.to_json())
    }

    /// MemberHandler.redactMutationProfileUnlessVisible: a failed check
    /// redacts instead of failing the finished write.
    pub(super) async fn redact_unless_visible(
        &self,
        conn: &mut PgConnection,
        viewer: &User,
        target: &str,
        server: &str,
        member: &mut Member,
    ) {
        if viewer.is_bot {
            member.redact();
            return;
        }
        if !matches!(
            can_view_in_server(conn, &viewer.id, target, server).await,
            Ok(true)
        ) {
            member.redact();
        }
    }
}

/// NicknameRequest.Validate: Err for the handler's static 400.
pub fn validate_nickname(nickname: Option<String>) -> Result<String, ()> {
    let trimmed = nickname
        .ok_or(())?
        .trim_matches(char::is_whitespace)
        .to_string();
    if trimmed.chars().count() > 32 || crate::auth::validate::contains_steering_chars(&trimmed) {
        return Err(());
    }
    Ok(trimmed)
}

impl Servers {
    /// memberService.SetNickname, with the mutation response's audience
    /// filter.
    pub async fn set_nickname(
        &self,
        server: &str,
        actor: &User,
        target: &str,
        nickname: &str,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        if actor.id != target {
            let roles = repo::member_roles(&mut conn, &actor.id, server)
                .await
                .map_err(|e| {
                    fail(format!(
                        "failed to resolve actor roles: {e}",
                        e = err_text(&e)
                    ))
                })?;
            let perms = roles.iter().fold(0, |acc, r| acc | r.permissions);
            if !super::perm::has(perms, super::perm::MANAGE_NICKNAMES) {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "manage nicknames permission required",
                ));
            }
        }
        let value = (!nickname.is_empty()).then_some(nickname);
        let done = sqlx::query(
            "UPDATE server_members SET nickname = $1 WHERE server_id = $2 AND user_id = $3",
        )
        .bind(value)
        .bind(server)
        .bind(target)
        .execute(&mut *conn)
        .await
        .map_err(|e| fail(format!("set server nickname: {e}", e = err_text(&e))))?;
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let mut member = member_by_id(&mut conn, server, target).await?;
        let mut public = member.clone();
        public.redact();
        self.hub
            .to_server(server, "member_update", || public.to_json());
        if actor.id != target {
            let metadata = if nickname.is_empty() {
                "{}".to_string()
            } else {
                format!(
                    "{{\"nickname\":{}}}",
                    crate::social::go_quote(&nickname.replace('"', "\\\""))
                )
            };
            self.audit.emit(
                "service.member",
                crate::audit::Entry {
                    server_id: server.to_string(),
                    actor_user_id: Some(actor.id.clone()),
                    target_user_id: Some(target.to_string()),
                    event_type: "member_nickname_change",
                    metadata,
                    ..Default::default()
                },
            );
        }
        self.redact_unless_visible(&mut conn, actor, target, server, &mut member)
            .await;
        Ok(member.to_json())
    }
}
