//! memberService.ModifyRoles (services/member_roles.go): the declarative role
//! list for one member, diffed and written inside the server's ACL fence
//! (ServerMembershipTransactions.WithServerRoles), with Go's NOWAIT row
//! locks and wait-and-retry.
use crate::logx::err_text;

use super::members::{Member, fail, member_by_id};
use super::repo::{self, Role};
use super::{Servers, ServersResult, internal, perm};
use crate::auth::user::User;
use crate::goresp::{GoError, Sentinel};
use crate::social::go_quote;
use sqlx::{Connection, PgConnection};

fn forbidden(text: String) -> GoError {
    GoError::new(Sentinel::Forbidden, &text)
}

fn highest_position(roles: &[Role]) -> i64 {
    if roles.iter().any(|r| r.is_owner) {
        return i64::from(i32::MAX);
    }
    roles.iter().map(|r| r.position).fold(0, i64::max)
}

/// A statement sqliteRoleRepo.lockWriteRow found held: run it again in
/// autocommit, without NOWAIT, to wait for the other writer.
struct Wait {
    sql: &'static str,
    args: Vec<String>,
}

enum Attempt {
    Done(Box<(Member, Changes)>),
    Busy(Wait),
}

#[derive(Default)]
struct Changes {
    add: Vec<Role>,
    remove: Vec<Role>,
}

macro_rules! lock_user {
    () => {
        "SELECT id FROM users WHERE id=$1 FOR KEY SHARE"
    };
}
macro_rules! lock_role {
    () => {
        "SELECT id FROM roles WHERE id=$1 FOR KEY SHARE"
    };
}
macro_rules! lock_assignment {
    () => {
        "SELECT role_id FROM user_roles WHERE user_id=$1 AND role_id=$2 FOR UPDATE"
    };
}

/// lockWriteRow: Ok(Some) when another transaction holds the row.
async fn lock_write_row(
    tx: &mut PgConnection,
    nowait: &'static str,
    wait: &'static str,
    args: &[&str],
) -> ServersResult<Option<Wait>> {
    let mut q = sqlx::query(nowait);
    for a in args {
        q = q.bind(*a);
    }
    match q.execute(&mut *tx).await {
        Ok(_) => Ok(None),
        Err(e) if e.as_database_error().and_then(|d| d.code()).as_deref() == Some("55P03") => {
            Ok(Some(Wait {
                sql: wait,
                args: args.iter().map(|a| a.to_string()).collect(),
            }))
        }
        Err(e) => Err(internal(e)),
    }
}

/// replacementRoleChanges: the default role is never removed, and an
/// invalid request is refused whole before anything is written.
fn replacement_changes(
    current: &[Role],
    available: &[Role],
    requested: &[String],
    actor_position: i64,
    actor_perms: i64,
) -> ServersResult<Changes> {
    let mut changes = Changes::default();
    let mut desired: Vec<&str> = Vec::new();
    for id in requested {
        if desired.contains(&id.as_str()) {
            continue;
        }
        desired.push(id);
        let Some(role) = available.iter().find(|r| &r.id == id) else {
            return Err(forbidden(format!(
                "role {id} does not belong to this server"
            )));
        };
        if role.is_owner || role.position >= actor_position {
            return Err(forbidden(format!(
                "cannot assign role '{}' with equal or higher position",
                role.name
            )));
        }
        if current.iter().any(|r| &r.id == id) {
            continue;
        }
        if !perm::has(actor_perms, perm::ADMIN) && role.permissions & !actor_perms != 0 {
            return Err(forbidden(
                "cannot assign permissions you do not have".into(),
            ));
        }
        changes.add.push(role.clone());
    }
    for r in current {
        if !r.is_default && !desired.contains(&r.id.as_str()) {
            changes.remove.push(r.clone());
        }
    }
    Ok(changes)
}

impl Servers {
    /// memberService.ModifyRoles, with the mutation response's audience
    /// filter.
    pub async fn modify_roles(
        &self,
        server: &str,
        actor: &User,
        target: &str,
        role_ids: &[String],
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let (member, changes) = loop {
            match self
                .modify_roles_attempt(&mut conn, server, &actor.id, target, role_ids)
                .await?
            {
                Attempt::Done(done) => break *done,
                Attempt::Busy(wait) => {
                    let mut q = sqlx::query(wait.sql);
                    for a in &wait.args {
                        q = q.bind(a);
                    }
                    q.execute(&mut *conn).await.map_err(|e| {
                        fail(format!(
                            "wait for concurrent role write: {e}",
                            e = err_text(&e)
                        ))
                    })?;
                }
            }
        };
        drop(conn);
        Ok(self
            .roles_modified(server, actor, target, member, changes)
            .await)
    }

    /// What follows the stored change: the recheck, the audit rows, the
    /// event and the answer. Nothing in it can fail the request any more, a
    /// missing connection neither.
    async fn roles_modified(
        &self,
        server: &str,
        actor: &User,
        target: &str,
        mut member: Member,
        changes: Changes,
    ) -> String {
        if !changes.add.is_empty() || !changes.remove.is_empty() {
            // invalidateUserPerms: the voice access recheck.
            crate::voice::permissions_invalidated(target).await;
            let events = changes
                .add
                .iter()
                .map(|r| ("role_assign", r))
                .chain(changes.remove.iter().map(|r| ("role_remove", r)));
            for (event, role) in events {
                self.audit.emit(
                    "service.member",
                    crate::audit::Entry {
                        server_id: server.to_string(),
                        actor_user_id: Some(actor.id.clone()),
                        target_user_id: Some(target.to_string()),
                        event_type: event,
                        metadata: format!("{{\"role_name\":{}}}", go_quote(&role.name)),
                        ..Default::default()
                    },
                );
            }
            let mut public = member.clone();
            public.redact();
            self.hub
                .to_server(server, "member_update", || public.to_json());
        }
        // A check that cannot run redacts.
        match self.pool.acquire().await {
            Ok(mut conn) => {
                self.redact_unless_visible(&mut conn, actor, target, server, &mut member)
                    .await;
            }
            Err(_) => member.redact(),
        }
        member.to_json()
    }

    /// One pass of WithServerRoles.
    async fn modify_roles_attempt(
        &self,
        conn: &mut PgConnection,
        server: &str,
        actor: &str,
        target: &str,
        role_ids: &[String],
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
            .bind(server)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        // roleManagerPermissions.
        if !repo::is_member(&mut tx, server, actor)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        let actor_roles = repo::member_roles(&mut tx, actor, server)
            .await
            .map_err(internal)?;
        let actor_perms = actor_roles.iter().fold(0, |acc, r| acc | r.permissions);
        if !perm::has(actor_perms, perm::MANAGE_ROLES) {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        if !repo::is_member(&mut tx, server, target)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let current = repo::member_roles(&mut tx, target, server)
            .await
            .map_err(|e| fail(format!("load target roles: {e}", e = err_text(&e))))?;
        let actor_position = highest_position(&actor_roles);
        if current.iter().any(|r| r.is_owner) {
            return Err(forbidden("cannot modify the server owner's roles".into()));
        }
        if highest_position(&current) >= actor_position {
            return Err(forbidden(
                "cannot modify roles of a user with equal or higher role".into(),
            ));
        }
        let available = repo::roles_by_server(&mut tx, server)
            .await
            .map_err(|e| fail(format!("load server roles: {e}", e = err_text(&e))))?;
        let changes =
            replacement_changes(&current, &available, role_ids, actor_position, actor_perms)?;
        for role in &changes.add {
            let locks = [
                (concat!(lock_user!(), " NOWAIT"), lock_user!(), target),
                (
                    concat!(lock_role!(), " NOWAIT"),
                    lock_role!(),
                    role.id.as_str(),
                ),
            ];
            for (nowait, wait, arg) in locks {
                if let Some(w) = lock_write_row(&mut tx, nowait, wait, &[arg]).await? {
                    return Ok(Attempt::Busy(w));
                }
            }
            sqlx::query(
                "INSERT INTO user_roles (user_id, role_id, server_id) VALUES ($1, $2, $3) \
                 ON CONFLICT DO NOTHING",
            )
            .bind(target)
            .bind(&role.id)
            .bind(server)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                fail(format!(
                    "assign role: failed to assign role to user: {e}",
                    e = err_text(&e)
                ))
            })?;
        }
        for role in &changes.remove {
            let nowait = concat!(lock_assignment!(), " NOWAIT");
            if let Some(w) =
                lock_write_row(&mut tx, nowait, lock_assignment!(), &[target, &role.id]).await?
            {
                return Ok(Attempt::Busy(w));
            }
            sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND role_id = $2")
                .bind(target)
                .bind(&role.id)
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    fail(format!(
                        "remove role: failed to remove role from user: {e}",
                        e = err_text(&e)
                    ))
                })?;
        }
        let member = member_by_id(&mut tx, server, target).await?;
        tx.commit().await.map_err(|e| {
            fail(format!(
                "failed to commit transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(Attempt::Done(Box::new((member, changes))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stored role change is answered also when the pool has no connection
    /// left to see whether the actor may read the profile: without it.
    #[tokio::test]
    async fn an_answer_without_a_connection_is_redacted() {
        let (pool, _held) = crate::db::tests::exhausted().await;
        let audit = crate::audit::Audit::start(pool.clone());
        let servers = Servers::new(pool, audit, String::new(), [0; 32]);
        let actor = User {
            id: "actor".into(),
            ..Default::default()
        };
        let member = Member {
            id: "target".into(),
            bio: Some("private".into()),
            ..Default::default()
        };
        assert!(member.to_json().contains("private"));
        let answer = servers
            .roles_modified("s", &actor, "target", member, Changes::default())
            .await;
        assert!(answer.contains(r#""id":"target""#), "{answer}");
        assert!(!answer.contains("private"), "{answer}");
        assert!(
            answer.contains(r#""profile_fields_redacted":true"#),
            "{answer}"
        );
    }
}
