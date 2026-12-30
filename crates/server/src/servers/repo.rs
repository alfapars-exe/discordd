//! The reads of repository/sqlite_server.go, sqlite_role.go,
//! sqlite_category.go, sqlite_channel.go and sqlite_channel_permission.go,
//! with database/sql's scan rules: a NULL into a string, int or time.Time is
//! an error, and a BIGINT becomes a bool only from 0 or 1.

use crate::auth::user::go_bool;
use crate::db::wrap;
use crate::epoch_micros;
use crate::goresp::{Obj, json_string};
use crate::gotime::rfc3339_nano;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

type DbResult<T> = Result<T, sqlx::Error>;

/// A NULL where Go scans into a plain value.
fn required<T>(v: Option<T>, what: &str) -> DbResult<T> {
    v.ok_or_else(|| sqlx::Error::Decode(format!("converting NULL {what} is unsupported").into()))
}

fn time_json(micros: i64) -> String {
    format!("\"{}\"", rfc3339_nano(micros))
}

fn opt_time_json(micros: Option<i64>) -> String {
    micros.map_or_else(|| "null".to_string(), time_json)
}

// ---------------------------------------------------------------- servers

/// models.Server.
#[derive(Debug, Clone)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub icon_url: Option<String>,
    pub owner_id: String,
    pub invite_required: bool,
    pub is_community: bool,
    pub e2ee_enabled: bool,
    pub livekit_instance_id: Option<String>,
    pub afk_timeout_minutes: i64,
    pub created_at: i64,
}

impl Server {
    pub fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("name", &self.name)
            .opt_str("icon_url", self.icon_url.as_deref())
            .str("owner_id", &self.owner_id)
            .bool("invite_required", self.invite_required)
            .bool("is_community", self.is_community)
            .bool("e2ee_enabled", self.e2ee_enabled);
        if let Some(id) = &self.livekit_instance_id {
            o = o.str("livekit_instance_id", id);
        }
        o.raw("afk_timeout_minutes", &self.afk_timeout_minutes.to_string())
            .raw("created_at", &time_json(self.created_at))
            .finish()
    }
}

/// sqliteServerRepo.GetByID: None is pkg.ErrNotFound.
pub async fn server_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Server>> {
    let sql = concat!(
        "SELECT id, name, icon_url, owner_id, invite_required, e2ee_enabled, livekit_instance_id, ",
        "afk_timeout_minutes, ",
        epoch_micros!("created_at"),
        ", is_community FROM servers WHERE id = $1"
    );
    let Some(row) = sqlx::query(sql)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get server"))?
    else {
        return Ok(None);
    };
    Ok(Some(Server {
        id: row.try_get(0)?,
        name: row.try_get(1)?,
        icon_url: row.try_get(2)?,
        owner_id: row.try_get(3)?,
        invite_required: go_bool(row.try_get(4)?)?,
        e2ee_enabled: go_bool(row.try_get(5)?)?,
        livekit_instance_id: row.try_get(6)?,
        afk_timeout_minutes: row.try_get(7)?,
        created_at: row.try_get(8)?,
        is_community: go_bool(i64::from(row.try_get::<i32, _>(9)?))?,
    }))
}

/// models.ServerListItem, as json.Marshal writes it.
pub fn server_list_item_json(row: &PgRow) -> DbResult<String> {
    let id: String = row.try_get(0)?;
    let name: String = row.try_get(1)?;
    let icon: Option<String> = row.try_get(2)?;
    let audience: i32 = row.try_get(3)?;
    let mut o = Obj::new()
        .str("id", &id)
        .str("name", &name)
        .opt_str("icon_url", icon.as_deref());
    if audience == 1 {
        o = o.bool("game_activity_audience", true);
    }
    Ok(o.finish())
}

/// sqliteServerRepo.GetUserServers as JSON items, in its order.
pub async fn user_servers(db: &mut PgConnection, user_id: &str) -> DbResult<Vec<String>> {
    let rows = sqlx::query(
        "SELECT s.id, s.name, s.icon_url, COALESCE(sm.game_activity_audience, 0) \
         FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
         WHERE sm.user_id = $1 ORDER BY sm.position ASC, sm.joined_at ASC",
    )
    .bind(user_id)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get user servers"))?;
    rows.iter().map(server_list_item_json).collect()
}

/// sqliteServerRepo.IsMember.
pub async fn is_member(db: &mut PgConnection, server_id: &str, user_id: &str) -> DbResult<bool> {
    let row =
        sqlx::query("SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2 LIMIT 1")
            .bind(server_id)
            .bind(user_id)
            .fetch_optional(db)
            .await
            .map_err(wrap("failed to check server membership"))?;
    Ok(row.is_some())
}

// ---------------------------------------------------------------- roles

/// models.Role.
#[derive(Debug, Clone)]
pub struct Role {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub color: String,
    pub position: i64,
    pub permissions: i64,
    pub is_default: bool,
    pub is_owner: bool,
    pub mentionable: bool,
    /// None is Go's zero time (a create whose read-back failed).
    pub created_at: Option<i64>,
}

macro_rules! role_columns {
    ($prefix:literal) => {
        concat!(
            $prefix,
            "id, ",
            $prefix,
            "server_id, ",
            $prefix,
            "name, ",
            $prefix,
            "color, ",
            $prefix,
            "position, ",
            $prefix,
            "permissions, ",
            $prefix,
            "is_default, ",
            $prefix,
            "is_owner, ",
            $prefix,
            "mentionable, ",
            "(EXTRACT(EPOCH FROM ",
            $prefix,
            "created_at) * 1000000)::bigint"
        )
    };
}

impl Role {
    pub fn from_row(row: &PgRow) -> DbResult<Role> {
        Self::from_row_at(row, 0)
    }

    /// The role columns starting at index `at`.
    pub fn from_row_at(row: &PgRow, at: usize) -> DbResult<Role> {
        Ok(Role {
            id: row.try_get(at)?,
            server_id: required(row.try_get(at + 1)?, "server_id")?,
            name: row.try_get(at + 2)?,
            color: required(row.try_get(at + 3)?, "color")?,
            position: row.try_get(at + 4)?,
            permissions: row.try_get(at + 5)?,
            is_default: go_bool(row.try_get(at + 6)?)?,
            is_owner: go_bool(row.try_get(at + 7)?)?,
            mentionable: go_bool(row.try_get(at + 8)?)?,
            created_at: Some(required(row.try_get(at + 9)?, "created_at")?),
        })
    }

    pub fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("name", &self.name)
            .str("color", &self.color)
            .raw("position", &self.position.to_string())
            .raw("permissions", &self.permissions.to_string())
            .bool("is_default", self.is_default)
            .bool("is_owner", self.is_owner)
            .bool("mentionable", self.mentionable)
            .raw(
                "created_at",
                &self
                    .created_at
                    .map_or_else(|| "\"0001-01-01T00:00:00Z\"".to_string(), time_json),
            )
            .finish()
    }
}

/// sqliteRoleRepo.GetAllByServer.
pub async fn roles_by_server(db: &mut PgConnection, server_id: &str) -> DbResult<Vec<Role>> {
    let sql = concat!(
        "SELECT ",
        role_columns!(""),
        " FROM roles WHERE server_id = $1 ORDER BY position DESC"
    );
    let rows = sqlx::query(sql)
        .bind(server_id)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get roles by server"))?;
    rows.iter().map(Role::from_row).collect()
}

/// sqliteRoleRepo.GetByUserIDAndServer.
pub async fn member_roles(
    db: &mut PgConnection,
    user_id: &str,
    server_id: &str,
) -> DbResult<Vec<Role>> {
    let sql = concat!(
        "SELECT ",
        role_columns!("r."),
        " FROM roles r INNER JOIN user_roles ur ON r.id = ur.role_id \
         WHERE ur.user_id = $1 AND ur.server_id = $2 ORDER BY r.position DESC"
    );
    let rows = sqlx::query(sql)
        .bind(user_id)
        .bind(server_id)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get roles by user and server"))?;
    rows.iter().map(Role::from_row).collect()
}

/// One row of sqliteChannelPermRepo.GetByRoles: (channel, allow, deny).
pub async fn overrides_by_roles(
    db: &mut PgConnection,
    role_ids: &[String],
) -> DbResult<Vec<(String, i64, i64)>> {
    if role_ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_as(
        "SELECT channel_id, allow, deny FROM channel_permissions WHERE role_id = ANY($1)",
    )
    .bind(role_ids)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get channel permissions by roles"))
}

// ---------------------------------------------------------------- categories and channels

/// models.Category.
#[derive(Debug, Clone)]
pub struct Category {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub position: i64,
    /// None is Go's zero time (the uncategorized group).
    pub created_at: Option<i64>,
}

impl Category {
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("name", &self.name)
            .raw("position", &self.position.to_string())
            .raw(
                "created_at",
                &self
                    .created_at
                    .map_or_else(|| "\"0001-01-01T00:00:00Z\"".to_string(), time_json),
            )
            .finish()
    }
}

/// sqliteCategoryRepo.GetAllByServer.
pub async fn categories_by_server(
    db: &mut PgConnection,
    server_id: &str,
) -> DbResult<Vec<Category>> {
    let sql = concat!(
        "SELECT id, server_id, name, position, ",
        epoch_micros!("created_at"),
        " FROM categories WHERE server_id = $1 ORDER BY position ASC"
    );
    let rows = sqlx::query(sql)
        .bind(server_id)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get categories by server"))?;
    rows.iter().map(category_row).collect()
}

fn category_row(row: &PgRow) -> DbResult<Category> {
    Ok(Category {
        id: row.try_get(0)?,
        server_id: required(row.try_get(1)?, "server_id")?,
        name: row.try_get(2)?,
        position: row.try_get(3)?,
        created_at: Some(required(row.try_get(4)?, "created_at")?),
    })
}

/// sqliteCategoryRepo.GetByID: None for no row.
pub async fn category_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Category>> {
    let sql = concat!(
        "SELECT id, server_id, name, position, ",
        epoch_micros!("created_at"),
        " FROM categories WHERE id = $1"
    );
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get category by id"))?;
    row.as_ref().map(category_row).transpose()
}

/// sqliteCategoryRepo.GetMaxPosition.
pub async fn category_max_position(db: &mut PgConnection, server_id: &str) -> DbResult<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(position), -1) FROM categories WHERE server_id = $1")
        .bind(server_id)
        .fetch_one(db)
        .await
        .map_err(wrap("failed to get max category position"))
}

/// sqliteCategoryRepo.Create, with its best-effort read-back of the
/// database's created_at (a failed read leaves Go's zero time).
pub async fn create_category(db: &mut PgConnection, category: &mut Category) -> DbResult<()> {
    sqlx::query("INSERT INTO categories (id, server_id, name, position) VALUES ($1, $2, $3, $4)")
        .bind(&category.id)
        .bind(&category.server_id)
        .bind(&category.name)
        .bind(category.position)
        .execute(&mut *db)
        .await
        .map_err(wrap("failed to create category"))?;
    let sql = concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM categories WHERE id = $1"
    );
    category.created_at = sqlx::query_scalar::<_, Option<i64>>(sql)
        .bind(&category.id)
        .fetch_one(db)
        .await
        .ok()
        .flatten();
    Ok(())
}

/// sqliteCategoryRepo.Update: false when no row changed.
pub async fn rename_category(db: &mut PgConnection, id: &str, name: &str) -> DbResult<bool> {
    let done = sqlx::query("UPDATE categories SET name = $1 WHERE id = $2")
        .bind(name)
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to update category"))?;
    Ok(done.rows_affected() > 0)
}

/// sqliteCategoryRepo.Delete: false when no row went.
pub async fn delete_category(db: &mut PgConnection, id: &str) -> DbResult<bool> {
    let done = sqlx::query("DELETE FROM categories WHERE id = $1")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete category"))?;
    Ok(done.rows_affected() > 0)
}

/// sqliteCategoryRepo.UpdatePositions in one transaction: the id of the
/// first item that matched no row (everything rolled back), else None.
pub async fn category_positions(
    db: &mut PgConnection,
    items: &[super::positions::PositionUpdate],
) -> DbResult<Option<String>> {
    use sqlx::Connection;
    let mut tx = db.begin().await?;
    for item in items {
        let done = sqlx::query("UPDATE categories SET position = $1 WHERE id = $2")
            .bind(item.position)
            .bind(&item.id)
            .execute(&mut *tx)
            .await
            .map_err(wrap(format!(
                "failed to update position for category {}",
                item.id
            )))?;
        if done.rows_affected() == 0 {
            return Ok(Some(item.id.clone()));
        }
    }
    tx.commit().await?;
    Ok(None)
}

/// models.Channel.
#[derive(Debug, Clone)]
pub struct Channel {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub kind: String,
    pub category_id: Option<String>,
    pub topic: Option<String>,
    pub position: i64,
    pub user_limit: i64,
    pub bitrate: i64,
    /// None is Go's zero time (a create whose read-back failed).
    pub created_at: Option<i64>,
    pub parent_channel_id: Option<String>,
    pub starter_message_id: Option<String>,
    pub archived_at: Option<i64>,
}

impl Channel {
    /// json.Marshal with the request-scoped EffectivePermissions (omitempty
    /// pointer) and ReplyCount, which the list query reads as 0 (omitted).
    pub fn to_json(&self, effective_permissions: Option<i64>) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("name", &self.name)
            .str("type", &self.kind)
            .opt_str("category_id", self.category_id.as_deref())
            .opt_str("topic", self.topic.as_deref())
            .raw("position", &self.position.to_string())
            .raw("user_limit", &self.user_limit.to_string())
            .raw("bitrate", &self.bitrate.to_string())
            .raw(
                "created_at",
                &self
                    .created_at
                    .map_or_else(|| "\"0001-01-01T00:00:00Z\"".to_string(), time_json),
            );
        if let Some(p) = &self.parent_channel_id {
            o = o.raw("parent_channel_id", &json_string(p));
        }
        if let Some(m) = &self.starter_message_id {
            o = o.raw("starter_message_id", &json_string(m));
        }
        if self.archived_at.is_some() {
            o = o.raw("archived_at", &opt_time_json(self.archived_at));
        }
        if let Some(p) = effective_permissions {
            o = o.raw("effective_permissions", &p.to_string());
        }
        o.finish()
    }
}

/// sqliteChannelRepo.GetAllByServer (threads excluded).
pub async fn channels_by_server(db: &mut PgConnection, server_id: &str) -> DbResult<Vec<Channel>> {
    let sql = concat!(
        "SELECT id, server_id, name, type, category_id, topic, position, user_limit, bitrate, ",
        epoch_micros!("created_at"),
        ", parent_channel_id, starter_message_id, ",
        epoch_micros!("archived_at"),
        " FROM channels WHERE server_id = $1 AND type <> 'thread' ORDER BY position ASC"
    );
    let rows = sqlx::query(sql)
        .bind(server_id)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get channels by server"))?;
    rows.iter().map(channel_row).collect()
}

/// scanChannel.
fn channel_row(row: &PgRow) -> DbResult<Channel> {
    Ok(Channel {
        id: row.try_get(0)?,
        server_id: required(row.try_get(1)?, "server_id")?,
        name: row.try_get(2)?,
        kind: row.try_get(3)?,
        category_id: row.try_get(4)?,
        topic: row.try_get(5)?,
        position: row.try_get(6)?,
        user_limit: required(row.try_get(7)?, "user_limit")?,
        bitrate: required(row.try_get(8)?, "bitrate")?,
        created_at: Some(required(row.try_get(9)?, "created_at")?),
        parent_channel_id: row.try_get(10)?,
        starter_message_id: row.try_get(11)?,
        archived_at: row.try_get(12)?,
    })
}

/// sqliteChannelRepo.GetByID: None for no row.
pub async fn channel_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Channel>> {
    let sql = concat!(
        "SELECT id, server_id, name, type, category_id, topic, position, user_limit, bitrate, ",
        epoch_micros!("created_at"),
        ", parent_channel_id, starter_message_id, ",
        epoch_micros!("archived_at"),
        " FROM channels WHERE id = $1"
    );
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get channel by id"))?;
    row.as_ref().map(channel_row).transpose()
}

/// sqliteChannelRepo.GetMaxPosition: by category id, so "" (uncategorized)
/// matches no row and gives -1.
pub async fn channel_max_position(db: &mut PgConnection, category_id: &str) -> DbResult<i64> {
    sqlx::query_scalar("SELECT COALESCE(MAX(position), -1) FROM channels WHERE category_id = $1")
        .bind(category_id)
        .fetch_one(db)
        .await
        .map_err(wrap("failed to get max channel position"))
}

/// sqliteChannelRepo.Create, with the best-effort created_at read-back.
pub async fn create_channel(db: &mut PgConnection, channel: &mut Channel) -> DbResult<()> {
    sqlx::query(concat!(
        "INSERT INTO channels (id, server_id, name, type, category_id, topic, position, user_limit, ",
        "bitrate, parent_channel_id, starter_message_id, archived_at) ",
        "VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, NULL)"
    ))
    .bind(&channel.id)
    .bind(&channel.server_id)
    .bind(&channel.name)
    .bind(&channel.kind)
    .bind(&channel.category_id)
    .bind(&channel.topic)
    .bind(channel.position)
    .bind(channel.user_limit)
    .bind(channel.bitrate)
    .bind(&channel.parent_channel_id)
    .bind(&channel.starter_message_id)
    .execute(&mut *db)
    .await.map_err(wrap("failed to create channel"))?;
    let sql = concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM channels WHERE id = $1"
    );
    channel.created_at = sqlx::query_scalar::<_, Option<i64>>(sql)
        .bind(&channel.id)
        .fetch_one(db)
        .await
        .ok()
        .flatten();
    Ok(())
}

/// sqliteChannelRepo.Update: name, topic and category only. false when no
/// row changed.
pub async fn update_channel(db: &mut PgConnection, channel: &Channel) -> DbResult<bool> {
    let done =
        sqlx::query("UPDATE channels SET name = $1, topic = $2, category_id = $3 WHERE id = $4")
            .bind(&channel.name)
            .bind(&channel.topic)
            .bind(&channel.category_id)
            .bind(&channel.id)
            .execute(db)
            .await
            .map_err(wrap("failed to update channel"))?;
    Ok(done.rows_affected() > 0)
}

/// sqliteChannelRepo.GetFileURLsByChannelID.
pub async fn channel_file_urls(db: &mut PgConnection, channel_id: &str) -> DbResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT file_url FROM attachments WHERE message_id IN (SELECT id FROM messages WHERE channel_id = $1)",
    )
    .bind(channel_id)
    .fetch_all(db)
    .await.map_err(wrap("failed to get file urls by channel id"))
}

/// sqliteChannelRepo.Delete: saved references and the entrance switch
/// first, then the row. false when no row went.
pub async fn delete_channel(db: &mut PgConnection, id: &str) -> DbResult<bool> {
    sqlx::query("DELETE FROM saved_messages WHERE message_id IN (SELECT id FROM messages WHERE channel_id = $1)")
        .bind(id)
        .execute(&mut *db)
        .await.map_err(wrap("failed to delete saved references for channel"))?;
    sqlx::query("DELETE FROM channel_entrance_disabled WHERE channel_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(wrap("failed to delete entrance settings for channel"))?;
    let done = sqlx::query("DELETE FROM channels WHERE id = $1")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete channel"))?;
    Ok(done.rows_affected() > 0)
}

/// sqliteNotificationRepo.DeleteByChannelID.
pub async fn delete_channel_notifications(db: &mut PgConnection, channel_id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM channel_message_notification_jobs WHERE channel_id = $1")
        .bind(channel_id)
        .execute(&mut *db)
        .await
        .map_err(wrap("failed to delete channel notification jobs"))?;
    sqlx::query("DELETE FROM notifications WHERE channel_id = $1")
        .bind(channel_id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete notifications for channel"))?;
    Ok(())
}

/// sqliteChannelRepo.UpdatePositions in one transaction; a category id
/// moves the channel too ("" to uncategorized). The id of the first item
/// that matched no row (everything rolled back), else None.
pub async fn channel_positions(
    db: &mut PgConnection,
    items: &[super::positions::PositionUpdate],
) -> DbResult<Option<String>> {
    use sqlx::Connection;
    let mut tx = db.begin().await?;
    for item in items {
        let done = match &item.category_id {
            Some(cat) => {
                sqlx::query("UPDATE channels SET position = $1, category_id = $2 WHERE id = $3")
                    .bind(item.position)
                    .bind((!cat.is_empty()).then_some(cat.as_str()))
                    .bind(&item.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(wrap(format!(
                        "failed to update position for channel {}",
                        item.id
                    )))?
            }
            None => sqlx::query("UPDATE channels SET position = $1 WHERE id = $2")
                .bind(item.position)
                .bind(&item.id)
                .execute(&mut *tx)
                .await
                .map_err(wrap(format!(
                    "failed to update position for channel {}",
                    item.id
                )))?,
        };
        if done.rows_affected() == 0 {
            return Ok(Some(item.id.clone()));
        }
    }
    tx.commit().await?;
    Ok(None)
}

// ---------------------------------------------------------------- role writes

/// sqliteRoleRepo.GetByID (readRole): None for no row.
pub async fn role_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Role>> {
    let sql = concat!("SELECT ", role_columns!(""), " FROM roles WHERE id = $1");
    let row = sqlx::query(sql).bind(id).fetch_optional(db).await?;
    row.as_ref().map(Role::from_row).transpose()
}

/// sqliteRoleRepo.Create, with the best-effort created_at read-back.
pub async fn create_role(db: &mut PgConnection, role: &mut Role) -> DbResult<()> {
    sqlx::query(concat!(
        "INSERT INTO roles (id, server_id, name, color, position, permissions, is_default, is_owner, mentionable) ",
        "VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)"
    ))
    .bind(&role.id)
    .bind(&role.server_id)
    .bind(&role.name)
    .bind(&role.color)
    .bind(role.position)
    .bind(role.permissions)
    .bind(i64::from(role.is_default))
    .bind(i64::from(role.is_owner))
    .bind(i64::from(role.mentionable))
    .execute(&mut *db)
    .await.map_err(wrap("failed to create role"))?;
    let sql = concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM roles WHERE id = $1"
    );
    role.created_at = sqlx::query_scalar::<_, Option<i64>>(sql)
        .bind(&role.id)
        .fetch_one(db)
        .await
        .ok()
        .flatten();
    Ok(())
}

/// sqliteRoleRepo.Delete (never the default role): false when no row went.
pub async fn delete_role(db: &mut PgConnection, id: &str) -> DbResult<bool> {
    let done = sqlx::query("DELETE FROM roles WHERE id = $1 AND is_default = 0")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete role"))?;
    Ok(done.rows_affected() > 0)
}

/// sqliteRoleRepo.UpdatePositions in one transaction: the id of the first
/// item that matched no row (everything rolled back), else None.
pub async fn role_positions(
    db: &mut PgConnection,
    items: &[super::positions::PositionUpdate],
) -> DbResult<Option<String>> {
    use sqlx::Connection;
    let mut tx = db.begin().await?;
    for item in items {
        let done = sqlx::query("UPDATE roles SET position = $1 WHERE id = $2")
            .bind(item.position)
            .bind(&item.id)
            .execute(&mut *tx)
            .await
            .map_err(wrap(format!(
                "failed to update position for role {}",
                item.id
            )))?;
        if done.rows_affected() == 0 {
            return Ok(Some(item.id.clone()));
        }
    }
    tx.commit().await?;
    Ok(None)
}

/// The fields models.UpdateRoleRequest may set.
#[derive(Debug, Clone, Default)]
pub struct RolePatch {
    pub name: Option<String>,
    pub color: Option<String>,
    pub permissions: Option<i64>,
    pub mentionable: Option<bool>,
}

/// sqliteRoleRepo.Patch inside the role transaction: None when no row
/// matched (the role went away).
pub async fn patch_role(
    db: &mut PgConnection,
    server_id: &str,
    role_id: &str,
    patch: &RolePatch,
) -> DbResult<Option<Role>> {
    let sql = concat!(
        "UPDATE roles SET name = COALESCE($1, name), color = COALESCE($2, color), ",
        "permissions = COALESCE($3, permissions), mentionable = COALESCE($4, mentionable) ",
        "WHERE server_id = $5 AND id = $6 RETURNING ",
        role_columns!("")
    );
    let row = sqlx::query(sql)
        .bind(&patch.name)
        .bind(&patch.color)
        .bind(patch.permissions)
        .bind(patch.mentionable.map(i64::from))
        .bind(server_id)
        .bind(role_id)
        .fetch_optional(db)
        .await?;
    row.as_ref().map(Role::from_row).transpose()
}
