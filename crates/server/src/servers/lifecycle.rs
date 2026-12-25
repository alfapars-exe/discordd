//! The server lifecycle of services/server_service_crud.go,
//! server_service_membership.go and server_service_livekit.go: reorder,
//! leave, delete and the LiveKit settings read, with the delete cascade of
//! repository/server_cascade.go.
use crate::logx::err_text;

use super::positions::PositionUpdate;
use super::{Servers, ServersResult, internal, json_array, repo};
use crate::auth::user::go_bool;
use crate::goresp::{GoError, Obj, Sentinel};
use sqlx::{Acquire, PgConnection, Row};

fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

fn bad_request(detail: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, detail)
}

/// ReorderServersRequest.Validate.
fn validate_reorder(items: &[PositionUpdate]) -> Result<(), GoError> {
    if items.is_empty() {
        return Err(bad_request("items cannot be empty"));
    }
    let mut seen = std::collections::HashSet::new();
    for item in items {
        if item.id.is_empty() {
            return Err(bad_request("item id cannot be empty"));
        }
        if item.position < 0 {
            return Err(bad_request("position cannot be negative"));
        }
        if !seen.insert(item.id.as_str()) {
            return Err(bad_request(&format!("duplicate server id: {}", item.id)));
        }
    }
    Ok(())
}

/// deleteServerCascadeStmts, in order; `$1` is the server id.
const CASCADE: &[&str] = &[
    "DELETE FROM channel_message_notification_jobs WHERE server_id = $1",
    "DELETE FROM music_operation_receipts WHERE channel_id IN (SELECT channel_id FROM music_control_heads WHERE server_id = $1)",
    "DELETE FROM music_sessions WHERE server_id = $1",
    "DELETE FROM music_control_heads WHERE server_id = $1",
    "DELETE FROM attachments WHERE message_id IN (SELECT id FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1))",
    "DELETE FROM reactions WHERE message_id IN (SELECT id FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1))",
    "DELETE FROM message_mentions WHERE message_id IN (SELECT id FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1))",
    "DELETE FROM message_role_mentions WHERE message_id IN (SELECT id FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)) OR role_id IN (SELECT id FROM roles WHERE server_id = $1)",
    "DELETE FROM pinned_messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)",
    "DELETE FROM saved_messages WHERE message_id IN (SELECT id FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1))",
    "DELETE FROM messages WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)",
    "DELETE FROM channel_permissions WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1) OR role_id IN (SELECT id FROM roles WHERE server_id = $1)",
    "DELETE FROM channel_reads WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)",
    "DELETE FROM channel_group_sessions WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)",
    "DELETE FROM channel_sender_key_envelopes WHERE channel_id IN (SELECT id FROM channels WHERE server_id = $1)",
    "DELETE FROM channels WHERE server_id = $1",
    "DELETE FROM user_roles WHERE server_id = $1",
    "DELETE FROM roles WHERE server_id = $1",
    "DELETE FROM categories WHERE server_id = $1",
    "DELETE FROM invites WHERE server_id = $1",
    "DELETE FROM bans WHERE server_id = $1",
    "DELETE FROM notifications WHERE server_id = $1",
    "DELETE FROM server_event_deliveries WHERE event_id IN (SELECT id FROM server_events WHERE server_id = $1)",
    "DELETE FROM server_event_rsvps WHERE event_id IN (SELECT id FROM server_events WHERE server_id = $1)",
    "DELETE FROM server_events WHERE server_id = $1",
    "DELETE FROM server_emojis WHERE server_id = $1",
    "DELETE FROM server_stickers WHERE server_id = $1",
    "DELETE FROM soundboard_sounds WHERE server_id = $1",
    "DELETE FROM user_entrance_selection WHERE scope_server_id = $1",
    "DELETE FROM channel_entrance_disabled WHERE server_id = $1",
    "DELETE FROM server_entrance_mutes WHERE server_id = $1",
    "DELETE FROM server_entrance_settings WHERE server_id = $1",
    "DELETE FROM user_equipped WHERE scope_server_id = $1",
    "DELETE FROM user_equipped WHERE item_id IN (SELECT id FROM cosmetic_items WHERE server_id = $1)",
    "DELETE FROM user_cosmetics WHERE server_id = $1",
    "DELETE FROM user_cosmetic_plain_servers WHERE server_id = $1",
    "DELETE FROM cosmetic_items WHERE server_id = $1",
];

/// Why a cascade failed: the server row was already gone, or a statement
/// failed (the text Go wraps).
pub(crate) enum CascadeError {
    NotFound,
    Failed(String),
}

/// deleteServerCascadeWithDialect on PostgreSQL, inside the caller's
/// transaction.
pub(crate) async fn delete_cascade(
    db: &mut PgConnection,
    server: &str,
) -> Result<(), CascadeError> {
    let failed =
        |what: &str, e: sqlx::Error| CascadeError::Failed(format!("{what}: {e}", e = err_text(&e)));
    sqlx::query("SELECT pg_advisory_xact_lock_shared(7341982002)")
        .execute(&mut *db)
        .await
        .map_err(|e| failed("failed to acquire server cascade barrier", e))?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(server)
        .execute(&mut *db)
        .await
        .map_err(|e| failed("failed to acquire server cascade fence", e))?;
    sqlx::query(
        "UPDATE channels SET starter_message_id = NULL \
         WHERE server_id = $1 AND starter_message_id IS NOT NULL",
    )
    .bind(server)
    .execute(&mut *db)
    .await
    .map_err(|e| failed("clear thread starter links", e))?;
    for stmt in CASCADE {
        sqlx::query(*stmt)
            .bind(server)
            .execute(&mut *db)
            .await
            .map_err(|e| failed("server cascade delete failed", e))?;
    }
    let row = sqlx::query("DELETE FROM servers WHERE id=$1 RETURNING livekit_instance_id")
        .bind(server)
        .fetch_optional(&mut *db)
        .await
        .map_err(|e| failed("delete server", e))?;
    let Some(row) = row else {
        return Err(CascadeError::NotFound);
    };
    let instance: Option<String> = row.try_get(0).map_err(|e| failed("delete server", e))?;
    let Some(instance) = instance else {
        return Ok(());
    };
    sqlx::query("SELECT id FROM livekit_instances WHERE id=$1 FOR UPDATE")
        .bind(&instance)
        .execute(&mut *db)
        .await
        .map_err(|e| failed("lock media assignment", e))?;
    sqlx::query(
        "UPDATE livekit_instances SET server_count=CASE WHEN server_count>0 THEN server_count-1 ELSE 0 END \
         WHERE id=$1 AND is_platform_managed=1",
    )
    .bind(&instance)
    .execute(&mut *db)
    .await
    .map_err(|e| failed("release managed media assignment", e))?;
    sqlx::query(
        "DELETE FROM livekit_instances WHERE id=$1 AND is_platform_managed=0 \
         AND NOT EXISTS(SELECT 1 FROM servers WHERE livekit_instance_id=$1)",
    )
    .bind(&instance)
    .execute(&mut *db)
    .await
    .map_err(|e| failed("release private media assignment", e))?;
    Ok(())
}

/// serverFileURLs.
pub(crate) async fn server_file_urls(
    db: &mut PgConnection,
    server: &str,
) -> sqlx::Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT file_url FROM attachments WHERE message_id IN ( \
           SELECT id FROM messages WHERE channel_id IN ( \
             SELECT id FROM channels WHERE server_id = $1)) \
         UNION ALL SELECT file_url FROM server_emojis WHERE server_id = $1 \
         UNION ALL SELECT animated_url FROM server_emojis WHERE server_id = $1 AND animated_url IS NOT NULL \
         UNION ALL SELECT file_url FROM server_stickers WHERE server_id = $1 \
         UNION ALL SELECT animated_url FROM server_stickers WHERE server_id = $1 AND animated_url IS NOT NULL \
         UNION ALL SELECT file_url FROM soundboard_sounds WHERE server_id = $1",
    )
    .bind(server)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| r.try_get::<String, _>(0)).collect()
}

/// Why a voluntary leave failed inside its transaction.
enum LeaveError {
    NotFound,
    Owner,
    Db(sqlx::Error),
    Wrapped(String),
}

/// sqliteServerRepo.LeaveMember: lock the membership, re-check ownership,
/// then the membership, its event RSVPs and its role assignments.
async fn leave_member(db: &mut PgConnection, server: &str, user: &str) -> Result<(), LeaveError> {
    let mut tx = db.begin().await.map_err(LeaveError::Db)?;
    let locked =
        sqlx::query("UPDATE server_members SET user_id=user_id WHERE server_id=$1 AND user_id=$2")
            .bind(server)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(LeaveError::Db)?;
    if locked.rows_affected() == 0 {
        return Err(LeaveError::NotFound);
    }
    let owner: String = sqlx::query_scalar("SELECT owner_id FROM servers WHERE id=$1")
        .bind(server)
        .fetch_one(&mut *tx)
        .await
        .map_err(LeaveError::Db)?;
    if owner == user {
        return Err(LeaveError::Owner);
    }
    let done = sqlx::query("DELETE FROM server_members WHERE server_id = $1 AND user_id = $2")
        .bind(server)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            LeaveError::Wrapped(format!(
                "failed to remove server member: {e}",
                e = err_text(&e)
            ))
        })?;
    if done.rows_affected() == 0 {
        return Err(LeaveError::NotFound);
    }
    sqlx::query(
        "DELETE FROM server_event_rsvps WHERE user_id=$1 AND event_id IN \
         (SELECT id FROM server_events WHERE server_id=$2)",
    )
    .bind(user)
    .bind(server)
    .execute(&mut *tx)
    .await
    .map_err(|e| {
        LeaveError::Wrapped(format!(
            "failed to clean up event RSVPs on member removal: {e}",
            e = err_text(&e)
        ))
    })?;
    sqlx::query("DELETE FROM user_roles WHERE user_id = $1 AND server_id = $2")
        .bind(user)
        .bind(server)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            LeaveError::Wrapped(format!(
                "failed to clean up user roles on member removal: {e}",
                e = err_text(&e)
            ))
        })?;
    tx.commit().await.map_err(LeaveError::Db)?;
    Ok(())
}

impl Servers {
    /// sqliteServerRepo.GetByID as the services use it: a missing row is
    /// the bare pkg.ErrNotFound.
    pub(super) async fn server_row(
        db: &mut PgConnection,
        server_id: &str,
    ) -> ServersResult<repo::Server> {
        repo::server_by_id(db, server_id)
            .await
            .map_err(internal)?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))
    }

    /// ServerService.ReorderServers.
    pub async fn reorder_servers(
        &self,
        user: &str,
        items: &[PositionUpdate],
    ) -> ServersResult<String> {
        validate_reorder(items)?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut tx = conn.begin().await.map_err(|e| {
            fail(format!(
                "failed to update server positions: failed to begin transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        for item in items {
            sqlx::query(
                "UPDATE server_members SET position = $1 WHERE server_id = $2 AND user_id = $3",
            )
            .bind(item.position)
            .bind(&item.id)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to update server positions: failed to update position for server {}: {e}",
                    item.id,
                    e = err_text(&e)
                ))
            })?;
        }
        tx.commit().await.map_err(|e| {
            fail(format!(
                "failed to update server positions: failed to commit position update: {e}",
                e = err_text(&e)
            ))
        })?;
        let list = repo::user_servers(&mut conn, user).await.map_err(|e| {
            fail(format!(
                "failed to reload servers after reorder: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(json_array(list))
    }

    /// ServerService.LeaveServer.
    pub async fn leave_server(&self, server: &str, user: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let row = Self::server_row(&mut conn, server).await?;
        let owner_msg = "server owner cannot leave; transfer ownership first";
        if row.owner_id == user {
            return Err(GoError::new(Sentinel::Forbidden, owner_msg));
        }
        match leave_member(&mut conn, server, user).await {
            Ok(()) => {}
            Err(LeaveError::NotFound) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to remove member: not found",
                ));
            }
            Err(LeaveError::Owner) => {
                return Err(GoError::chain(
                    Sentinel::Forbidden,
                    format!("failed to remove member: forbidden: {owner_msg}"),
                ));
            }
            Err(LeaveError::Db(e)) => {
                return Err(fail(format!(
                    "failed to remove member: {e}",
                    e = err_text(&e)
                )));
            }
            Err(LeaveError::Wrapped(t)) => {
                return Err(fail(format!("failed to remove member: {t}")));
            }
        }
        // permInvalidator.InvalidateUser: the voice access recheck.
        drop(conn);
        crate::voice::permissions_invalidated(user).await;
        self.hub.membership_voice_cleanup(server, user);
        self.hub.to_server(server, "member_leave", || {
            Obj::new()
                .str("server_id", server)
                .str("user_id", user)
                .finish()
        });
        self.hub.to_user(user, "server_delete", || {
            Obj::new().str("id", server).finish()
        });
        self.hub.membership_removed(server, user);
        self.audit.emit(
            "service.server",
            crate::audit::Entry {
                server_id: server.to_string(),
                actor_user_id: Some(user.to_string()),
                target_user_id: Some(user.to_string()),
                event_type: "member_leave",
                ..Default::default()
            },
        );
        crate::logx::Rec::info("service.server", "user left server")
            .str("user_id", user)
            .str("server_id", server)
            .log();
        Ok(())
    }

    /// ServerService.DeleteServer.
    pub async fn delete_server(&self, server: &str, user: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let row = Self::server_row(&mut conn, server).await?;
        if row.owner_id != user {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "only the server owner can delete the server",
            ));
        }
        let file_urls = match server_file_urls(&mut conn, server).await {
            Ok(urls) => urls,
            Err(e) => {
                crate::logx::Rec::error(
                    "service.server",
                    "failed to fetch file urls before server delete",
                )
                .str("server_id", server)
                .err("err", &crate::logx::err_text(&e))
                .log();
                Vec::new()
            }
        };
        let mut tx = conn.begin().await.map_err(|e| {
            fail(format!(
                "failed to delete server: failed to begin transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        match delete_cascade(&mut tx, server).await {
            Ok(()) => {}
            Err(CascadeError::NotFound) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to delete server: failed to delete server: not found",
                ));
            }
            Err(CascadeError::Failed(t)) => {
                return Err(fail(format!(
                    "failed to delete server: failed to delete server: {t}"
                )));
            }
        }
        tx.commit().await.map_err(|e| {
            fail(format!(
                "failed to delete server: failed to commit transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        self.hub.to_server(server, "server_delete", || {
            Obj::new().str("id", server).finish()
        });
        self.hub.server_deleted(server);
        crate::uploads::remove_files_by_url(&self.upload_dir, &file_urls).await;
        crate::logx::Rec::info("service.server", "deleted server")
            .str("server_id", server)
            .str("user_id", user)
            .log();
        Ok(())
    }

    /// ServerService.GetLiveKitSettings.
    pub async fn livekit_settings(&self, server: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let row = Self::server_row(&mut conn, server).await?;
        let Some(instance) = row.livekit_instance_id else {
            return Err(GoError::new(
                Sentinel::NotFound,
                "this server has no LiveKit instance",
            ));
        };
        let found = livekit_instance(&mut conn, &instance).await.map_err(|e| {
            fail(format!(
                "failed to get livekit instance: failed to get livekit instance: {e}",
                e = err_text(&e)
            ))
        })?;
        let Some(inst) = found else {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to get livekit instance: not found",
            ));
        };
        Ok(Obj::new()
            .str("url", &inst.url)
            .bool("is_platform_managed", inst.is_platform_managed)
            .finish())
    }
}

/// models.UpdateServerRequest: None is a field the body left out or set
/// to `null`.
#[derive(Debug, Default)]
pub struct UpdateServer {
    pub is_community: Option<bool>,
    pub name: Option<String>,
    pub invite_required: Option<bool>,
    pub e2ee_enabled: Option<bool>,
    pub afk_timeout_minutes: Option<i64>,
    pub livekit_url: Option<String>,
    pub livekit_key: Option<String>,
    pub livekit_secret: Option<String>,
}

/// strings.TrimSpace(s) == "" for a set field.
fn blank(v: &Option<String>) -> bool {
    v.as_deref()
        .is_none_or(|s| s.trim_matches(char::is_whitespace).is_empty())
}

impl UpdateServer {
    fn has_livekit_update(&self) -> bool {
        self.livekit_url.is_some() || self.livekit_key.is_some() || self.livekit_secret.is_some()
    }

    /// UpdateServerRequest.Validate.
    fn validate(&self) -> Result<(), GoError> {
        if let Some(name) = &self.name {
            let len = name.chars().count();
            if !(1..=100).contains(&len) {
                return Err(bad_request(
                    "server name must be between 1 and 100 characters",
                ));
            }
            if crate::auth::validate::contains_steering_chars(name) {
                return Err(bad_request(
                    "server name contains disallowed control or formatting characters",
                ));
            }
        }
        if let Some(v) = self.afk_timeout_minutes
            && ![15, 30, 45, 60].contains(&v)
        {
            return Err(bad_request("afk_timeout_minutes must be 15, 30, 45, or 60"));
        }
        if self.has_livekit_update() {
            if blank(&self.livekit_url) {
                return Err(bad_request(
                    "livekit_url is required when updating LiveKit settings",
                ));
            }
            if blank(&self.livekit_key) {
                return Err(bad_request(
                    "livekit_key is required when updating LiveKit settings",
                ));
            }
            if blank(&self.livekit_secret) {
                return Err(bad_request(
                    "livekit_secret is required when updating LiveKit settings",
                ));
            }
        }
        Ok(())
    }
}

impl Servers {
    /// ServerService.UpdateServer. The server row is written before the
    /// LiveKit checks, so a refused credential change still keeps the
    /// other fields, as in Go.
    pub async fn update_server(&self, server: &str, req: UpdateServer) -> ServersResult<String> {
        req.validate()?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut row = Self::server_row(&mut conn, server).await?;
        if let Some(v) = &req.name {
            row.name = v.clone();
        }
        if let Some(v) = req.invite_required {
            row.invite_required = v;
        }
        if let Some(v) = req.is_community {
            row.is_community = v;
        }
        if let Some(v) = req.e2ee_enabled {
            row.e2ee_enabled = v;
        }
        if let Some(v) = req.afk_timeout_minutes {
            row.afk_timeout_minutes = v;
        }
        let done = sqlx::query(
            "UPDATE servers SET name = $1, icon_url = $2, invite_required = $3, e2ee_enabled = $4, \
             livekit_instance_id = $5, afk_timeout_minutes = $6, is_community = $7 WHERE id = $8",
        )
        .bind(&row.name)
        .bind(&row.icon_url)
        .bind(i64::from(row.invite_required))
        .bind(i64::from(row.e2ee_enabled))
        .bind(&row.livekit_instance_id)
        .bind(row.afk_timeout_minutes)
        .bind(i32::from(row.is_community))
        .bind(&row.id)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            fail(format!(
                "failed to update server: failed to update server: {e}",
                e = err_text(&e)
            ))
        })?;
        if done.rows_affected() == 0 {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to update server: not found",
            ));
        }
        if req.has_livekit_update() {
            let Some(instance_id) = &row.livekit_instance_id else {
                return Err(bad_request("this server has no LiveKit instance"));
            };
            let found = livekit_instance(&mut conn, instance_id)
                .await
                .map_err(|e| {
                    fail(format!(
                        "failed to get livekit instance: failed to get livekit instance: {e}",
                        e = err_text(&e)
                    ))
                })?;
            let Some(instance) = found else {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get livekit instance: not found",
                ));
            };
            if instance.is_platform_managed {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "cannot modify platform-managed LiveKit instance",
                ));
            }
            let key = crate::gocrypto::encrypt(
                req.livekit_key.as_deref().unwrap_or_default(),
                &self.encryption_key,
            );
            let secret = crate::gocrypto::encrypt(
                req.livekit_secret.as_deref().unwrap_or_default(),
                &self.encryption_key,
            );
            let done = sqlx::query(
                "UPDATE livekit_instances SET url = $1, api_key = $2, api_secret = $3 WHERE id = $4",
            )
            .bind(req.livekit_url.as_deref().unwrap_or_default())
            .bind(&key)
            .bind(&secret)
            .bind(instance_id)
            .execute(&mut *conn)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to update livekit instance: failed to update livekit instance: {e}", e = err_text(&e)))
            })?;
            if done.rows_affected() == 0 {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to update livekit instance: not found",
                ));
            }
            crate::logx::Rec::info("service.server", "livekit credentials updated")
                .str("server_id", server)
                .log();
        }
        let json = row.to_json();
        self.hub.to_server(server, "server_update", || json.clone());
        Ok(json)
    }
}

/// models.CreateServerRequest.
#[derive(Debug, Default)]
pub struct CreateServer {
    pub name: String,
    pub host_type: String,
    pub livekit_url: String,
    pub livekit_key: String,
    pub livekit_secret: String,
}

/// strings.TrimSpace.
fn trim(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

impl CreateServer {
    /// CreateServerRequest.Validate, trimming as it does.
    fn validate(&mut self) -> Result<(), GoError> {
        self.name = trim(&self.name);
        let len = self.name.chars().count();
        if !(1..=100).contains(&len) {
            return Err(bad_request(
                "server name must be between 1 and 100 characters",
            ));
        }
        if crate::auth::validate::contains_steering_chars(&self.name) {
            return Err(bad_request(
                "server name contains disallowed control or formatting characters",
            ));
        }
        if self.host_type != "mqvi_hosted" && self.host_type != "self_hosted" {
            return Err(bad_request(
                "host_type must be 'mqvi_hosted' or 'self_hosted'",
            ));
        }
        if self.host_type == "self_hosted" {
            self.livekit_url = trim(&self.livekit_url);
            self.livekit_key = trim(&self.livekit_key);
            self.livekit_secret = trim(&self.livekit_secret);
            if self.livekit_url.is_empty() {
                return Err(bad_request(
                    "livekit_url is required for self-hosted servers",
                ));
            }
            if self.livekit_key.is_empty() {
                return Err(bad_request(
                    "livekit_key is required for self-hosted servers",
                ));
            }
            if self.livekit_secret.is_empty() {
                return Err(bad_request(
                    "livekit_secret is required for self-hosted servers",
                ));
            }
        }
        Ok(())
    }
}

/// generateID: eight random bytes in hex.
fn generate_id() -> String {
    crate::auth::repo::random_hex(8)
}

/// Go's zero time.Time in Unix microseconds, which a failed created_at
/// read-back leaves in place.
const ZERO_MICROS: i64 = -62_135_596_800_000_000;

/// The everyone role's permissions: view, read, send, connect, speak,
/// soundboard and entrance sound.
const DEFAULT_PERMISSIONS: i64 =
    (1 << 12) | (1 << 11) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 16) | (1 << 21);

/// gameActivityMembershipAudience: the user's new-server audience, "none"
/// when the preferences cannot be read.
pub(super) async fn new_server_audience(db: &mut PgConnection, user: &str) -> &'static str {
    let row: sqlx::Result<Option<Option<String>>> =
        sqlx::query_scalar("SELECT data FROM user_preferences WHERE user_id = $1")
            .bind(user)
            .fetch_optional(db)
            .await;
    let data = match row {
        Ok(None) => "{}".to_string(),
        Ok(Some(Some(d))) => d,
        _ => return "none",
    };
    crate::users::prefs::filter(data.as_bytes())
        .and_then(|f| crate::users::prefs::game_activity_audience(f.as_bytes()))
        .unwrap_or("none")
}

/// sqliteLiveKitRepo.GetLeastLoadedPlatformInstance: None for no row or a
/// row Go cannot scan. Its query is kept whole: `ORDER BY server_count`
/// sorts by the column alias, the live count of servers on the instance,
/// not the stored counter, and ties fall in the table's physical order.
async fn least_loaded_platform_instance(db: &mut PgConnection) -> Option<String> {
    let row = sqlx::query(
        "SELECT livekit_instances.id, livekit_instances.url, livekit_instances.api_key, livekit_instances.api_secret, livekit_instances.is_platform_managed, \
         (SELECT COUNT(*) FROM servers WHERE livekit_instance_id = livekit_instances.id) AS server_count, \
         livekit_instances.max_servers, livekit_instances.hetzner_server_id, livekit_instances.created_at, \
         livekit_instances.priority, livekit_instances.monthly_quota_minutes, livekit_instances.quota_reset_day, livekit_instances.auto_switch_enabled, livekit_instances.switch_threshold_minutes \
         FROM livekit_instances \
         WHERE is_platform_managed = 1 \
           AND (max_servers = 0 OR (SELECT COUNT(*) FROM servers WHERE livekit_instance_id = livekit_instances.id) < max_servers) \
         ORDER BY server_count ASC \
         LIMIT 1",
    )
    .fetch_optional(db)
    .await
    .ok()??;
    go_bool(row.try_get(4).ok()?).ok()?;
    go_bool(row.try_get(12).ok()?).ok()?;
    row.try_get(0).ok()
}

/// The rows of a new server, inside the caller's transaction:
/// sqliteServerRepo.Create (with its created_at read back), the owner's
/// membership, the two roles and their assignment, the default categories
/// and channels and the audit channel.
async fn insert_server(
    db: &mut PgConnection,
    server: &mut repo::Server,
    audience: bool,
) -> Result<(), String> {
    let e =
        |what: &'static str| move |err: sqlx::Error| format!("{what}: {err}", err = err_text(&err));
    sqlx::query(
        "INSERT INTO servers (id, name, icon_url, owner_id, invite_required, e2ee_enabled, livekit_instance_id, is_community) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
    )
    .bind(&server.id)
    .bind(&server.name)
    .bind(&server.icon_url)
    .bind(&server.owner_id)
    .bind(0_i64)
    .bind(0_i64)
    .bind(&server.livekit_instance_id)
    .bind(0_i32)
    .execute(&mut *db)
    .await
    .map_err(e("failed to create server: failed to create server"))?;
    let created: sqlx::Result<i64> = sqlx::query_scalar(concat!(
        "SELECT ",
        crate::epoch_micros!("created_at"),
        " FROM servers WHERE id = $1"
    ))
    .bind(&server.id)
    .fetch_one(&mut *db)
    .await;
    if let Ok(c) = created {
        server.created_at = c;
    }
    let owner = server.owner_id.clone();
    let id = server.id.clone();
    sqlx::query(
        "INSERT INTO server_members (server_id,user_id,position,game_activity_audience) \
         VALUES ($1,$2,COALESCE((SELECT MAX(position) FROM server_members WHERE user_id=$2),-1)+1,$3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(&id)
    .bind(&owner)
    .bind(i32::from(audience))
    .execute(&mut *db)
    .await
    .map_err(e("failed to add owner as member: failed to add server member with activity snapshot"))?;
    let everyone = generate_id();
    let owner_role = generate_id();
    for (role, name, color, position, perms, is_default, is_owner, mentionable, what) in [
        (
            &everyone,
            "everyone",
            "#99AAB5",
            1_i64,
            DEFAULT_PERMISSIONS,
            1_i64,
            0_i64,
            1_i64,
            "failed to create default role: failed to create role",
        ),
        (
            &owner_role,
            "Owner",
            "#E74C3C",
            100,
            super::perm::ALL,
            0,
            1,
            0,
            "failed to create owner role: failed to create role",
        ),
    ] {
        sqlx::query(
            "INSERT INTO roles (id, server_id, name, color, position, permissions, is_default, is_owner, mentionable) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(role)
        .bind(&id)
        .bind(name)
        .bind(color)
        .bind(position)
        .bind(perms)
        .bind(is_default)
        .bind(is_owner)
        .bind(mentionable)
        .execute(&mut *db)
        .await
        .map_err(e(what))?;
    }
    for (role, what) in [
        (
            &everyone,
            "failed to assign default role to owner: failed to assign role to user",
        ),
        (
            &owner_role,
            "failed to assign owner role: failed to assign role to user",
        ),
    ] {
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id, server_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(&owner)
        .bind(role)
        .bind(&id)
        .execute(&mut *db)
        .await
        .map_err(e(what))?;
    }
    let text_category = generate_id();
    let voice_category = generate_id();
    for (cat, name, position, what) in [
        (
            &text_category,
            "Text Channels",
            0_i64,
            "failed to create text category: failed to create category",
        ),
        (
            &voice_category,
            "Voice Channels",
            1,
            "failed to create voice category: failed to create category",
        ),
    ] {
        sqlx::query(
            "INSERT INTO categories (id, server_id, name, position) VALUES ($1, $2, $3, $4)",
        )
        .bind(cat)
        .bind(&id)
        .bind(name)
        .bind(position)
        .execute(&mut *db)
        .await
        .map_err(e(what))?;
    }
    for (name, kind, category, position, bitrate, what) in [
        (
            "general",
            "text",
            Some(&text_category),
            0_i64,
            0_i64,
            "failed to create default text channel: failed to create channel",
        ),
        (
            "General",
            "voice",
            Some(&voice_category),
            0,
            384_000,
            "failed to create default voice channel: failed to create channel",
        ),
        (
            "denetim",
            "audit",
            None,
            9999,
            0,
            "failed to create audit channel: failed to create channel",
        ),
    ] {
        sqlx::query(
            "INSERT INTO channels (id, server_id, name, type, category_id, topic, position, user_limit, bitrate, parent_channel_id, starter_message_id, archived_at) \
             VALUES ($1, $2, $3, $4, $5, NULL, $6, 0, $7, NULL, NULL, NULL)",
        )
        .bind(generate_id())
        .bind(&id)
        .bind(name)
        .bind(kind)
        .bind(category)
        .bind(position)
        .bind(bitrate)
        .execute(&mut *db)
        .await
        .map_err(e(what))?;
    }
    Ok(())
}

/// CountOwnedMqviHostedServers.
async fn owned_managed_servers(db: &mut PgConnection, owner: &str) -> ServersResult<i64> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM servers s JOIN livekit_instances li ON s.livekit_instance_id = li.id \
         WHERE s.owner_id = $1 AND li.is_platform_managed = 1",
    )
    .bind(owner)
    .fetch_one(db)
    .await
    .map_err(|e| {
        fail(format!(
            "failed to count owned servers: {e}",
            e = err_text(&e)
        ))
    })
}

impl Servers {
    /// ServerService.CreateServer.
    pub async fn create_server(
        &self,
        owner_id: &str,
        mut req: CreateServer,
    ) -> ServersResult<String> {
        req.validate()?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        if req.host_type == "mqvi_hosted" {
            // Go reads the users row here (userRepo.GetByID, no cache in
            // front): the request's user can be the 30 s identity-cache copy,
            // and the one-managed-server quota must see the current flag.
            let admin = match crate::auth::repo::user_by_id(&mut conn, owner_id).await {
                Ok(Some(user)) => user.is_platform_admin,
                Ok(None) => {
                    return Err(GoError::chain(
                        Sentinel::NotFound,
                        "failed to get user: not found",
                    ));
                }
                Err(e) => {
                    return Err(fail(format!(
                        "failed to get user: failed to get user by id: {e}",
                        e = err_text(&e)
                    )));
                }
            };
            if !admin && owned_managed_servers(&mut conn, owner_id).await? >= 1 {
                return Err(bad_request(
                    "you can only own 1 mqvi-hosted server, you can create unlimited self-hosted servers",
                ));
            }
        }
        let mut instance = None;
        if req.host_type == "self_hosted" {
            let id = generate_id();
            let key = crate::gocrypto::encrypt(&req.livekit_key, &self.encryption_key);
            let secret = crate::gocrypto::encrypt(&req.livekit_secret, &self.encryption_key);
            sqlx::query(
                "INSERT INTO livekit_instances (id, url, api_key, api_secret, is_platform_managed, \
                 server_count, max_servers, hetzner_server_id, priority, monthly_quota_minutes, quota_reset_day, \
                 auto_switch_enabled, switch_threshold_minutes) \
                 VALUES ($1, $2, $3, $4, 0, 1, 0, '', 100, 5000, 1, 0, 20)",
            )
            .bind(&id)
            .bind(&req.livekit_url)
            .bind(&key)
            .bind(&secret)
            .execute(&mut *conn)
            .await
            .map_err(|e| fail(format!("failed to create livekit instance: failed to create livekit instance: {e}", e = err_text(&e))))?;
            sqlx::query("SELECT created_at FROM livekit_instances WHERE id = $1")
                .bind(&id)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| {
                    fail(format!(
                        "failed to create livekit instance: failed to create livekit instance: {e}",
                        e = err_text(&e)
                    ))
                })?;
            instance = Some(id);
        } else {
            match least_loaded_platform_instance(&mut conn).await {
                None => {
                    crate::logx::Rec::warn(
                        "service.server",
                        "no platform livekit instance available, creating server without voice",
                    )
                    .err("err", "not found")
                    .log();
                }
                Some(id) => {
                    let done = sqlx::query(
                        "UPDATE livekit_instances SET server_count = server_count + 1 WHERE id = $1",
                    )
                    .bind(&id)
                    .execute(&mut *conn)
                    .await
                    .map_err(|e| fail(format!("failed to increment server count: {e}", e = err_text(&e))))?;
                    if done.rows_affected() == 0 {
                        return Err(GoError::chain(
                            Sentinel::NotFound,
                            "failed to increment server count: not found",
                        ));
                    }
                    instance = Some(id);
                }
            }
        }
        // gameActivityMembershipAllowed with one member after the create.
        let audience = matches!(
            new_server_audience(&mut conn, owner_id).await,
            "all" | "small"
        );
        let mut server = repo::Server {
            id: generate_id(),
            name: req.name,
            icon_url: None,
            owner_id: owner_id.to_string(),
            invite_required: false,
            is_community: false,
            e2ee_enabled: false,
            livekit_instance_id: instance,
            afk_timeout_minutes: 0,
            created_at: ZERO_MICROS,
        };
        let mut tx = conn.begin().await.map_err(|e| {
            fail(format!(
                "failed to create server (transaction): failed to begin transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        if let Err(t) = insert_server(&mut tx, &mut server, audience).await {
            return Err(fail(format!("failed to create server (transaction): {t}")));
        }
        tx.commit().await.map_err(|e| {
            fail(format!(
                "failed to create server (transaction): failed to commit transaction: {e}",
                e = err_text(&e)
            ))
        })?;
        self.hub.membership_added(&server.id, owner_id);
        self.hub.to_user(owner_id, "preferences_changed", || {
            Obj::new().str("user_id", owner_id).finish()
        });
        self.hub.to_user(owner_id, "server_create", || {
            server_list_item(&server, audience)
        });
        crate::logx::Rec::info("service.server", "created server")
            .str("server_id", &server.id)
            .str("name", &server.name)
            .str("owner_id", owner_id)
            .str("host_type", &req.host_type)
            .log();
        Ok(server.to_json())
    }
}

/// joinServerTx: the server row lock and member count that fix the
/// activity snapshot, the membership and the default role, in one
/// transaction. Err(None) is the lock finding no server.
async fn join_tx(
    db: &mut PgConnection,
    server: &str,
    user: &str,
    default_role: Option<&str>,
    audience: &str,
) -> Result<(), Option<String>> {
    let mut tx = db.begin().await.map_err(|e| Some(err_text(&e)))?;
    let locked = sqlx::query("UPDATE servers SET id=id WHERE id=$1")
        .bind(server)
        .execute(&mut *tx)
        .await
        .map_err(|e| Some(err_text(&e)))?;
    if locked.rows_affected() == 0 {
        return Err(None);
    }
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM server_members WHERE server_id=$1")
        .bind(server)
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| Some(err_text(&e)))?;
    let allowed = match audience {
        "all" => true,
        "small" => count < 200,
        _ => false,
    };
    sqlx::query(
        "INSERT INTO server_members (server_id,user_id,position,game_activity_audience) \
         VALUES ($1,$2,COALESCE((SELECT MAX(position) FROM server_members WHERE user_id=$2),-1)+1,$3) \
         ON CONFLICT DO NOTHING",
    )
    .bind(server)
    .bind(user)
    .bind(i32::from(allowed))
    .execute(&mut *tx)
    .await
    .map_err(|e| Some(format!("failed to add member: {e}", e = err_text(&e))))?;
    if let Some(role) = default_role {
        sqlx::query(
            "INSERT INTO user_roles (user_id, role_id, server_id) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(role)
        .bind(server)
        .execute(&mut *tx)
        .await
        .map_err(|e| Some(format!("failed to assign default role: {e}", e = err_text(&e))))?;
    }
    tx.commit().await.map_err(|e| Some(err_text(&e)))?;
    Ok(())
}

impl Servers {
    /// ServerService.JoinServer.
    pub async fn join_server(&self, user: &str, code: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let invalid = || GoError::new(Sentinel::BadRequest, "invalid invite code");
        let invite = match super::invites::invite_by_code(&mut conn, code).await {
            Ok(Some(i)) => i,
            _ => return Err(invalid()),
        };
        let now = crate::gotime::now_nanos() / 1000;
        if invite.expires_at.is_some_and(|e| now > i128::from(e)) {
            return Err(bad_request("invite code has expired"));
        }
        if invite.max_uses > 0 && invite.uses >= invite.max_uses {
            return Err(bad_request("invite code has reached max uses"));
        }
        let server = invite.server_id;
        if repo::is_member(&mut conn, &server, user)
            .await
            .map_err(|e| fail(format!("failed to check membership: {e}", e = err_text(&e))))?
        {
            return Err(bad_request("already a member of this server"));
        }
        let banned = sqlx::query(
            "SELECT 1 FROM bans WHERE server_id = $1 AND user_id = $2 \
             AND (expires_at IS NULL OR expires_at > CURRENT_TIMESTAMP) LIMIT 1",
        )
        .bind(&server)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to check ban status: {e}", e = err_text(&e))))?;
        if banned.is_some() {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "you are banned from this server",
            ));
        }
        // A missing or unreadable default role is logged and the join goes on
        // without a role, as in Go.
        let default_role = match sqlx::query(
            "SELECT id, server_id, name, color, position, permissions, is_default, is_owner, mentionable, \
             (EXTRACT(EPOCH FROM created_at) * 1000000)::bigint \
             FROM roles WHERE server_id = $1 AND is_default = 1 LIMIT 1",
        )
        .bind(&server)
        .fetch_optional(&mut *conn)
        .await
        .map(|row| row.map(|r| repo::Role::from_row(&r)))
        {
            Ok(Some(Ok(role))) => Some(role.id),
            other => {
                let why = match other {
                    Ok(None) => "not found".to_string(),
                    Ok(Some(Err(e))) | Err(e) => err_text(&e),
                    Ok(Some(Ok(_))) => unreachable!(),
                };
                crate::logx::Rec::error("service.server", "failed to get default role for server")
                    .str("server_id", &server)
                    .err("err", &why)
                    .log();
                None
            }
        };
        let audience = new_server_audience(&mut conn, user).await;
        match join_tx(&mut conn, &server, user, default_role.as_deref(), audience).await {
            Ok(()) => {}
            Err(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to lock server for game activity audience snapshot: not found",
                ));
            }
            Err(Some(t)) => return Err(fail(t)),
        }
        // permInvalidator.InvalidateUser: the voice access recheck.
        drop(conn);
        crate::voice::permissions_invalidated(user).await;
        self.hub.membership_added(&server, user);
        let unmarked = |e: &sqlx::Error| {
            crate::logx::Rec::error("service.server", "failed to mark invite used")
                .str("server_id", &server)
                .err("err", &crate::logx::err_text(e))
                .log();
        };
        // Without a connection both statements fail; only GetByID's error
        // is the answer (server_service_membership.go:124-131).
        let mut conn = self.pool.acquire().await.map_err(|e| {
            unmarked(&e);
            fail(format!("failed to get server: {e}", e = err_text(&e)))
        })?;
        if let Err(e) = sqlx::query("UPDATE invites SET uses = uses + 1 WHERE code = $1")
            .bind(code)
            .execute(&mut *conn)
            .await
        {
            unmarked(&e);
        }
        let row = match repo::server_by_id(&mut conn, &server).await {
            Ok(Some(r)) => r,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get server: not found",
                ));
            }
            Err(e) => return Err(internal(e)),
        };
        let snapshot: Option<Option<i32>> = sqlx::query_scalar(
            "SELECT game_activity_audience FROM server_members WHERE server_id=$1 AND user_id=$2",
        )
        .bind(&server)
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
        .unwrap_or(None);
        let audience_snapshot = snapshot.flatten() == Some(1);
        self.hub.to_user(user, "preferences_changed", || {
            Obj::new().str("user_id", user).finish()
        });
        self.hub.to_user(user, "server_create", || {
            server_list_item(&row, audience_snapshot)
        });
        self.hub.member_joined(&server, user);
        self.audit.emit(
            "service.server",
            crate::audit::Entry {
                server_id: server.clone(),
                actor_user_id: Some(user.to_string()),
                target_user_id: Some(user.to_string()),
                event_type: "member_join",
                ..Default::default()
            },
        );
        crate::logx::Rec::info("service.server", "user joined server via invite")
            .str("user_id", user)
            .str("server_id", &server)
            .log();
        Ok(row.to_json())
    }
}

/// models.ServerListItem as json.Marshal writes it.
pub(super) fn server_list_item(server: &repo::Server, audience: bool) -> String {
    let mut o = Obj::new()
        .str("id", &server.id)
        .str("name", &server.name)
        .opt_str("icon_url", server.icon_url.as_deref());
    if audience {
        o = o.bool("game_activity_audience", true);
    }
    o.finish()
}

/// The models.LiveKitInstance fields the server endpoints use.
pub(super) struct LiveKitInstance {
    pub url: String,
    pub is_platform_managed: bool,
}

/// sqliteLiveKitRepo.GetByID: every column scanned as scanInstance does,
/// so a value Go cannot scan is an error here too.
pub(super) async fn livekit_instance(
    db: &mut PgConnection,
    id: &str,
) -> sqlx::Result<Option<LiveKitInstance>> {
    let row = sqlx::query(
        "SELECT url, is_platform_managed, auto_switch_enabled \
         FROM livekit_instances WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(db)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    // auto_switch_enabled is scanned into a bool as well.
    go_bool(row.try_get(2)?)?;
    Ok(Some(LiveKitInstance {
        url: row.try_get(0)?,
        is_platform_managed: go_bool(row.try_get(1)?)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, position: i64) -> PositionUpdate {
        PositionUpdate {
            id: id.to_string(),
            position,
            category_id: None,
        }
    }

    #[test]
    fn reorder_validation_matches_go() {
        let msg = |items: &[PositionUpdate]| validate_reorder(items).unwrap_err().message();
        assert_eq!(msg(&[]), "bad request: items cannot be empty");
        assert_eq!(msg(&[item("", 0)]), "bad request: item id cannot be empty");
        assert_eq!(
            msg(&[item("a", -1)]),
            "bad request: position cannot be negative"
        );
        assert_eq!(
            msg(&[item("a", 0), item("a", 1)]),
            "bad request: duplicate server id: a"
        );
        assert!(validate_reorder(&[item("a", 0), item("b", 0)]).is_ok());
    }
}
