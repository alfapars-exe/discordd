//! roleService's writes (services/role_service.go) over
//! repository/sqlite_role.go: create, update (inside the server's ACL fence,
//! as ServerMembershipTransactions.WithServerRoles runs it), delete and
//! reorder, with their audit events and hub seams.
use crate::logx::err_text;

use super::positions::PositionUpdate;
use super::repo::{self, Role, RolePatch};
use super::{Servers, ServersResult, internal, json_array, perm};
use crate::auth::validate::contains_steering_chars;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::social::go_quote;
use sqlx::{Connection, PgConnection};

fn bad_request(text: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, text)
}

/// A 5xx whose wrapped text Go logs and the client never sees.
fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

fn forbidden(text: &str) -> GoError {
    GoError::new(Sentinel::Forbidden, text)
}

fn trim(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

/// models.HighestPosition: the Owner role outranks every position.
fn highest_position(roles: &[Role]) -> i64 {
    if roles.iter().any(|r| r.is_owner) {
        return i64::from(i32::MAX);
    }
    roles.iter().map(|r| r.position).fold(0, i64::max)
}

fn has_owner_role(roles: &[Role]) -> bool {
    roles.iter().any(|r| r.is_owner)
}

fn union(roles: &[Role]) -> i64 {
    roles.iter().fold(0, |acc, r| acc | r.permissions)
}

/// The shared name rule; Create allows 50 characters, Update 32.
fn validate_name(name: &str, max: usize) -> Result<String, GoError> {
    let name = trim(name);
    if !(1..=max).contains(&name.chars().count()) {
        return Err(bad_request(&format!(
            "role name must be between 1 and {max} characters"
        )));
    }
    if contains_steering_chars(&name) {
        return Err(bad_request(
            "role name contains disallowed control or formatting characters",
        ));
    }
    Ok(name)
}

/// hexColorRegex `^#?[0-9a-fA-F]{6}$` after TrimSpace, then the `#` prefix.
fn validate_color(color: &str) -> Result<String, GoError> {
    let color = trim(color);
    let digits = color.strip_prefix('#').unwrap_or(&color);
    if digits.len() != 6 || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(bad_request(
            "color must be a valid hex color code (e.g. #FF5733)",
        ));
    }
    Ok(format!("#{digits}"))
}

fn validate_permissions(p: i64) -> Result<(), GoError> {
    if !(0..=perm::ALL).contains(&p) {
        return Err(bad_request("invalid permissions value"));
    }
    Ok(())
}

/// models.CreateRoleRequest.
#[derive(Debug, Default)]
pub struct CreateRole {
    pub name: String,
    pub color: String,
    pub permissions: i64,
    pub mentionable: Option<bool>,
}

/// models.UpdateRoleRequest.validate: the patch it leaves.
pub fn validate_update(mut patch: RolePatch) -> Result<RolePatch, GoError> {
    if let Some(name) = &patch.name {
        patch.name = Some(validate_name(name, 32)?);
    }
    if let Some(color) = &patch.color {
        patch.color = Some(validate_color(color)?);
    }
    if let Some(p) = patch.permissions {
        validate_permissions(p)?;
    }
    Ok(patch)
}

/// roleRepo.GetByID: no row is the bare ErrNotFound.
async fn role(db: &mut PgConnection, id: &str) -> ServersResult<Role> {
    repo::role_by_id(db, id)
        .await
        .map_err(|e| fail(format!("read role: {e}", e = err_text(&e))))?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))
}

async fn actor_roles(db: &mut PgConnection, actor: &str, server: &str) -> ServersResult<Vec<Role>> {
    repo::member_roles(db, actor, server)
        .await
        .map_err(|e| fail(format!("failed to get actor roles: {e}", e = err_text(&e))))
}

/// The outcome of one attempt inside the ACL fence.
enum Attempt {
    Done(Role),
    /// Another writer holds the role row: wait for it outside the fence.
    Busy,
}

macro_rules! lock_row {
    () => {
        "SELECT id FROM roles WHERE server_id=$1 AND id=$2 FOR NO KEY UPDATE"
    };
}

impl Servers {
    /// roleService.Create.
    pub async fn create_role(
        &self,
        server_id: &str,
        actor: &str,
        req: CreateRole,
    ) -> ServersResult<String> {
        let name = validate_name(&req.name, 50)?;
        let color = validate_color(&req.color)?;
        validate_permissions(req.permissions)?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let actor_perms = union(&actor_roles(&mut conn, actor, server_id).await?);
        if actor_perms & perm::ADMIN == 0 && req.permissions & !actor_perms != 0 {
            return Err(forbidden("cannot grant permissions you do not have"));
        }
        let all = repo::roles_by_server(&mut conn, server_id)
            .await
            .map_err(|e| fail(format!("failed to get all roles: {e}", e = err_text(&e))))?;
        let shifts: Vec<PositionUpdate> = all
            .iter()
            .filter(|r| !r.is_default)
            .map(|r| PositionUpdate {
                id: r.id.clone(),
                position: r.position.wrapping_add(1),
                category_id: None,
            })
            .collect();
        if !shifts.is_empty() {
            match repo::role_positions(&mut conn, &shifts).await {
                Ok(None) => {}
                Ok(Some(missing)) => {
                    return Err(GoError::chain(
                        Sentinel::NotFound,
                        format!("failed to shift role positions: not found: role {missing}"),
                    ));
                }
                Err(e) => {
                    return Err(fail(format!(
                        "failed to shift role positions: {e}",
                        e = err_text(&e)
                    )));
                }
            }
        }
        let mut role = Role {
            id: crate::auth::repo::random_hex(8),
            server_id: server_id.to_string(),
            name,
            color,
            position: 2,
            permissions: req.permissions,
            is_default: false,
            is_owner: false,
            mentionable: req.mentionable.unwrap_or(true),
            created_at: None,
        };
        repo::create_role(&mut conn, &mut role)
            .await
            .map_err(|e| fail(format!("failed to create role: {e}", e = err_text(&e))))?;
        let json = role.to_json();
        self.hub
            .to_server(server_id, "role_create", || json.clone());
        self.audit_event(
            "service.role",
            server_id,
            actor,
            "role_create",
            format!("{{\"role_name\":{}}}", go_quote(&role.name)),
        );
        Ok(json)
    }

    /// roleService.Update.
    pub async fn update_role(
        &self,
        server_id: &str,
        actor: &str,
        role_id: &str,
        patch: RolePatch,
    ) -> ServersResult<String> {
        let patch = validate_update(patch)?;
        let permissions_changed = patch.permissions.is_some();
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let updated = loop {
            match self
                .update_role_attempt(&mut conn, server_id, actor, role_id, &patch)
                .await?
            {
                Attempt::Done(role) => break role,
                Attempt::Busy => {
                    sqlx::query(lock_row!())
                        .bind(server_id)
                        .bind(role_id)
                        .execute(&mut *conn)
                        .await
                        .map_err(|e| {
                            fail(format!(
                                "wait for concurrent role write: {e}",
                                e = err_text(&e)
                            ))
                        })?;
                }
            }
        };
        drop(conn);
        if permissions_changed {
            // invalidatePerms (InvalidateAll): the voice access recheck.
            crate::voice::permissions_invalidated("").await;
        }
        let json = updated.to_json();
        self.hub
            .to_server(server_id, "role_update", || json.clone());
        Ok(json)
    }

    /// One pass of WithServerRoles: READ COMMITTED, the server's advisory
    /// fence, the manager checks, then the row lock (NOWAIT) and the patch.
    async fn update_role_attempt(
        &self,
        conn: &mut PgConnection,
        server_id: &str,
        actor: &str,
        role_id: &str,
        patch: &RolePatch,
    ) -> ServersResult<Attempt> {
        let begin = |e: sqlx::Error| {
            fail(format!(
                "failed to begin transaction: {e}",
                e = err_text(&e)
            ))
        };
        let mut tx = conn.begin().await.map_err(begin)?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL READ COMMITTED")
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(server_id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        // roleManagerPermissions (Permission.Has: ADMIN grants every bit).
        if !repo::is_member(&mut tx, server_id, actor)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        let roles = repo::member_roles(&mut tx, actor, server_id)
            .await
            .map_err(internal)?;
        let actor_perms = union(&roles);
        if actor_perms & (perm::MANAGE_ROLES | perm::ADMIN) == 0 {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        let target = role(&mut tx, role_id).await?;
        if target.server_id != server_id {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let mut patch = patch.clone();
        if target.is_owner {
            if !has_owner_role(&roles) {
                return Err(forbidden("only the server owner can modify the Owner role"));
            }
            if patch.permissions.is_some() {
                return Err(forbidden("Owner role permissions cannot be changed"));
            }
            patch.mentionable = None;
        } else {
            if target.position >= highest_position(&roles) {
                return Err(forbidden(
                    "cannot modify a role with equal or higher position",
                ));
            }
            if let Some(p) = patch.permissions
                && actor_perms & perm::ADMIN == 0
                && p & !actor_perms != 0
            {
                return Err(forbidden("cannot grant permissions you do not have"));
            }
        }
        if let Err(e) = sqlx::query(concat!(lock_row!(), " NOWAIT"))
            .bind(server_id)
            .bind(role_id)
            .execute(&mut *tx)
            .await
        {
            if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("55P03") {
                drop(tx);
                return Ok(Attempt::Busy);
            }
            return Err(internal(e));
        }
        let updated = repo::patch_role(&mut tx, server_id, role_id, &patch)
            .await
            .map_err(|e| fail(format!("read role: {e}", e = err_text(&e))))?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        tx.commit().await.map_err(|e| {
            fail(format!(
                "failed to commit transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(Attempt::Done(updated))
    }

    /// roleService.Delete.
    pub async fn delete_role(
        &self,
        server_id: &str,
        actor: &str,
        role_id: &str,
    ) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let target = role(&mut conn, role_id).await?;
        if target.server_id != server_id {
            return Err(GoError::new(Sentinel::NotFound, "role not found"));
        }
        if target.is_owner {
            return Err(forbidden("the Owner role cannot be deleted"));
        }
        if target.is_default {
            return Err(bad_request("cannot delete the default role"));
        }
        let max = highest_position(&actor_roles(&mut conn, actor, server_id).await?);
        if target.position >= max {
            return Err(forbidden(
                "cannot delete a role with equal or higher position",
            ));
        }
        if !repo::delete_role(&mut conn, role_id).await.map_err(|e| {
            fail(format!(
                "failed to delete role: failed to delete role: {e}",
                e = err_text(&e)
            ))
        })? {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to delete role: not found",
            ));
        }
        // invalidatePerms (InvalidateAll): the voice access recheck.
        drop(conn);
        crate::voice::permissions_invalidated("").await;
        self.hub.to_server(server_id, "role_delete", || {
            Obj::new().str("id", role_id).finish()
        });
        self.audit_event(
            "service.role",
            server_id,
            actor,
            "role_delete",
            format!("{{\"role_name\":{}}}", go_quote(&target.name)),
        );
        Ok(())
    }

    /// roleService.ReorderRoles.
    pub async fn reorder_roles(
        &self,
        server_id: &str,
        actor: &str,
        items: &[PositionUpdate],
    ) -> ServersResult<String> {
        if items.is_empty() {
            return Err(bad_request("items cannot be empty"));
        }
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let roles = actor_roles(&mut conn, actor, server_id).await?;
        let max = highest_position(&roles);
        let is_owner = has_owner_role(&roles);
        for item in items {
            let target = role(&mut conn, &item.id).await?;
            if target.server_id != server_id {
                return Err(GoError::new(Sentinel::NotFound, "role not found"));
            }
            if target.is_owner {
                return Err(forbidden("the Owner role cannot be reordered"));
            }
            if target.is_default {
                return Err(bad_request("cannot reorder the default role"));
            }
            if !is_owner {
                if target.position >= max {
                    return Err(forbidden(
                        "cannot reorder a role with equal or higher position",
                    ));
                }
                if item.position >= max {
                    return Err(forbidden(
                        "cannot move a role to equal or higher position than your own",
                    ));
                }
            }
        }
        match repo::role_positions(&mut conn, items).await {
            Ok(None) => {}
            Ok(Some(missing)) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    format!("failed to update role positions: not found: role {missing}"),
                ));
            }
            Err(e) => {
                return Err(fail(format!(
                    "failed to update role positions: {e}",
                    e = err_text(&e)
                )));
            }
        }
        let all = repo::roles_by_server(&mut conn, server_id)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to reload roles after reorder: {e}",
                    e = err_text(&e)
                ))
            })?;
        let json = json_array(all.iter().map(Role::to_json));
        self.hub
            .to_server(server_id, "roles_reorder", || json.clone());
        Ok(json)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_validate_like_go() {
        assert_eq!(validate_color(" ff5733 ").unwrap(), "#ff5733");
        assert_eq!(validate_color("#ABCDEF").unwrap(), "#ABCDEF");
        for bad in [
            "",
            "#",
            "##abcdef",
            "abcde",
            "abcdefa",
            "#gggggg",
            "#ａbcdef",
        ] {
            assert!(validate_color(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn positions_rank_like_go() {
        let r = |position, is_owner| Role {
            id: String::new(),
            server_id: String::new(),
            name: String::new(),
            color: String::new(),
            position,
            permissions: 0,
            is_default: false,
            is_owner,
            mentionable: false,
            created_at: None,
        };
        assert_eq!(highest_position(&[]), 0);
        assert_eq!(highest_position(&[r(-5, false)]), 0);
        assert_eq!(highest_position(&[r(3, false), r(9, false)]), 9);
        assert_eq!(highest_position(&[r(1, true)]), i64::from(i32::MAX));
    }
}
