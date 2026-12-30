//! The server domain: servers, roles, categories and channels
//! (services/server_service*.go, role_service.go, category_service.go,
//! channel_service.go, channel_permission_service.go) and the membership and
//! permission gates of middleware/server_membership.go and permission.go.
//!
//! Ported so far: the two gates, the read endpoints and the category and
//! channel writes. The permission gate reads through Go's 5-second
//! effective-permission cache (`permcache::SERVER_PERMS`);
//! `effective_permissions` stays uncached for callers that read the roles
//! directly in Go (the audit log list).

mod categories;
pub mod channels;
pub mod events;
pub mod handlers;
pub mod invites;
pub mod lifecycle;
pub mod member_roles;
pub mod members;
pub mod moderation;
pub mod mutes;
pub mod overrides;
pub mod perm;
pub mod positions;
pub mod repo;
mod roles;

use crate::db::wrap;
use crate::goresp::{self, GoError, Sentinel};
use crate::hub::Hub;
use sqlx::PgPool;

pub type ServersResult<T> = Result<T, GoError>;

pub struct Servers {
    pool: PgPool,
    hub: Hub,
    audit: crate::audit::Audit,
    /// cfg.Upload.Dir; empty turns the upload cleanup off.
    upload_dir: String,
    /// cfg.EncryptionKey, for the LiveKit credentials.
    encryption_key: [u8; 32],
}

impl Servers {
    pub fn new(
        pool: PgPool,
        audit: crate::audit::Audit,
        upload_dir: String,
        encryption_key: [u8; 32],
    ) -> Servers {
        Servers {
            pool,
            hub: Hub,
            audit,
            upload_dir,
            encryption_key,
        }
    }
}

fn internal(e: sqlx::Error) -> GoError {
    GoError::from(e)
}

/// json.Marshal of a slice scanRows built: nil (no rows) is `null`.
fn json_array(items: impl IntoIterator<Item = String>) -> String {
    let items: Vec<String> = items.into_iter().collect();
    if items.is_empty() {
        "null".to_string()
    } else {
        format!("[{}]", items.join(","))
    }
}

/// services.UserChannelPermissions.
pub(crate) struct ChannelPermissions {
    pub(crate) is_admin: bool,
    base: i64,
    overrides: std::collections::HashMap<String, i64>,
}

impl ChannelPermissions {
    /// UserChannelPermissions.Effective.
    pub(crate) fn effective(&self, channel_id: &str) -> i64 {
        if self.is_admin {
            return perm::ALL;
        }
        self.overrides.get(channel_id).copied().unwrap_or(self.base)
    }
}

impl Servers {
    /// ServerMembershipMiddleware's IsMember.
    pub async fn is_member(&self, server_id: &str, user_id: &str) -> Result<bool, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        repo::is_member(&mut conn, server_id, user_id).await
    }

    /// roleRepo.GetByUserIDAndServer OR-ed, uncached (the gate uses
    /// `permcache::server_permissions`).
    pub async fn effective_permissions(
        &self,
        user_id: &str,
        server_id: &str,
    ) -> Result<i64, sqlx::Error> {
        let mut conn = self.pool.acquire().await?;
        let roles = repo::member_roles(&mut conn, user_id, server_id).await?;
        Ok(roles.iter().fold(0, |acc, r| acc | r.permissions))
    }

    /// ServerService.GetUserServers, on the gates' connection when the
    /// request brought one.
    pub async fn user_servers(
        &self,
        held: Option<crate::db::Conn>,
        user_id: &str,
    ) -> ServersResult<String> {
        let mut conn = crate::db::held_or_acquire(&self.pool, held)
            .await
            .map_err(internal)?;
        let items = repo::user_servers(&mut conn, user_id)
            .await
            .map_err(internal)?;
        Ok(json_array(items))
    }

    /// ServerService.GetServer.
    pub async fn server(&self, server_id: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        match repo::server_by_id(&mut conn, server_id)
            .await
            .map_err(internal)?
        {
            Some(s) => Ok(s.to_json()),
            None => Err(GoError::bare(Sentinel::NotFound)),
        }
    }

    /// RoleService.GetAllByServer.
    pub async fn roles(&self, server_id: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let roles = repo::roles_by_server(&mut conn, server_id)
            .await
            .map_err(internal)?;
        Ok(json_array(roles.iter().map(repo::Role::to_json)))
    }

    /// CategoryService.GetAllByServer.
    pub async fn categories(&self, server_id: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let cats = repo::categories_by_server(&mut conn, server_id)
            .await
            .map_err(internal)?;
        Ok(json_array(cats.iter().map(repo::Category::to_json)))
    }

    /// channelPermService.ResolveUserChannelPermissions.
    pub(crate) async fn channel_permissions(
        conn: &mut sqlx::PgConnection,
        user_id: &str,
        server_id: &str,
    ) -> Result<ChannelPermissions, sqlx::Error> {
        let roles = repo::member_roles(conn, user_id, server_id)
            .await
            .map_err(wrap("failed to get user roles for channel permission map"))?;
        let base = roles.iter().fold(0, |acc, r| acc | r.permissions);
        if perm::has(base, perm::ADMIN) {
            return Ok(ChannelPermissions {
                is_admin: true,
                base: perm::ALL,
                overrides: Default::default(),
            });
        }
        let ids: Vec<String> = roles.into_iter().map(|r| r.id).collect();
        let mut grouped: std::collections::HashMap<String, (i64, i64)> = Default::default();
        for (channel, allow, deny) in repo::overrides_by_roles(conn, &ids).await.map_err(wrap(
            "failed to get role overrides for channel permission map",
        ))? {
            let e = grouped.entry(channel).or_default();
            e.0 |= allow;
            e.1 |= deny;
        }
        Ok(ChannelPermissions {
            is_admin: false,
            base,
            overrides: grouped
                .into_iter()
                .map(|(c, (allow, deny))| (c, perm::effective_channel(base, allow, deny)))
                .collect(),
        })
    }

    /// ChannelService.GetAllGrouped: the uncategorized channels first, then
    /// every category in order; channels the user cannot view are left out,
    /// text channels carry the user's effective permissions, and only an
    /// admin sees an empty category.
    pub async fn channels_grouped(&self, server_id: &str, user_id: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let categories = repo::categories_by_server(&mut conn, server_id)
            .await
            .map_err(|e| goresp::internal("failed to get categories", e))?;
        let channels = repo::channels_by_server(&mut conn, server_id)
            .await
            .map_err(|e| goresp::internal("failed to get channels", e))?;
        let perms = Self::channel_permissions(&mut conn, user_id, server_id)
            .await
            .map_err(|e| goresp::internal("failed to resolve listed channel permissions", e))?;
        let mut by_category: std::collections::HashMap<String, Vec<String>> = Default::default();
        for ch in &channels {
            let effective = perms.effective(&ch.id);
            if !perm::has(effective, perm::VIEW_CHANNEL) {
                continue;
            }
            let shown = (ch.kind == "text").then_some(effective);
            by_category
                .entry(ch.category_id.clone().unwrap_or_default())
                .or_default()
                .push(ch.to_json(shown));
        }
        let group = |cat: &repo::Category, chs: &[String]| {
            format!(
                "{{\"category\":{},\"channels\":[{}]}}",
                cat.to_json(),
                chs.join(",")
            )
        };
        let mut out = Vec::new();
        if let Some(chs) = by_category.get("").filter(|c| !c.is_empty()) {
            let none = repo::Category {
                id: String::new(),
                server_id: server_id.to_string(),
                name: String::new(),
                position: -1,
                created_at: None,
            };
            out.push(group(&none, chs));
        }
        for cat in &categories {
            let chs = by_category.get(&cat.id).map(Vec::as_slice).unwrap_or(&[]);
            if chs.is_empty() && !perms.is_admin {
                continue;
            }
            out.push(group(cat, chs));
        }
        Ok(format!("[{}]", out.join(",")))
    }
}
