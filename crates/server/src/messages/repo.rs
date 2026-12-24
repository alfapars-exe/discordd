//! repository/sqlite_message.go and postgres_message_history.go, with the
//! attachment, mention, role-mention, reaction, notification and timeout
//! reads and writes the message service makes. database/sql's scan rules
//! apply: a NULL into a string, int or time.Time fails the row.
use crate::db::wrap;
use crate::logx::err_text;

use super::{Attachment, AttachmentState, Message, PublicUser, ReactionGroup, Reference};
use crate::epoch_micros;
use crate::gotime::rfc3339_nano;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;

type DbResult<T> = Result<T, sqlx::Error>;

fn required<T>(v: Option<T>, what: &str) -> DbResult<T> {
    v.ok_or_else(|| sqlx::Error::Decode(format!("converting NULL {what} is unsupported").into()))
}

/// messageHistorySelect: the message, its author and its reply reference.
macro_rules! history_select {
    () => {
        concat!(
            "SELECT m.id, m.channel_id, m.user_id, m.content, ",
            epoch_micros!("m.edited_at"),
            ", ",
            epoch_micros!("m.created_at"),
            ", m.reply_to_id, m.encryption_version, m.ciphertext, m.sender_device_id, m.e2ee_metadata, ",
            "u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
            epoch_micros!("u.created_at"),
            ", rm.id, rm.content, ",
            "ru.id, ru.username, ru.display_name, ru.avatar_url, ru.status, ru.custom_status, ",
            epoch_micros!("ru.created_at"),
            " FROM messages m LEFT JOIN users u ON m.user_id = u.id ",
            "LEFT JOIN messages rm ON m.reply_to_id = rm.id AND rm.channel_id = m.channel_id ",
            "LEFT JOIN users ru ON rm.user_id = ru.id"
        )
    };
}

/// scanMessage.
fn scan_message(row: &PgRow) -> DbResult<Message> {
    let edited: Option<i64> = row.try_get(4)?;
    let created: Option<i64> = row.try_get(5)?;
    let reply_to_id: Option<String> = row.try_get(6)?;
    let encryption: Option<i64> = row.try_get(7)?;
    let author_id: Option<String> = row.try_get(11)?;
    let author = match author_id {
        Some(id) => Some(PublicUser {
            id,
            username: row.try_get::<Option<String>, _>(12)?.unwrap_or_default(),
            display_name: row.try_get(13)?,
            avatar_url: row.try_get(14)?,
            status: row.try_get::<Option<String>, _>(15)?.unwrap_or_default(),
            custom_status: row.try_get(16)?,
            created_at: row.try_get(17)?,
        }),
        None => None,
    };
    let ref_id: Option<String> = row.try_get(18)?;
    // buildMessageReference: not a reply, a deleted target (id only), or
    // the target with its author.
    let referenced_message = match &reply_to_id {
        None => None,
        Some(reply) => {
            let mut r = Reference {
                id: reply.clone(),
                author: None,
                content: None,
            };
            if ref_id.is_some() {
                r.content = row.try_get(19)?;
                let ref_author: Option<String> = row.try_get(20)?;
                if let Some(id) = ref_author {
                    r.author = Some(PublicUser {
                        id,
                        username: row.try_get::<Option<String>, _>(21)?.unwrap_or_default(),
                        display_name: row.try_get(22)?,
                        avatar_url: row.try_get(23)?,
                        status: row.try_get::<Option<String>, _>(24)?.unwrap_or_default(),
                        custom_status: row.try_get(25)?,
                        created_at: row.try_get(26)?,
                    });
                }
            }
            Some(r)
        }
    };
    Ok(Message {
        id: row.try_get(0)?,
        channel_id: row.try_get(1)?,
        user_id: row.try_get(2)?,
        content: row.try_get(3)?,
        edited_at: edited.map(|m| format!("\"{}\"", rfc3339_nano(m))),
        created_at: Some(required(created, "created_at")?),
        reply_to_id,
        encryption_version: required(encryption, "encryption_version")?,
        ciphertext: row.try_get(8)?,
        sender_device_id: row.try_get(9)?,
        e2ee_metadata: row.try_get(10)?,
        author,
        referenced_message,
        ..Default::default()
    })
}

fn scan_all(rows: Vec<PgRow>) -> DbResult<Vec<Message>> {
    rows.iter().map(scan_message).collect()
}

/// GetByID: None is pkg.ErrNotFound.
pub async fn message_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Message>> {
    let row = sqlx::query(concat!(history_select!(), " WHERE m.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get message by id"))?;
    row.as_ref().map(scan_message).transpose()
}

/// postgresMessageRepo.GetByChannelID: newest first, before a source
/// sequence; an unknown cursor is an empty page.
pub async fn history_before(
    db: &mut PgConnection,
    channel: &str,
    before: &str,
    limit: i64,
) -> DbResult<Vec<Message>> {
    let rows = if before.is_empty() {
        sqlx::query(concat!(
            history_select!(),
            " WHERE m.channel_id=$1 ORDER BY m.source_sequence DESC LIMIT $2"
        ))
        .bind(channel)
        .bind(limit)
        .fetch_all(db)
        .await?
    } else {
        sqlx::query(concat!(
            history_select!(),
            " WHERE m.channel_id=$1 AND m.source_sequence<(SELECT source_sequence FROM messages WHERE id=$2 AND channel_id=$3)",
            " ORDER BY m.source_sequence DESC LIMIT $4"
        ))
        .bind(channel)
        .bind(before)
        .bind(channel)
        .bind(limit)
        .fetch_all(db)
        .await?
    };
    scan_all(rows)
}

/// anchorExists: Ok(false) is "anchor message not found".
pub async fn anchor_exists(db: &mut PgConnection, channel: &str, anchor: &str) -> DbResult<bool> {
    let row = sqlx::query(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM messages WHERE id = $1 AND channel_id = $2"
    ))
    .bind(anchor)
    .bind(channel)
    .fetch_optional(db)
    .await
    .map_err(wrap("failed to resolve anchor message"))?;
    match row {
        None => Ok(false),
        // Go scans created_at into a string: NULL fails.
        Some(r) => {
            required(r.try_get::<Option<i64>, _>(0)?, "created_at")?;
            Ok(true)
        }
    }
}

/// The rows strictly after the anchor, oldest first (no anchor check).
pub async fn history_after(
    db: &mut PgConnection,
    channel: &str,
    after: &str,
    limit: i64,
) -> DbResult<Vec<Message>> {
    let rows = sqlx::query(concat!(
        history_select!(),
        " WHERE m.channel_id=$1 AND m.source_sequence>(SELECT source_sequence FROM messages WHERE id=$2 AND channel_id=$3)",
        " ORDER BY m.source_sequence LIMIT $4"
    ))
    .bind(channel)
    .bind(after)
    .bind(channel)
    .bind(limit)
    .fetch_all(db)
    .await?;
    scan_all(rows)
}

/// The anchor and the rows before it, newest first (no anchor check).
pub async fn history_upto(
    db: &mut PgConnection,
    channel: &str,
    anchor: &str,
    limit: i64,
) -> DbResult<Vec<Message>> {
    let rows = sqlx::query(concat!(
        history_select!(),
        " WHERE m.channel_id=$1 AND m.source_sequence<=(SELECT source_sequence FROM messages WHERE id=$2 AND channel_id=$3)",
        " ORDER BY m.source_sequence DESC LIMIT $4"
    ))
    .bind(channel)
    .bind(anchor)
    .bind(channel)
    .bind(limit)
    .fetch_all(db)
    .await?;
    scan_all(rows)
}

fn scan_attachment(row: &PgRow) -> DbResult<Attachment> {
    let created: Option<i64> = row.try_get(6)?;
    Ok(Attachment {
        preparation_index: None,
        id: row.try_get(0)?,
        message_id: row.try_get(1)?,
        filename: row.try_get(2)?,
        file_url: row.try_get(3)?,
        file_size: row.try_get(4)?,
        mime_type: row.try_get(5)?,
        created_at: required(created, "created_at")?,
    })
}

macro_rules! attachment_select {
    () => {
        concat!(
            "SELECT id, message_id, filename, file_url, file_size, mime_type, ",
            epoch_micros!("created_at"),
            " FROM attachments"
        )
    };
}

/// attachmentRepo.GetByMessageIDs.
pub async fn attachments_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<Vec<Attachment>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(concat!(
        attachment_select!(),
        " WHERE message_id = ANY($1) ORDER BY created_at ASC"
    ))
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get attachments by message ids"))?;
    rows.iter().map(scan_attachment).collect()
}

/// attachmentRepo.GetByMessageID.
pub async fn attachments_by_message(db: &mut PgConnection, id: &str) -> DbResult<Vec<Attachment>> {
    let rows = sqlx::query(concat!(
        attachment_select!(),
        " WHERE message_id = $1 ORDER BY created_at ASC"
    ))
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get attachments by message"))?;
    rows.iter().map(scan_attachment).collect()
}

async fn pairs_by_messages(
    db: &mut PgConnection,
    sql: &'static str,
    ids: &[String],
    context: &'static str,
) -> DbResult<HashMap<String, Vec<String>>> {
    let mut out: HashMap<String, Vec<String>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(sql)
        .bind(ids)
        .fetch_all(db)
        .await
        .map_err(wrap(context))?;
    for row in rows {
        out.entry(row.try_get(0)?)
            .or_default()
            .push(row.try_get(1)?);
    }
    Ok(out)
}

/// mentionRepo.GetByMessageIDs.
pub async fn mentions_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<HashMap<String, Vec<String>>> {
    pairs_by_messages(
        db,
        "SELECT message_id, user_id FROM message_mentions WHERE message_id = ANY($1)",
        ids,
        "failed to batch get mentions",
    )
    .await
}

/// roleMentionRepo.GetByMessageIDs.
pub async fn role_mentions_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<HashMap<String, Vec<String>>> {
    pairs_by_messages(
        db,
        "SELECT message_id, role_id FROM message_role_mentions WHERE message_id = ANY($1)",
        ids,
        "failed to batch get role mentions",
    )
    .await
}

/// mentionRepo.GetMentionedUserIDs: never nil.
pub async fn mentioned_user_ids(db: &mut PgConnection, id: &str) -> DbResult<Vec<String>> {
    let rows = sqlx::query("SELECT user_id FROM message_mentions WHERE message_id = $1")
        .bind(id)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get mentions"))?;
    rows.iter().map(|r| r.try_get(0)).collect()
}

/// reactionRepo.GetByMessageIDs.
pub async fn reactions_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<HashMap<String, Vec<ReactionGroup>>> {
    let mut out: HashMap<String, Vec<ReactionGroup>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(
        "SELECT message_id, emoji, COUNT(*) as count, string_agg(user_id, ',') as users \
         FROM reactions WHERE message_id = ANY($1) GROUP BY message_id, emoji \
         ORDER BY message_id, MIN(created_at) ASC",
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(wrap("get reactions by message ids"))?;
    for row in rows {
        let users: Option<String> = row.try_get(3)?;
        let users = required(users, "users")?;
        out.entry(row.try_get(0)?).or_default().push(ReactionGroup {
            emoji: row.try_get(1)?,
            count: row.try_get(2)?,
            users: users.split(',').map(str::to_string).collect(),
        });
    }
    Ok(out)
}

/// hydrateDeliveryMetadata's first query: each message's source sequence
/// and its channel's server.
pub async fn delivery_metadata(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<Vec<(String, i64, String)>> {
    let rows = sqlx::query(
        "SELECT m.id,m.source_sequence,c.server_id FROM messages m JOIN channels c ON c.id=m.channel_id \
         WHERE m.id IN (SELECT jsonb_array_elements_text($1::jsonb))",
    )
    .bind(serde_json::to_string(ids).expect("ids"))
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            let seq: Option<i64> = r.try_get(1)?;
            let server: Option<String> = r.try_get(2)?;
            Ok((
                r.try_get(0)?,
                required(seq, "source_sequence")?,
                required(server, "server_id")?,
            ))
        })
        .collect()
}

fn scan_state(row: &PgRow, offset: usize) -> DbResult<(AttachmentState, Option<String>)> {
    Ok((
        AttachmentState {
            index: row.try_get(offset)?,
            filename: row.try_get(offset + 1)?,
            status: row.try_get(offset + 2)?,
            error: row.try_get(offset + 3)?,
        },
        row.try_get(offset + 4)?,
    ))
}

/// hydrateDeliveryMetadata's second query: the attachment slots of a page.
pub async fn attachment_states_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<Vec<(String, AttachmentState, Option<String>)>> {
    let rows = sqlx::query(
        "SELECT message_id,file_index,filename,status,error,attachment_id FROM channel_attachment_jobs \
         WHERE message_id IN (SELECT jsonb_array_elements_text($1::jsonb)) ORDER BY message_id,file_index",
    )
    .bind(serde_json::to_string(ids).expect("ids"))
    .fetch_all(db)
    .await?;
    rows.iter()
        .map(|r| {
            let (state, attachment) = scan_state(r, 1)?;
            Ok((r.try_get(0)?, state, attachment))
        })
        .collect()
}

/// loadAttachmentStates's query: one message's slots.
pub async fn attachment_states(
    db: &mut PgConnection,
    id: &str,
) -> DbResult<Vec<(AttachmentState, Option<String>)>> {
    let rows = sqlx::query(
        "SELECT file_index,filename,status,error,attachment_id FROM channel_attachment_jobs \
         WHERE message_id=$1 ORDER BY file_index",
    )
    .bind(id)
    .fetch_all(db)
    .await?;
    rows.iter().map(|r| scan_state(r, 0)).collect()
}

/// The source sequence and server of one message (deliveryPayload).
pub async fn sequence_and_server(db: &mut PgConnection, id: &str) -> DbResult<(i64, String)> {
    let row = sqlx::query(
        "SELECT m.source_sequence,c.server_id FROM messages m JOIN channels c ON c.id=m.channel_id WHERE m.id=$1",
    )
    .bind(id)
    .fetch_one(db)
    .await?;
    let seq: Option<i64> = row.try_get(0)?;
    let server: Option<String> = row.try_get(1)?;
    Ok((
        required(seq, "source_sequence")?,
        required(server, "server_id")?,
    ))
}

/// memberTimeoutRepo.IsActive.
pub async fn timeout_active(db: &mut PgConnection, server: &str, user: &str) -> DbResult<bool> {
    let row = sqlx::query(
        "SELECT 1 FROM member_timeouts WHERE server_id = $1 AND user_id = $2 \
         AND expires_at > CURRENT_TIMESTAMP LIMIT 1",
    )
    .bind(server)
    .bind(user)
    .fetch_optional(db)
    .await
    .map_err(wrap("check member_timeout active"))?;
    Ok(row.is_some())
}

/// messageRepo.Create: the INSERT, then the best-effort created_at read-back.
pub async fn insert_message(db: &mut PgConnection, m: &mut Message) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO messages (id, channel_id, user_id, content, reply_to_id, \
         encryption_version, ciphertext, sender_device_id, e2ee_metadata) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&m.id)
    .bind(&m.channel_id)
    .bind(&m.user_id)
    .bind(&m.content)
    .bind(&m.reply_to_id)
    .bind(m.encryption_version)
    .bind(&m.ciphertext)
    .bind(&m.sender_device_id)
    .bind(&m.e2ee_metadata)
    .execute(&mut *db)
    .await
    .map_err(wrap("failed to create message"))?;
    let created = sqlx::query(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM messages WHERE id = $1"
    ))
    .bind(&m.id)
    .fetch_optional(&mut *db)
    .await;
    if let Ok(Some(row)) = created
        && let Ok(Some(micros)) = row.try_get::<Option<i64>, _>(0)
    {
        m.created_at = Some(micros);
    }
    Ok(())
}

/// messageRepo.Update: the E2EE columns or the content, and edited_at; false
/// is pkg.ErrNotFound.
pub async fn update_message(db: &mut PgConnection, m: &Message, edited: &str) -> DbResult<bool> {
    let done = if m.encryption_version == 1 {
        sqlx::query(
            "UPDATE messages SET ciphertext = $1, sender_device_id = $2, e2ee_metadata = $3, \
             edited_at = $4::timestamptz WHERE id = $5",
        )
        .bind(&m.ciphertext)
        .bind(&m.sender_device_id)
        .bind(&m.e2ee_metadata)
        .bind(edited)
        .bind(&m.id)
        .execute(db)
        .await
        .map_err(wrap("failed to update message"))?
    } else {
        sqlx::query("UPDATE messages SET content = $1, edited_at = $2::timestamptz WHERE id = $3")
            .bind(&m.content)
            .bind(edited)
            .bind(&m.id)
            .execute(db)
            .await
            .map_err(wrap("failed to update message"))?
    };
    Ok(done.rows_affected() > 0)
}

/// messageRepo.Delete: attachments and bookmarks first; false is
/// pkg.ErrNotFound.
pub async fn delete_message(db: &mut PgConnection, id: &str) -> Result<bool, String> {
    sqlx::query("DELETE FROM attachments WHERE message_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|e| {
            format!(
                "failed to delete message attachments: {e}",
                e = err_text(&e)
            )
        })?;
    sqlx::query("DELETE FROM saved_messages WHERE message_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|e| {
            format!(
                "failed to delete saved references to message: {e}",
                e = err_text(&e)
            )
        })?;
    let done = sqlx::query("DELETE FROM messages WHERE id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|e| format!("failed to delete message: {e}", e = err_text(&e)))?;
    Ok(done.rows_affected() > 0)
}

/// SaveMentions / SaveRoleMentions: one multi-row INSERT, duplicates
/// ignored.
pub async fn save_pairs(
    db: &mut PgConnection,
    table_sql: &'static str,
    message: &str,
    ids: &[String],
) -> DbResult<()> {
    if ids.is_empty() {
        return Ok(());
    }
    sqlx::query(table_sql)
        .bind(message)
        .bind(ids)
        .execute(db)
        .await
        .map_err(wrap(if table_sql == SAVE_MENTIONS {
            "failed to save mentions"
        } else {
            "failed to save role mentions"
        }))?;
    Ok(())
}

pub const SAVE_MENTIONS: &str = "INSERT INTO message_mentions (message_id, user_id) \
     SELECT $1, u FROM unnest($2::text[]) WITH ORDINALITY AS t(u, n) ORDER BY n ON CONFLICT DO NOTHING";
pub const SAVE_ROLE_MENTIONS: &str = "INSERT INTO message_role_mentions (message_id, role_id) \
     SELECT $1, r FROM unnest($2::text[]) WITH ORDINALITY AS t(r, n) ORDER BY n ON CONFLICT DO NOTHING";

pub async fn delete_mentions(db: &mut PgConnection, id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM message_mentions WHERE message_id = $1")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete mentions"))?;
    Ok(())
}

pub async fn delete_role_mentions(db: &mut PgConnection, id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM message_role_mentions WHERE message_id = $1")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete role mentions"))?;
    Ok(())
}

/// A mention or reply inbox row (notificationRepo.Create).
pub struct NewNotification {
    pub user_id: String,
    pub kind: &'static str,
    pub actor_id: String,
    pub server_id: Option<String>,
    pub channel_id: String,
    pub payload: String,
}

pub async fn insert_notification(
    db: &mut PgConnection,
    n: &NewNotification,
    message: &str,
) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, actor_id, server_id, channel_id, message_id, dm_channel_id, payload) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8)",
    )
    .bind(crate::auth::repo::random_hex(8))
    .bind(&n.user_id)
    .bind(n.kind)
    .bind(&n.actor_id)
    .bind(&n.server_id)
    .bind(&n.channel_id)
    .bind(message)
    .bind(&n.payload)
    .execute(db)
    .await.map_err(wrap("failed to create notification"))?;
    Ok(())
}

/// notificationRepo.DeleteByMessageID: the queued fan-out, then the rows.
pub async fn delete_notifications(db: &mut PgConnection, id: &str) -> Result<(), String> {
    sqlx::query("DELETE FROM channel_message_notification_jobs WHERE message_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|e| {
            format!(
                "failed to delete channel notification job: {e}",
                e = err_text(&e)
            )
        })?;
    sqlx::query("DELETE FROM notifications WHERE message_id = $1")
        .bind(id)
        .execute(&mut *db)
        .await
        .map_err(|e| {
            format!(
                "failed to delete notifications for message: {e}",
                e = err_text(&e)
            )
        })?;
    Ok(())
}

/// ChannelMessageNotificationQueue.Enqueue: only when some other member has
/// opted in.
pub async fn enqueue_notification_job(
    db: &mut PgConnection,
    message: &str,
    server: &str,
    channel: &str,
    actor: &str,
) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO channel_message_notification_jobs(message_id,server_id,channel_id,actor_id) \
         SELECT $1,$2,$3,$4 WHERE EXISTS(SELECT 1 FROM server_members sm JOIN user_preferences p ON p.user_id=sm.user_id \
         WHERE sm.server_id=$5 AND sm.user_id<>$6 AND COALESCE((CASE WHEN pg_input_is_valid(p.data,'jsonb') THEN p.data::jsonb ELSE '{}'::jsonb END #> '{notifications,channelMessageNotifications}')='true'::jsonb,false)) \
         ON CONFLICT(message_id) DO NOTHING",
    )
    .bind(message)
    .bind(server)
    .bind(channel)
    .bind(actor)
    .bind(server)
    .bind(actor)
    .execute(db)
    .await?;
    Ok(())
}
