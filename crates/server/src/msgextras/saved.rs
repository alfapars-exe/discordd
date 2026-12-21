//! Saved messages: services/saved_service.go and repository/sqlite_saved.go
//! (its PostgreSQL form): bookmarks of channel and DM messages, hydrated
//! through LEFT JOINs, re-checked against the caller's channel access on
//! every read.

use super::{ExtrasResult, MsgExtras, bad_request, forbidden, generate_id, internal, not_found};
use crate::epoch_micros;
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime::rfc3339_nano;
use crate::messages::PublicUser;
use crate::messages::service::can_read;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;

/// models.SavedMessagesLimit.
const SAVED_LIMIT: i64 = 500;
/// models.SavedPageDefault / SavedPageMax.
pub const PAGE_DEFAULT: i64 = 20;
pub const PAGE_MAX: i64 = 50;

/// models.SavedChannelMessage or models.SavedDMMessage.
#[derive(Debug, Clone)]
pub struct Referenced {
    pub id: String,
    /// channel_id, or dm_channel_id for a DM message.
    pub channel_id: String,
    /// (server_id, channel_name, server_name) for a channel message.
    pub channel: Option<(String, String, String)>,
    pub user_id: String,
    pub content: Option<String>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub created_at: Option<i64>,
    pub attachment_count: i64,
    pub author: Option<PublicUser>,
}

impl Referenced {
    fn to_json(&self) -> String {
        let mut o = Obj::new().str("id", &self.id);
        match &self.channel {
            Some((server_id, channel_name, server_name)) => {
                o = o
                    .str("channel_id", &self.channel_id)
                    .str("server_id", server_id)
                    .str("channel_name", channel_name)
                    .str("server_name", server_name);
            }
            None => o = o.str("dm_channel_id", &self.channel_id),
        }
        o = o
            .str("user_id", &self.user_id)
            .opt_str("content", self.content.as_deref())
            .raw("encryption_version", &self.encryption_version.to_string());
        for (k, v) in [
            ("ciphertext", &self.ciphertext),
            ("sender_device_id", &self.sender_device_id),
            ("e2ee_metadata", &self.e2ee_metadata),
        ] {
            if let Some(v) = v {
                o = o.str(k, v);
            }
        }
        o.raw(
            "created_at",
            &format!(
                "\"{}\"",
                self.created_at
                    .map_or_else(|| crate::gotime::ZERO_TIME.to_string(), rfc3339_nano)
            ),
        )
        .raw("attachment_count", &self.attachment_count.to_string())
        .raw(
            "author",
            &self
                .author
                .as_ref()
                .map_or_else(|| "null".to_string(), PublicUser::to_json),
        )
        .finish()
    }
}

/// models.SavedMessage.
#[derive(Debug, Clone)]
pub struct Saved {
    pub id: String,
    pub user_id: String,
    pub note: Option<String>,
    pub created_at: String,
    pub message_id: Option<String>,
    pub dm_message_id: Option<String>,
    pub message: Option<Referenced>,
    pub dm_message: Option<Referenced>,
    pub unavailable: bool,
}

impl Saved {
    /// AsUnavailable.
    fn as_unavailable(&mut self) {
        self.message = None;
        self.dm_message = None;
        self.unavailable = true;
    }

    pub fn to_json(&self) -> String {
        let r = |v: &Option<Referenced>| {
            v.as_ref()
                .map_or_else(|| "null".to_string(), Referenced::to_json)
        };
        Obj::new()
            .str("id", &self.id)
            .str("user_id", &self.user_id)
            .opt_str("note", self.note.as_deref())
            .str("created_at", &self.created_at)
            .opt_str("message_id", self.message_id.as_deref())
            .opt_str("dm_message_id", self.dm_message_id.as_deref())
            .raw("message", &r(&self.message))
            .raw("dm_message", &r(&self.dm_message))
            .bool("unavailable", self.unavailable)
            .finish()
    }
}

/// savedSelect with $1 the user.
macro_rules! saved_select {
    () => {
        concat!(
            "SELECT s.id, s.user_id, s.note, ",
            epoch_micros!("s.created_at"),
            ", s.message_id, s.dm_message_id, ",
            "m.id, m.channel_id, c.server_id, c.name, sv.name, m.user_id, m.content, ",
            epoch_micros!("m.created_at"),
            ", m.encryption_version, m.ciphertext, m.sender_device_id, m.e2ee_metadata, ",
            "(SELECT COUNT(*) FROM attachments a WHERE a.message_id = m.id), ",
            "mu.id, mu.username, mu.display_name, mu.avatar_url, mu.status, mu.custom_status, ",
            epoch_micros!("mu.created_at"),
            ", d.id, d.dm_channel_id, d.user_id, d.content, ",
            epoch_micros!("d.created_at"),
            ", d.encryption_version, d.ciphertext, d.sender_device_id, d.e2ee_metadata, ",
            "(SELECT COUNT(*) FROM dm_attachments da WHERE da.dm_message_id = d.id), ",
            "du.id, du.username, du.display_name, du.avatar_url, du.status, du.custom_status, ",
            epoch_micros!("du.created_at"),
            " FROM saved_messages s ",
            "LEFT JOIN messages m ON m.id = s.message_id ",
            "LEFT JOIN channels c ON c.id = m.channel_id ",
            "LEFT JOIN servers sv ON sv.id = c.server_id ",
            "LEFT JOIN users mu ON mu.id = m.user_id ",
            "LEFT JOIN dm_messages d ON d.id = s.dm_message_id ",
            "LEFT JOIN users du ON du.id = d.user_id ",
            "WHERE s.user_id = $1"
        )
    };
}

/// savedAuthor from the seven columns at `at`.
fn author(row: &PgRow, at: usize) -> Result<Option<PublicUser>, sqlx::Error> {
    let Some(id) = row.try_get::<Option<String>, _>(at)? else {
        return Ok(None);
    };
    Ok(Some(PublicUser {
        id,
        username: row
            .try_get::<Option<String>, _>(at + 1)?
            .unwrap_or_default(),
        display_name: row.try_get(at + 2)?,
        avatar_url: row.try_get(at + 3)?,
        status: row
            .try_get::<Option<String>, _>(at + 4)?
            .unwrap_or_default(),
        custom_status: row.try_get(at + 5)?,
        created_at: row.try_get(at + 6)?,
    }))
}

/// scanSavedRow.
fn scan(row: &PgRow) -> Result<Saved, sqlx::Error> {
    let created: Option<i64> = row.try_get(3)?;
    let created = created
        .ok_or_else(|| sqlx::Error::Decode("converting NULL to string is unsupported".into()))?;
    let mut out = Saved {
        id: row.try_get(0)?,
        user_id: row.try_get(1)?,
        note: row.try_get(2)?,
        created_at: rfc3339_nano(created),
        message_id: row.try_get(4)?,
        dm_message_id: row.try_get(5)?,
        message: None,
        dm_message: None,
        unavailable: false,
    };
    let m_id: Option<String> = row.try_get(6)?;
    let d_id: Option<String> = row.try_get(26)?;
    if m_id.is_none() && d_id.is_none() {
        out.as_unavailable();
        return Ok(out);
    }
    let s = |i: usize| -> Result<String, sqlx::Error> {
        Ok(row.try_get::<Option<String>, _>(i)?.unwrap_or_default())
    };
    if let Some(id) = m_id {
        out.message = Some(Referenced {
            id,
            channel_id: s(7)?,
            channel: Some((s(8)?, s(9)?, s(10)?)),
            user_id: s(11)?,
            content: row.try_get(12)?,
            created_at: row.try_get(13)?,
            encryption_version: row.try_get::<Option<i64>, _>(14)?.unwrap_or(0),
            ciphertext: row.try_get(15)?,
            sender_device_id: row.try_get(16)?,
            e2ee_metadata: row.try_get(17)?,
            attachment_count: row.try_get(18)?,
            author: author(row, 19)?,
        });
    }
    if let Some(id) = d_id {
        out.dm_message = Some(Referenced {
            id,
            channel_id: s(27)?,
            channel: None,
            user_id: s(28)?,
            content: row.try_get(29)?,
            created_at: row.try_get(30)?,
            encryption_version: row.try_get::<Option<i64>, _>(31)?.unwrap_or(0),
            ciphertext: row.try_get(32)?,
            sender_device_id: row.try_get(33)?,
            e2ee_metadata: row.try_get(34)?,
            attachment_count: row.try_get(35)?,
            author: author(row, 36)?,
        });
    }
    Ok(out)
}

/// The repository's query: savedSelect, an extra condition, the order and
/// the limit (bound last).
async fn query(
    db: &mut PgConnection,
    filter: &str,
    args: &[&str],
    limit: i64,
) -> Result<Vec<Saved>, sqlx::Error> {
    let n = args.len() + 1;
    let sql = format!(
        "{}{filter} ORDER BY s.created_at DESC, s.id DESC LIMIT ${n}",
        saved_select!()
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    for a in args {
        q = q.bind(*a);
    }
    let rows = q.bind(limit).fetch_all(db).await?;
    rows.iter().map(scan).collect()
}

async fn by_id(db: &mut PgConnection, user: &str, id: &str) -> Result<Option<Saved>, sqlx::Error> {
    Ok(query(db, " AND s.id = $2", &[user, id], 1).await?.pop())
}

/// FindByRef.
async fn by_ref(
    db: &mut PgConnection,
    user: &str,
    message: &str,
    dm_message: &str,
) -> Result<Option<Saved>, sqlx::Error> {
    let list = if !message.is_empty() {
        query(db, " AND s.message_id = $2", &[user, message], 1).await?
    } else {
        query(db, " AND s.dm_message_id = $2", &[user, dm_message], 1).await?
    };
    Ok(list.into_iter().next())
}

/// The DM message's channel, None when the lookup fails.
pub async fn dm_message_channel(db: &mut PgConnection, id: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>("SELECT dm_channel_id FROM dm_messages WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
}

/// The DM channel's two members, None when the lookup fails.
pub async fn dm_channel_members(db: &mut PgConnection, id: &str) -> Option<(String, String)> {
    let row = sqlx::query("SELECT user1_id, user2_id FROM dm_channels WHERE id = $1")
        .bind(id)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()?;
    Some((row.try_get(0).ok()?, row.try_get(1).ok()?))
}

/// normalizeOptionalNote.
fn normalize_optional(note: Option<&str>) -> ExtrasResult<Option<String>> {
    let Some(note) = note else {
        return Ok(None);
    };
    let normalized = crate::users::normalize_note(note)?;
    Ok((!normalized.is_empty()).then_some(normalized))
}

/// models.CreateSavedMessageRequest.
pub struct CreateRequest {
    pub message_id: String,
    pub dm_message_id: String,
    pub note: Option<String>,
}

impl MsgExtras {
    /// applyReadCheck.
    async fn apply_read_check(
        conn: &mut PgConnection,
        user: &str,
        row: &mut Saved,
        cache: &mut HashMap<String, bool>,
    ) {
        let Some(m) = &row.message else {
            if row.dm_message.is_none() {
                row.as_unavailable();
            }
            return;
        };
        let channel = m.channel_id.clone();
        let ok = match cache.get(&channel) {
            Some(ok) => *ok,
            None => {
                let ok = match crate::servers::overrides::resolve_channel(conn, user, &channel)
                    .await
                {
                    Ok(p) => can_read(p),
                    Err(e) => {
                        eprintln!(
                            "WARN service.saved saved permission resolve failed, serving stub user_id={user} channel_id={channel} err={e}"
                        );
                        crate::logx::Rec::warn(
                            "service.saved",
                            "saved permission resolve failed, serving stub",
                        )
                        .str("user_id", user)
                        .str("channel_id", &channel)
                        .err("err", &crate::logx::err_text(&e))
                        .forward();
                        false
                    }
                };
                cache.insert(channel, ok);
                ok
            }
        };
        if !ok {
            row.as_unavailable();
        }
    }

    /// SavedService.List: the page JSON.
    pub async fn saved_list(
        &self,
        user: &str,
        before: &str,
        mut limit: i64,
    ) -> ExtrasResult<String> {
        if limit <= 0 {
            limit = PAGE_DEFAULT;
        }
        limit = limit.min(PAGE_MAX);
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("saved list", e))?;
        let mut list = if before.is_empty() {
            query(&mut conn, "", &[user], limit + 1).await
        } else {
            query(
                &mut conn,
                " AND (s.created_at < (SELECT created_at FROM saved_messages WHERE id = $2 AND user_id = $3) \
                 OR (s.created_at = (SELECT created_at FROM saved_messages WHERE id = $4 AND user_id = $5) AND s.id < $6))",
                &[user, before, user, before, user, before],
                limit + 1,
            )
            .await
        }
        .map_err(|e| internal("failed to list saved messages", e))?;
        let has_more = list.len() as i64 > limit;
        if has_more {
            list.truncate(limit as usize);
        }
        let next_before = if has_more {
            list.last().map(|s| s.id.clone())
        } else {
            None
        };
        let mut cache = HashMap::new();
        for row in &mut list {
            Self::apply_read_check(&mut conn, user, row, &mut cache).await;
        }
        let items: Vec<String> = list.iter().map(Saved::to_json).collect();
        Ok(Obj::new()
            .raw("saved", &format!("[{}]", items.join(",")))
            .bool("has_more", has_more)
            .opt_str("next_before", next_before.as_deref())
            .finish())
    }

    /// SavedService.ListIDs.
    pub async fn saved_ids(&self, user: &str) -> ExtrasResult<String> {
        let rows =
            sqlx::query("SELECT message_id, dm_message_id FROM saved_messages WHERE user_id = $1")
                .bind(user)
                .fetch_all(&self.pool)
                .await
                .map_err(|e| internal("failed to list saved message ids", e))?;
        let (mut messages, mut dms) = (Vec::new(), Vec::new());
        for row in &rows {
            let m: Option<String> = row.try_get(0).map_err(|e| internal("scan", e))?;
            let d: Option<String> = row.try_get(1).map_err(|e| internal("scan", e))?;
            if let Some(m) = m {
                messages.push(json_string(&m));
            }
            if let Some(d) = d {
                dms.push(json_string(&d));
            }
        }
        Ok(Obj::new()
            .raw("message_ids", &format!("[{}]", messages.join(",")))
            .raw("dm_message_ids", &format!("[{}]", dms.join(",")))
            .finish())
    }

    /// authorizeChannelMessage.
    async fn authorize_channel_message(
        conn: &mut PgConnection,
        user: &str,
        id: &str,
    ) -> ExtrasResult<()> {
        let msg = match crate::messages::repo::message_by_id(conn, id).await {
            Ok(Some(m)) => m,
            _ => return Err(not_found("message not found")),
        };
        if !matches!(
            crate::servers::repo::channel_by_id(conn, &msg.channel_id).await,
            Ok(Some(_))
        ) {
            return Err(not_found("channel not found"));
        }
        let perms = crate::servers::overrides::resolve_channel(conn, user, &msg.channel_id)
            .await
            .map_err(|e| internal("failed to resolve channel permissions", e))?;
        if !can_read(perms) {
            return Err(forbidden(
                "missing read messages permission for this channel",
            ));
        }
        Ok(())
    }

    /// authorizeDMMessage.
    async fn authorize_dm_message(
        conn: &mut PgConnection,
        user: &str,
        id: &str,
    ) -> ExtrasResult<()> {
        let Some(channel) = dm_message_channel(conn, id).await else {
            return Err(not_found("DM message not found"));
        };
        let Some((u1, u2)) = dm_channel_members(conn, &channel).await else {
            return Err(not_found("DM channel not found"));
        };
        if u1 != user && u2 != user {
            return Err(forbidden("not a member of this DM channel"));
        }
        Ok(())
    }

    /// SavedService.Save: (row JSON, created).
    pub async fn saved_create(
        &self,
        user: &str,
        req: CreateRequest,
    ) -> ExtrasResult<(String, bool)> {
        if req.message_id.is_empty() == req.dm_message_id.is_empty() {
            return Err(bad_request(
                "exactly one of message_id or dm_message_id is required",
            ));
        }
        let note = normalize_optional(req.note.as_deref())?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("saved create", e))?;
        if !req.message_id.is_empty() {
            Self::authorize_channel_message(&mut conn, user, &req.message_id).await?;
        } else {
            Self::authorize_dm_message(&mut conn, user, &req.dm_message_id).await?;
        }
        let existing = by_ref(&mut conn, user, &req.message_id, &req.dm_message_id)
            .await
            .map_err(|e| internal("failed to look up saved message", e))?;
        if let Some(existing) = existing {
            return Ok((existing.to_json(), false));
        }
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM saved_messages WHERE user_id = $1")
                .bind(user)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| internal("failed to count saved messages", e))?;
        if count >= SAVED_LIMIT {
            return Err(bad_request("saved_limit_reached"));
        }
        let id = generate_id();
        let opt = |s: &str| (!s.is_empty()).then(|| s.to_string());
        let inserted = sqlx::query(
            "INSERT INTO saved_messages (id, user_id, message_id, dm_message_id, note) VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&id)
        .bind(user)
        .bind(opt(&req.message_id))
        .bind(opt(&req.dm_message_id))
        .bind(&note)
        .execute(&mut *conn)
        .await;
        if let Err(e) = inserted {
            if let Ok(Some(again)) =
                by_ref(&mut conn, user, &req.message_id, &req.dm_message_id).await
            {
                return Ok((again.to_json(), false));
            }
            return Err(internal("failed to save message", e));
        }
        match by_id(&mut conn, user, &id).await {
            Ok(Some(saved)) => Ok((saved.to_json(), true)),
            Ok(None) => Err(GoError::chain(
                Sentinel::NotFound,
                "failed to load saved message: not found: saved message not found",
            )),
            Err(e) => Err(internal("failed to load saved message", e)),
        }
    }

    /// SavedService.UpdateNote.
    pub async fn saved_update_note(
        &self,
        user: &str,
        id: &str,
        note: Option<&str>,
    ) -> ExtrasResult<String> {
        let normalized = normalize_optional(note)?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("saved update", e))?;
        let updated =
            sqlx::query("UPDATE saved_messages SET note = $1 WHERE id = $2 AND user_id = $3")
                .bind(&normalized)
                .bind(id)
                .bind(user)
                .execute(&mut *conn)
                .await
                .map_err(|e| internal("failed to update saved message note", e))?;
        if updated.rows_affected() == 0 {
            return Err(not_found("saved message not found"));
        }
        let mut row = by_id(&mut conn, user, id)
            .await
            .map_err(|e| internal("failed to list saved messages", e))?
            .ok_or_else(|| not_found("saved message not found"))?;
        Self::apply_read_check(&mut conn, user, &mut row, &mut HashMap::new()).await;
        Ok(row.to_json())
    }

    /// SavedService.Delete.
    pub async fn saved_delete(&self, user: &str, id: &str) -> ExtrasResult<()> {
        let deleted = sqlx::query("DELETE FROM saved_messages WHERE id = $1 AND user_id = $2")
            .bind(id)
            .bind(user)
            .execute(&self.pool)
            .await
            .map_err(|e| internal("failed to delete saved message", e))?;
        if deleted.rows_affected() == 0 {
            return Err(not_found("saved message not found"));
        }
        Ok(())
    }
}
