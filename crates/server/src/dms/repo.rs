//! The DM repository as the Go PostgreSQL dialect layer sends it (`?` bound
//! as `$n`, booleans as 0/1): sqlite_dm_channels.go, sqlite_dm_messages.go,
//! sqlite_dm_scan.go, sqlite_dm_pins.go, sqlite_dm_reactions.go,
//! sqlite_dm_attachments.go, sqlite_dm_read.go, sqlite_dm_settings.go,
//! sqlite_dm_create_block.go, sqlite_dm_decline.go, dm_send_receipt.go,
//! dm_message_tx.go, postgres_search.go, the DM parts of
//! application_game_grants.go and sqlite_notification.go. database/sql's
//! scan rules apply: a NULL into a string, int or time.Time fails the row.
use crate::db::wrap;
use crate::logx::err_text;

use super::{Attachment, Channel, ChannelView, DmMessage, Fail, LastMessage, Reaction, Reference};
use crate::auth::repo::random_hex;
use crate::epoch_micros;
use crate::goresp::{GoError, Sentinel, json_string};
use crate::gotime::rfc3339_nano;
use crate::messages::PublicUser;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};
use std::collections::HashMap;

pub(super) type DbResult<T> = Result<T, sqlx::Error>;

fn required<T>(v: Option<T>, what: &str) -> DbResult<T> {
    v.ok_or_else(|| sqlx::Error::Decode(format!("converting NULL {what} is unsupported").into()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// sha256 hex of json.Marshal([]string{...}).
fn identity_hash(parts: &[&str]) -> String {
    let encoded = format!(
        "[{}]",
        parts
            .iter()
            .map(|p| json_string(p))
            .collect::<Vec<_>>()
            .join(",")
    );
    hex(&Sha256::digest(encoded.as_bytes()))
}

// ------------------------------------------------------------------ channels

macro_rules! channel_select {
    () => {
        concat!(
            "SELECT id, user1_id, user2_id, e2ee_enabled, status, initiated_by, ",
            epoch_micros!("created_at"),
            ", ",
            epoch_micros!("last_message_at"),
            " FROM dm_channels"
        )
    };
}

fn scan_channel(row: &PgRow) -> DbResult<Channel> {
    let created: Option<i64> = row.try_get(6)?;
    Ok(Channel {
        id: row.try_get(0)?,
        user1: row.try_get(1)?,
        user2: row.try_get(2)?,
        e2ee: row.try_get::<i64, _>(3)? == 1,
        status: row.try_get(4)?,
        initiated_by: row.try_get(5)?,
        created_at: Some(required(created, "created_at")?),
        last_message_at: row.try_get(7)?,
    })
}

/// GetChannelByID: None is "not found: DM channel not found".
pub async fn channel_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<Channel>> {
    let row = sqlx::query(concat!(channel_select!(), " WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get DM channel"))?;
    row.as_ref().map(scan_channel).transpose()
}

/// GetChannelByUsers (the pair pre-sorted).
pub async fn channel_by_users(
    db: &mut PgConnection,
    user1: &str,
    user2: &str,
) -> DbResult<Option<Channel>> {
    let row = sqlx::query(concat!(
        channel_select!(),
        " WHERE user1_id = $1 AND user2_id = $2"
    ))
    .bind(user1)
    .bind(user2)
    .fetch_optional(db)
    .await
    .map_err(wrap("failed to get DM channel"))?;
    row.as_ref().map(scan_channel).transpose()
}

/// ListChannels: the caller's visible conversations, pinned first.
pub async fn list_channels(db: &mut PgConnection, user: &str) -> DbResult<Vec<ChannelView>> {
    let rows = sqlx::query(concat!(
        "SELECT dc.id, dc.e2ee_enabled, dc.status, dc.initiated_by, ",
        epoch_micros!("dc.created_at"),
        ", ",
        epoch_micros!("dc.last_message_at"),
        ", u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
        epoch_micros!("u.created_at"),
        ", COALESCE(ds.is_pinned, 0), \
         CASE WHEN ds.muted_until IS NOT NULL AND ds.muted_until > CURRENT_TIMESTAMP THEN 1 ELSE 0 END, \
         COALESCE(dr.unread_count, 0), \
         (SELECT unread.id FROM dm_messages unread \
          WHERE unread.dm_channel_id=dc.id AND unread.user_id != $1 AND COALESCE(dr.unread_count,0)>0 \
          AND unread.source_sequence>COALESCE(dr.last_read_source_sequence,0) \
          ORDER BY unread.source_sequence ASC LIMIT 1), \
         lm.id, lm.user_id, lm.content, lm.encryption_version, ",
        epoch_micros!("lm.created_at"),
        ", lm.source_sequence \
         FROM dm_channels dc \
         JOIN users u ON u.id = CASE WHEN dc.user1_id = $2 THEN dc.user2_id ELSE dc.user1_id END \
         LEFT JOIN user_dm_settings ds ON ds.user_id = $3 AND ds.dm_channel_id = dc.id \
         LEFT JOIN dm_reads dr ON dr.user_id = $4 AND dr.dm_channel_id = dc.id \
         LEFT JOIN dm_messages lm ON lm.id = (SELECT id FROM dm_messages WHERE dm_channel_id = dc.id \
           ORDER BY source_sequence DESC LIMIT 1) \
         WHERE (dc.user1_id = $5 OR dc.user2_id = $6) AND COALESCE(ds.is_hidden, 0) = 0 \
         ORDER BY COALESCE(ds.is_pinned, 0) DESC, COALESCE(dc.last_message_at, dc.created_at) DESC"
    ))
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(user)
    .fetch_all(db)
    .await.map_err(wrap("failed to list DM channels"))?;
    let mut out = Vec::with_capacity(rows.len());
    for row in rows {
        let created: Option<i64> = row.try_get(4)?;
        let lm_id: Option<String> = row.try_get(17)?;
        let last_message = match lm_id {
            None => None,
            Some(id) => {
                let enc: Option<i64> = row.try_get(20)?;
                let content: Option<String> = row.try_get(19)?;
                let enc = enc.unwrap_or(0);
                Some(LastMessage {
                    source_sequence: row.try_get::<Option<i64>, _>(22)?.unwrap_or(0),
                    id,
                    user_id: row.try_get::<Option<String>, _>(18)?.unwrap_or_default(),
                    content: content.filter(|c| enc == 0 && !c.is_empty()),
                    encryption_version: enc,
                    created_at: row.try_get(21)?,
                })
            }
        };
        out.push(ChannelView {
            id: row.try_get(0)?,
            e2ee: row.try_get::<i64, _>(1)? == 1,
            status: row.try_get(2)?,
            initiated_by: row.try_get(3)?,
            created_at: Some(required(created, "created_at")?),
            last_message_at: row.try_get(5)?,
            other_user: PublicUser {
                id: row.try_get(6)?,
                username: row.try_get(7)?,
                display_name: row.try_get(8)?,
                avatar_url: row.try_get(9)?,
                status: row.try_get(10)?,
                custom_status: row.try_get(11)?,
                created_at: row.try_get(12)?,
            },
            is_pinned: row.try_get::<i64, _>(13)? == 1,
            is_muted: row.try_get::<i32, _>(14)? == 1,
            unread_count: row.try_get(15)?,
            oldest_unread: row.try_get(16)?,
            last_message,
        });
    }
    Ok(out)
}

/// CreateChannel: the insert, then the best-effort created_at read-back.
pub async fn create_channel(db: &mut PgConnection, ch: &mut Channel) -> DbResult<()> {
    ch.id = random_hex(8);
    sqlx::query(
        "INSERT INTO dm_channels (id, user1_id, user2_id, status, initiated_by) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&ch.id)
    .bind(&ch.user1)
    .bind(&ch.user2)
    .bind(&ch.status)
    .bind(&ch.initiated_by)
    .execute(&mut *db)
    .await?;
    if let Ok(Some(t)) = sqlx::query_scalar::<_, Option<i64>>(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM dm_channels WHERE id = $1"
    ))
    .bind(&ch.id)
    .fetch_one(&mut *db)
    .await
    {
        ch.created_at = Some(t);
    }
    Ok(())
}

/// CreateChannelUnblocked: under the pair lock, an existing channel wins
/// (false), a block refuses (bare ErrForbidden), else the insert (true).
pub async fn create_channel_unblocked(
    db: &mut PgConnection,
    ch: &mut Channel,
) -> Result<bool, Fail> {
    if ch.user1.is_empty() || ch.user2.is_empty() || ch.user1 >= ch.user2 {
        return Err(Fail::Go(GoError::bare(Sentinel::BadRequest)));
    }
    let mut tx = db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(crate::social::repo::dm_pair_lock_key(&ch.user1, &ch.user2))
        .execute(&mut *tx)
        .await?;
    if let Some(existing) = channel_by_users(&mut tx, &ch.user1, &ch.user2).await? {
        tx.commit().await?;
        *ch = existing;
        return Ok(false);
    }
    if crate::social::repo::is_blocked(&mut tx, &ch.user1, &ch.user2).await? {
        return Err(Fail::Go(GoError::bare(Sentinel::Forbidden)));
    }
    create_channel(&mut tx, ch).await?;
    tx.commit().await?;
    Ok(true)
}

/// TransitionToPending.
pub async fn transition_to_pending(
    db: &mut PgConnection,
    channel: &str,
    user: &str,
) -> DbResult<()> {
    sqlx::query("UPDATE dm_channels SET status = $1, initiated_by = $2 WHERE id = $3")
        .bind("pending")
        .bind(user)
        .bind(channel)
        .execute(db)
        .await
        .map_err(wrap("failed to transition DM channel to pending"))?;
    Ok(())
}

/// HasMessages.
pub async fn has_messages(db: &mut PgConnection, channel: &str) -> DbResult<bool> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM dm_messages WHERE dm_channel_id=$1)")
        .bind(channel)
        .fetch_one(db)
        .await
        .map_err(wrap("failed to check DM history"))
}

/// CountMessagesBySender.
pub async fn count_by_sender(db: &mut PgConnection, channel: &str, user: &str) -> DbResult<i64> {
    sqlx::query_scalar("SELECT COUNT(*) FROM dm_messages WHERE dm_channel_id = $1 AND user_id = $2")
        .bind(channel)
        .bind(user)
        .fetch_one(db)
        .await
        .map_err(wrap("failed to count messages"))
}

/// SetE2EEEnabled: false is pkg.ErrNotFound.
pub async fn set_e2ee(db: &mut PgConnection, channel: &str, enabled: bool) -> DbResult<bool> {
    let done = sqlx::query("UPDATE dm_channels SET e2ee_enabled = $1 WHERE id = $2")
        .bind(i64::from(enabled))
        .bind(channel)
        .execute(db)
        .await
        .map_err(wrap("failed to update DM E2EE"))?;
    Ok(done.rows_affected() > 0)
}

/// The shared channel lock of DMTxRepos.LockChannel.
pub async fn lock_channel(db: &mut PgConnection, channel: &str) -> DbResult<()> {
    sqlx::query("UPDATE dm_channels SET status=status WHERE id=$1")
        .bind(channel)
        .execute(db)
        .await?;
    Ok(())
}

/// DMTxRepos.LockPreferences: the row is created when missing.
pub async fn lock_preferences(db: &mut PgConnection, user: &str) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO user_preferences(user_id,data) VALUES($1,'{}') ON CONFLICT(user_id) DO NOTHING",
    )
    .bind(user)
    .execute(&mut *db)
    .await?;
    let _: String =
        sqlx::query_scalar("SELECT user_id FROM user_preferences WHERE user_id=$1 FOR UPDATE")
            .bind(user)
            .fetch_one(db)
            .await?;
    Ok(())
}

/// AcceptPendingUnblocked.
pub async fn accept_pending_unblocked(db: &mut PgConnection, channel: &str) -> DbResult<bool> {
    crate::social::repo::accept_pending_unblocked(db, channel).await
}

/// DeclinePending: Ok(None) when the request changed first, else the
/// attachment file URLs and the recipient's unread request notifications.
pub async fn decline_pending(
    db: &mut PgConnection,
    channel: &str,
    recipient: &str,
) -> Result<Option<(Vec<String>, Vec<String>)>, String> {
    let run = async {
        let mut tx = db.begin().await.map_err(|e| err_text(&e))?;
        lock_channel(&mut tx, channel)
            .await
            .map_err(|e| err_text(&e))?;
        let row = sqlx::query(
            "SELECT user1_id,user2_id,status,initiated_by FROM dm_channels WHERE id=$1",
        )
        .bind(channel)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| err_text(&e))?;
        let Some(row) = row else {
            tx.commit().await.map_err(|e| err_text(&e))?;
            return Ok(None);
        };
        let user1: String = row.try_get(0).map_err(|e| err_text(&e))?;
        let user2: String = row.try_get(1).map_err(|e| err_text(&e))?;
        let status: String = row.try_get(2).map_err(|e| err_text(&e))?;
        let initiator: Option<String> = row.try_get(3).map_err(|e| err_text(&e))?;
        let valid = match &initiator {
            Some(i) => {
                status == "pending"
                    && !i.is_empty()
                    && (*i == user1 || *i == user2)
                    && (recipient == user1 || recipient == user2)
                    && recipient != i
            }
            None => false,
        };
        if !valid {
            tx.commit().await.map_err(|e| err_text(&e))?;
            return Ok(None);
        }
        let urls: Vec<String> = sqlx::query_scalar(
            "SELECT a.file_url FROM dm_attachments a JOIN dm_messages m ON m.id=a.dm_message_id WHERE m.dm_channel_id=$1",
        )
        .bind(channel)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| err_text(&e))?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM notifications WHERE user_id=$1 AND kind='dm_request' AND dm_channel_id=$2 AND read_at IS NULL",
        )
        .bind(recipient)
        .bind(channel)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| err_text(&e))?;
        for statement in [
            "DELETE FROM email_delivery_jobs WHERE dm_message_id IN (SELECT id FROM dm_messages WHERE dm_channel_id=$1)",
            "DELETE FROM dm_reactions WHERE dm_message_id IN (SELECT id FROM dm_messages WHERE dm_channel_id=$1)",
            "DELETE FROM dm_attachments WHERE dm_message_id IN (SELECT id FROM dm_messages WHERE dm_channel_id=$1)",
            "DELETE FROM saved_messages WHERE dm_message_id IN (SELECT id FROM dm_messages WHERE dm_channel_id=$1)",
            "DELETE FROM dm_messages WHERE dm_channel_id=$1",
            "DELETE FROM dm_reads WHERE dm_channel_id=$1",
            "DELETE FROM notifications WHERE dm_channel_id=$1",
            "DELETE FROM user_dm_settings WHERE dm_channel_id=$1",
        ] {
            sqlx::query(statement)
                .bind(channel)
                .execute(&mut *tx)
                .await
                .map_err(|e| err_text(&e))?;
        }
        let done = sqlx::query("DELETE FROM dm_channels WHERE id=$1 AND status='pending'")
            .bind(channel)
            .execute(&mut *tx)
            .await
            .map_err(|e| err_text(&e))?;
        if done.rows_affected() != 1 {
            return Err("pending DM channel changed during decline".to_string());
        }
        tx.commit().await.map_err(|e| err_text(&e))?;
        Ok(Some((urls, ids)))
    };
    run.await.map_err(|e: String| {
        format!(
            "failed to atomically decline DM request: {e}",
            e = err_text(&e)
        )
    })
}

// ------------------------------------------------------------------ messages

/// dmMessageHistorySelect.
macro_rules! history_select {
    () => {
        concat!(
            "SELECT m.id, m.dm_channel_id, m.user_id, m.content, ",
            epoch_micros!("m.edited_at"),
            ", ",
            epoch_micros!("m.created_at"),
            ", m.reply_to_id, m.is_pinned, m.encryption_version, m.ciphertext, m.sender_device_id, \
             m.e2ee_metadata, m.application_id, m.source_sequence, \
             u.id, u.username, u.display_name, u.avatar_url, u.status, u.custom_status, ",
            epoch_micros!("u.created_at"),
            ", rm.id, rm.content, \
             ru.id, ru.username, ru.display_name, ru.avatar_url, ru.status, ru.custom_status, ",
            epoch_micros!("ru.created_at"),
            " FROM dm_messages m LEFT JOIN users u ON m.user_id = u.id \
             LEFT JOIN dm_messages rm ON m.reply_to_id = rm.id AND rm.dm_channel_id = m.dm_channel_id \
             LEFT JOIN users ru ON rm.user_id = ru.id"
        )
    };
}

/// scanDMMessageRow.
fn scan_message(row: &PgRow) -> DbResult<DmMessage> {
    let edited: Option<i64> = row.try_get(4)?;
    let created: Option<i64> = row.try_get(5)?;
    let reply_to_id: Option<String> = row.try_get(6)?;
    let author_id: Option<String> = row.try_get(14)?;
    let author = match author_id {
        Some(id) => Some(PublicUser {
            id,
            username: row.try_get::<Option<String>, _>(15)?.unwrap_or_default(),
            display_name: row.try_get(16)?,
            avatar_url: row.try_get(17)?,
            status: row.try_get::<Option<String>, _>(18)?.unwrap_or_default(),
            custom_status: row.try_get(19)?,
            created_at: row.try_get(20)?,
        }),
        None => None,
    };
    let ref_id: Option<String> = row.try_get(21)?;
    // buildMessageReference.
    let referenced_message = match &reply_to_id {
        None => None,
        Some(reply) => {
            let mut r = Reference {
                id: reply.clone(),
                author: None,
                content: None,
            };
            if ref_id.is_some() {
                r.content = row.try_get(22)?;
                let ref_author: Option<String> = row.try_get(23)?;
                if let Some(id) = ref_author {
                    r.author = Some(PublicUser {
                        id,
                        username: row.try_get::<Option<String>, _>(24)?.unwrap_or_default(),
                        display_name: row.try_get(25)?,
                        avatar_url: row.try_get(26)?,
                        status: row.try_get::<Option<String>, _>(27)?.unwrap_or_default(),
                        custom_status: row.try_get(28)?,
                        created_at: row.try_get(29)?,
                    });
                }
            }
            Some(r)
        }
    };
    let sequence: Option<i64> = row.try_get(13)?;
    Ok(DmMessage {
        id: row.try_get(0)?,
        dm_channel_id: row.try_get(1)?,
        user_id: row.try_get(2)?,
        content: row.try_get(3)?,
        edited_at: edited.map(rfc3339_nano),
        created_at: Some(required(created, "created_at")?),
        reply_to_id,
        is_pinned: row.try_get::<i64, _>(7)? == 1,
        encryption_version: row.try_get(8)?,
        ciphertext: row.try_get(9)?,
        sender_device_id: row.try_get(10)?,
        e2ee_metadata: row.try_get(11)?,
        application_id: row.try_get(12)?,
        source_sequence: required(sequence, "source_sequence")?,
        author,
        referenced_message,
        ..Default::default()
    })
}

fn scan_all(rows: Vec<PgRow>) -> DbResult<Vec<DmMessage>> {
    rows.iter().map(scan_message).collect()
}

/// GetMessageByID: None is "not found: DM message not found".
pub async fn message_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<DmMessage>> {
    let row = sqlx::query(concat!(history_select!(), " WHERE m.id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get DM message"))?;
    row.as_ref().map(scan_message).transpose()
}

/// GetMessages: newest first, before an opaque cursor id when given.
pub async fn history_before(
    db: &mut PgConnection,
    channel: &str,
    before: &str,
    limit: i64,
) -> DbResult<Vec<DmMessage>> {
    let rows = if before.is_empty() {
        sqlx::query(concat!(
            history_select!(),
            " WHERE m.dm_channel_id = $1 ORDER BY m.source_sequence DESC LIMIT $2"
        ))
        .bind(channel)
        .bind(limit)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to get DM messages"))?
    } else {
        sqlx::query(concat!(
            history_select!(),
            " WHERE m.dm_channel_id = $1 \
             AND m.source_sequence < (SELECT source_sequence FROM dm_messages WHERE id = $2 AND dm_channel_id = $3) \
             ORDER BY m.source_sequence DESC LIMIT $4"
        ))
        .bind(channel)
        .bind(before)
        .bind(channel)
        .bind(limit)
        .fetch_all(db)
        .await.map_err(wrap("failed to get DM messages"))?
    };
    scan_all(rows)
}

/// dmAnchorExists: created_at is scanned into a string, so a NULL fails.
pub async fn anchor_exists(db: &mut PgConnection, channel: &str, anchor: &str) -> DbResult<bool> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT created_at IS NOT NULL FROM dm_messages WHERE id = $1 AND dm_channel_id = $2",
    )
    .bind(anchor)
    .bind(channel)
    .fetch_optional(db)
    .await
    .map_err(wrap("failed to resolve anchor DM message"))?;
    match set {
        None => Ok(false),
        Some(true) => Ok(true),
        Some(false) => Err(sqlx::Error::Decode(
            "converting NULL to string is unsupported".into(),
        )),
    }
}

/// The two halves of GetMessagesAround: older DESC (limit half+1), then the
/// anchor and newer ASC (limit half+2).
pub async fn history_around(
    db: &mut PgConnection,
    channel: &str,
    anchor: &str,
    half: i64,
) -> DbResult<(Vec<DmMessage>, Vec<DmMessage>)> {
    let older = sqlx::query(concat!(
        history_select!(),
        " WHERE m.dm_channel_id = $1 \
         AND m.source_sequence < (SELECT source_sequence FROM dm_messages WHERE id = $2 AND dm_channel_id = $3) \
         ORDER BY m.source_sequence DESC LIMIT $4"
    ))
    .bind(channel)
    .bind(anchor)
    .bind(channel)
    .bind(half + 1)
    .fetch_all(&mut *db)
    .await.map_err(wrap("failed to get DM messages"))?;
    let older = scan_all(older)?;
    let newer = sqlx::query(concat!(
        history_select!(),
        " WHERE m.dm_channel_id = $1 \
         AND m.source_sequence >= (SELECT source_sequence FROM dm_messages WHERE id = $2 AND dm_channel_id = $3) \
         ORDER BY m.source_sequence ASC LIMIT $4"
    ))
    .bind(channel)
    .bind(anchor)
    .bind(channel)
    .bind(half + 2)
    .fetch_all(db)
    .await.map_err(wrap("failed to get DM messages"))?;
    Ok((older, scan_all(newer)?))
}

/// GetMessagesAfter: strictly newer, oldest first.
pub async fn history_after(
    db: &mut PgConnection,
    channel: &str,
    after: &str,
    limit: i64,
) -> DbResult<Vec<DmMessage>> {
    let rows = sqlx::query(concat!(
        history_select!(),
        " WHERE m.dm_channel_id = $1 \
         AND m.source_sequence > (SELECT source_sequence FROM dm_messages WHERE id = $2 AND dm_channel_id = $3) \
         ORDER BY m.source_sequence ASC LIMIT $4"
    ))
    .bind(channel)
    .bind(after)
    .bind(channel)
    .bind(limit)
    .fetch_all(db)
    .await.map_err(wrap("failed to get DM messages"))?;
    scan_all(rows)
}

/// GetPinnedMessages.
pub async fn pinned(db: &mut PgConnection, channel: &str) -> DbResult<Vec<DmMessage>> {
    let rows = sqlx::query(concat!(
        history_select!(),
        " WHERE m.dm_channel_id = $1 AND m.is_pinned = 1 ORDER BY m.source_sequence DESC"
    ))
    .bind(channel)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get pinned DM messages"))?;
    scan_all(rows)
}

/// postgresSearchTerms: the conditions and ILIKE patterns of a query.
fn search_terms(query: &str) -> Vec<String> {
    let mut args = Vec::new();
    for word in query.split_whitespace() {
        let word = word.replace(['"', '*'], "");
        if word.chars().count() < 3 {
            continue;
        }
        let word = word
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        args.push(format!("%{word}%"));
    }
    args
}

/// searchPostgres for DMs: plaintext messages matching every term.
pub async fn search(
    db: &mut PgConnection,
    channel: &str,
    query: &str,
    limit: i64,
    offset: i64,
) -> DbResult<(Vec<DmMessage>, i64)> {
    let terms = search_terms(query);
    if terms.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut conditions = vec!["m.encryption_version = 0".to_string()];
    for i in 0..terms.len() {
        conditions.push(format!("m.content ILIKE ${} ESCAPE '\\'", i + 1));
    }
    conditions.push(format!("m.dm_channel_id = ${}", terms.len() + 1));
    let filter = format!(" WHERE {}", conditions.join(" AND "));
    let mut count = sqlx::query_scalar(AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM dm_messages m{filter}"
    )));
    for t in &terms {
        count = count.bind(t.clone());
    }
    let total: i64 = count
        .bind(channel)
        .fetch_one(&mut *db)
        .await
        .map_err(wrap("failed to count DM search results"))?;
    if total == 0 {
        return Ok((Vec::new(), 0));
    }
    let n = terms.len();
    let sql = format!(
        "{}{filter} ORDER BY m.source_sequence DESC LIMIT ${} OFFSET ${}",
        history_select!(),
        n + 2,
        n + 3
    );
    let mut q = sqlx::query(AssertSqlSafe(sql));
    for t in &terms {
        q = q.bind(t.clone());
    }
    let rows = q
        .bind(channel)
        .bind(limit)
        .bind(offset)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to search DM messages"))?;
    Ok((scan_all(rows)?, total))
}

/// GetAttachmentsByMessageIDs.
pub async fn attachments_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<HashMap<String, Vec<Attachment>>> {
    let mut out: HashMap<String, Vec<Attachment>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(concat!(
        "SELECT id, dm_message_id, filename, file_url, file_size, mime_type, ",
        epoch_micros!("created_at"),
        ", upload_index FROM dm_attachments WHERE dm_message_id = ANY($1) \
         ORDER BY upload_index ASC NULLS LAST, created_at ASC, id ASC"
    ))
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(wrap("get DM attachments by message ids"))?;
    for row in rows {
        let created: Option<i64> = row.try_get(6)?;
        let a = Attachment {
            id: row.try_get(0)?,
            message_id: row.try_get(1)?,
            filename: row.try_get(2)?,
            file_url: row.try_get(3)?,
            file_size: row.try_get(4)?,
            mime_type: row.try_get(5)?,
            created_at: required(created, "created_at")?,
            upload_index: row.try_get(7)?,
        };
        out.entry(a.message_id.clone()).or_default().push(a);
    }
    Ok(out)
}

/// GetAttachmentByFileURL: whether any attachment names the URL.
pub async fn attachment_exists(db: &mut PgConnection, url: &str) -> DbResult<bool> {
    let row = sqlx::query(concat!(
        "SELECT id, dm_message_id, filename, file_url, file_size, mime_type, ",
        epoch_micros!("created_at"),
        ", upload_index FROM dm_attachments WHERE file_url = $1 LIMIT 1"
    ))
    .bind(url)
    .fetch_optional(db)
    .await
    .map_err(wrap("get DM attachment by file_url"))?;
    match row {
        None => Ok(false),
        Some(r) => {
            let created: Option<i64> = r.try_get(6)?;
            required(created, "created_at")?;
            Ok(true)
        }
    }
}

fn scan_reaction(row: &PgRow, offset: usize) -> DbResult<Reaction> {
    let users: Option<String> = row.try_get(offset + 2)?;
    Ok(Reaction {
        emoji: row.try_get(offset)?,
        count: row.try_get(offset + 1)?,
        users: required(users, "users")?
            .split(',')
            .map(str::to_string)
            .collect(),
    })
}

/// GetReactionsByMessageIDs.
pub async fn reactions_by_messages(
    db: &mut PgConnection,
    ids: &[String],
) -> DbResult<HashMap<String, Vec<Reaction>>> {
    let mut out: HashMap<String, Vec<Reaction>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(
        "SELECT dm_message_id, emoji, COUNT(*) as count, string_agg(user_id, ',') as users \
         FROM dm_reactions WHERE dm_message_id = ANY($1) GROUP BY dm_message_id, emoji \
         ORDER BY dm_message_id, MIN(created_at) ASC",
    )
    .bind(ids)
    .fetch_all(db)
    .await
    .map_err(wrap("get DM reactions by message ids"))?;
    for row in rows {
        let id: String = row.try_get(0)?;
        out.entry(id).or_default().push(scan_reaction(&row, 1)?);
    }
    Ok(out)
}

/// GetReactionsByMessageID.
pub async fn reactions_by_message(db: &mut PgConnection, id: &str) -> DbResult<Vec<Reaction>> {
    let rows = sqlx::query(
        "SELECT emoji, COUNT(*) as count, string_agg(user_id, ',') as users \
         FROM dm_reactions WHERE dm_message_id = $1 GROUP BY emoji ORDER BY MIN(created_at) ASC",
    )
    .bind(id)
    .fetch_all(db)
    .await
    .map_err(wrap("get DM reactions by message"))?;
    rows.iter().map(|r| scan_reaction(r, 0)).collect()
}

/// RemoveReaction.
pub async fn remove_reaction(
    db: &mut PgConnection,
    message: &str,
    user: &str,
    emoji: &str,
) -> DbResult<bool> {
    let done = sqlx::query(
        "DELETE FROM dm_reactions WHERE dm_message_id = $1 AND user_id = $2 AND emoji = $3",
    )
    .bind(message)
    .bind(user)
    .bind(emoji)
    .execute(db)
    .await
    .map_err(wrap("remove DM reaction"))?;
    Ok(done.rows_affected() > 0)
}

/// ToggleReaction: in one transaction, a removal, else the game check and
/// the insert (true when added).
pub async fn toggle_reaction(
    db: &mut PgConnection,
    message: &str,
    user: &str,
    emoji: &str,
) -> Result<bool, Fail> {
    let mut tx = db.begin().await?;
    if remove_reaction(&mut tx, message, user, emoji).await? {
        tx.commit().await?;
        return Ok(false);
    }
    game_mutation_guard(&mut tx, message, Some(user)).await?;
    let done = sqlx::query(
        "INSERT INTO dm_reactions (id, dm_message_id, user_id, emoji) VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
    )
    .bind(random_hex(8))
    .bind(message)
    .bind(user)
    .bind(emoji)
    .execute(&mut *tx)
    .await?;
    let added = done.rows_affected() > 0;
    if !added {
        remove_reaction(&mut tx, message, user, emoji).await?;
    }
    tx.commit().await?;
    Ok(added)
}

/// PinMessageAs: the game check and the pin in one transaction.
pub async fn pin_as(db: &mut PgConnection, actor: &str, message: &str) -> Result<(), Fail> {
    if actor.is_empty() {
        return Err(Fail::Go(GoError::bare(Sentinel::BadRequest)));
    }
    let mut tx = db.begin().await?;
    game_mutation_guard(&mut tx, message, Some(actor)).await?;
    let done = sqlx::query("UPDATE dm_messages SET is_pinned = 1 WHERE id = $1")
        .bind(message)
        .execute(&mut *tx)
        .await
        .map_err(wrap("failed to pin DM message"))?;
    if done.rows_affected() == 0 {
        return Err(Fail::Go(GoError::new(
            Sentinel::NotFound,
            "DM message not found",
        )));
    }
    tx.commit().await?;
    Ok(())
}

/// UnpinMessage.
pub async fn unpin(db: &mut PgConnection, message: &str) -> Result<(), Fail> {
    let done = sqlx::query("UPDATE dm_messages SET is_pinned = 0 WHERE id = $1")
        .bind(message)
        .execute(db)
        .await
        .map_err(wrap("failed to unpin DM message"))?;
    if done.rows_affected() == 0 {
        return Err(Fail::Go(GoError::new(
            Sentinel::NotFound,
            "DM message not found",
        )));
    }
    Ok(())
}

/// authorizeGameMessage: Some(application id) for a registered game
/// identity whose grant allows messaging, None for everyone else. The caller
/// holds a transaction.
pub async fn authorize_game_message(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
) -> Result<Option<String>, Fail> {
    let registered: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM application_game_identities WHERE bot_user_id=$1)",
    )
    .bind(user)
    .fetch_one(&mut *db)
    .await?;
    if !registered {
        return Ok(None);
    }
    sqlx::query("UPDATE dm_channels SET e2ee_enabled=e2ee_enabled WHERE id=$1")
        .bind(channel)
        .execute(&mut *db)
        .await?;
    let locked = sqlx::query(
        "UPDATE application_game_identities SET bot_user_id=bot_user_id WHERE bot_user_id=$1",
    )
    .bind(user)
    .execute(&mut *db)
    .await?;
    if locked.rows_affected() != 1 {
        return Err(Fail::Go(GoError::bare(Sentinel::Forbidden)));
    }
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM dm_channels c JOIN application_game_grants g \
         ON g.bot_user_id=$1 AND g.user_id=CASE WHEN c.user1_id=$2 THEN c.user2_id ELSE c.user1_id END \
         JOIN users recipient ON recipient.id=g.user_id JOIN users sender ON sender.id=g.bot_user_id \
         WHERE c.id=$3 AND (c.user1_id=$4 OR c.user2_id=$5) AND recipient.is_bot=0 AND recipient.deleted_at IS NULL \
         AND sender.is_bot=1 AND sender.deleted_at IS NULL AND sender.is_platform_banned=0 \
         AND g.messaging_enabled=1 AND g.revoked_at IS NULL)",
    )
    .bind(user)
    .bind(user)
    .bind(channel)
    .bind(user)
    .bind(user)
    .fetch_one(&mut *db)
    .await?;
    if !allowed {
        return Err(Fail::Go(GoError::new(
            Sentinel::Forbidden,
            "game messaging grant disabled or revoked",
        )));
    }
    Ok(Some(user.to_string()))
}

/// requireGameEncryptedPayload; `previous` is the stored (version, content)
/// of an edited message.
pub async fn require_game_encrypted_payload(
    db: &mut PgConnection,
    sender: &str,
    channel: &str,
    version: i64,
    content: Option<&str>,
    ciphertext: Option<&str>,
    previous: Option<(i64, Option<&str>)>,
) -> Result<(), Fail> {
    let required: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM application_game_identities g JOIN dm_channels c ON c.id=$1 WHERE g.bot_user_id=$2 AND c.e2ee_enabled=1)",
    )
    .bind(channel)
    .bind(sender)
    .fetch_one(db)
    .await?;
    if required
        && (version != 1
            || content.is_some_and(|c| !c.is_empty())
            || ciphertext.is_none_or(|c| c.trim().is_empty()))
    {
        return Err(Fail::Go(GoError::new(
            Sentinel::BadRequest,
            "encrypted game conversations require ciphertext without plaintext content",
        )));
    }
    if required
        && let Some((prev_version, prev_content)) = previous
        && (prev_version != 1 || prev_content.is_some_and(|c| !c.is_empty()))
    {
        return Err(Fail::Go(GoError::new(
            Sentinel::BadRequest,
            "historical plaintext game messages cannot be converted by an encrypted edit",
        )));
    }
    Ok(())
}

/// withGameActorMessageMutation's check, inside the caller's transaction:
/// the stored message (bare ErrNotFound when gone) authorized for `actor`,
/// or for its author when no actor is given.
pub async fn game_mutation_guard(
    db: &mut PgConnection,
    message: &str,
    actor: Option<&str>,
) -> Result<(), Fail> {
    let row = sqlx::query("SELECT user_id,dm_channel_id FROM dm_messages WHERE id=$1")
        .bind(message)
        .fetch_optional(&mut *db)
        .await?;
    let Some(row) = row else {
        return Err(Fail::Go(GoError::bare(Sentinel::NotFound)));
    };
    let author: String = row.try_get(0)?;
    let channel: String = row.try_get(1)?;
    let user = actor.map_or(author, str::to_string);
    authorize_game_message(db, &user, &channel).await?;
    Ok(())
}

/// CreateMessage after the caller's game authorization: the insert and the
/// created_at / source_sequence read-back.
pub async fn insert_message(db: &mut PgConnection, m: &mut DmMessage) -> Result<(), Fail> {
    m.application_id = authorize_game_message(db, &m.user_id, &m.dm_channel_id).await?;
    if m.application_id.is_some() {
        require_game_encrypted_payload(
            db,
            &m.user_id,
            &m.dm_channel_id,
            m.encryption_version,
            m.content.as_deref(),
            m.ciphertext.as_deref(),
            None,
        )
        .await?;
    }
    let content = m.content.as_deref().filter(|c| !c.is_empty());
    m.id = random_hex(8);
    sqlx::query(
        "INSERT INTO dm_messages (id, dm_channel_id, user_id, content, reply_to_id, \
         encryption_version, ciphertext, sender_device_id, e2ee_metadata, application_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
    )
    .bind(&m.id)
    .bind(&m.dm_channel_id)
    .bind(&m.user_id)
    .bind(content)
    .bind(&m.reply_to_id)
    .bind(m.encryption_version)
    .bind(&m.ciphertext)
    .bind(&m.sender_device_id)
    .bind(&m.e2ee_metadata)
    .bind(&m.application_id)
    .execute(&mut *db)
    .await?;
    let row = sqlx::query(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        ",source_sequence FROM dm_messages WHERE id = $1"
    ))
    .bind(&m.id)
    .fetch_one(db)
    .await
    .map_err(|e| Fail::Db(format!("read DM append sequence: {e}", e = err_text(&e))))?;
    let created: Option<i64> = row.try_get(0)?;
    let seq: Option<i64> = row.try_get(1)?;
    m.created_at = Some(required(created, "created_at")?);
    m.source_sequence = required(seq, "source_sequence")?;
    Ok(())
}

/// UpdateMessage: the game check and the edit in one transaction.
pub struct Update {
    pub content: String,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
}

pub async fn update_message(
    db: &mut PgConnection,
    id: &str,
    req: &Update,
    edited: &str,
) -> Result<(), Fail> {
    let mut tx = db.begin().await?;
    game_mutation_guard(&mut tx, id, None).await?;
    let prev = sqlx::query(
        "SELECT user_id,dm_channel_id,encryption_version,content FROM dm_messages WHERE id=$1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let prev_user: String = prev.try_get(0)?;
    let prev_channel: String = prev.try_get(1)?;
    let prev_version: i64 = prev.try_get(2)?;
    let prev_content: Option<String> = prev.try_get(3)?;
    require_game_encrypted_payload(
        &mut tx,
        &prev_user,
        &prev_channel,
        req.encryption_version,
        Some(&req.content),
        req.ciphertext.as_deref(),
        Some((prev_version, prev_content.as_deref())),
    )
    .await?;
    let done = if req.encryption_version == 1 {
        sqlx::query(
            "UPDATE dm_messages SET ciphertext = $1, sender_device_id = $2, e2ee_metadata = $3, \
             edited_at = $4::timestamptz WHERE id = $5",
        )
        .bind(&req.ciphertext)
        .bind(&req.sender_device_id)
        .bind(&req.e2ee_metadata)
        .bind(edited)
        .bind(id)
        .execute(&mut *tx)
        .await
    } else {
        sqlx::query(
            "UPDATE dm_messages SET content = $1, edited_at = $2::timestamptz WHERE id = $3",
        )
        .bind(&req.content)
        .bind(edited)
        .bind(id)
        .execute(&mut *tx)
        .await
    }
    .map_err(|e| {
        Fail::Db(format!(
            "failed to update DM message: {e}",
            e = err_text(&e)
        ))
    })?;
    if done.rows_affected() == 0 {
        return Err(Fail::Go(GoError::new(
            Sentinel::NotFound,
            "DM message not found",
        )));
    }
    tx.commit().await?;
    Ok(())
}

/// DeleteMessage: the read-state adjustment and the child rows with it.
pub async fn delete_message(db: &mut PgConnection, id: &str) -> Result<(), Fail> {
    let mut tx = db.begin().await?;
    let row = sqlx::query("SELECT dm_channel_id,user_id FROM dm_messages WHERE id=$1")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let Some(row) = row else {
        return Err(Fail::Go(GoError::new(
            Sentinel::NotFound,
            "DM message not found",
        )));
    };
    let channel: String = row.try_get(0)?;
    let author: String = row.try_get(1)?;
    lock_channel(&mut tx, &channel).await?;
    sqlx::query(
        "UPDATE dm_reads SET \
         unread_count=CASE WHEN user_id<>$1 AND (SELECT source_sequence FROM dm_messages WHERE id=$2)>last_read_source_sequence THEN CASE WHEN unread_count>0 THEN unread_count-1 ELSE 0 END ELSE unread_count END, \
         last_read_message_id=CASE WHEN last_read_message_id=$3 THEN (SELECT previous.id FROM dm_messages previous JOIN dm_messages target ON target.id=$4 AND target.dm_channel_id=previous.dm_channel_id WHERE previous.dm_channel_id=$5 AND previous.source_sequence<target.source_sequence ORDER BY previous.source_sequence DESC LIMIT 1) ELSE last_read_message_id END \
         WHERE dm_channel_id=$6",
    )
    .bind(&author)
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(&channel)
    .bind(&channel)
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM dm_attachments WHERE dm_message_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            Fail::Db(format!(
                "failed to delete DM message attachments: {e}",
                e = err_text(&e)
            ))
        })?;
    sqlx::query("DELETE FROM saved_messages WHERE dm_message_id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            Fail::Db(format!(
                "failed to delete saved references to DM message: {e}",
                e = err_text(&e)
            ))
        })?;
    let done = sqlx::query("DELETE FROM dm_messages WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(|e| {
            Fail::Db(format!(
                "failed to delete DM message: {e}",
                e = err_text(&e)
            ))
        })?;
    if done.rows_affected() == 0 {
        return Err(Fail::Go(GoError::new(
            Sentinel::NotFound,
            "DM message not found",
        )));
    }
    tx.commit().await?;
    Ok(())
}

// ------------------------------------------------------------ send receipts

/// FindDMSend: the message an earlier send with this key created, as a
/// replay, or a conflict.
pub async fn find_send(
    db: &mut PgConnection,
    channel: &str,
    user: &str,
    key: &str,
    hash: &str,
) -> Result<Option<DmMessage>, Fail> {
    let row = sqlx::query(
        "SELECT request_hash,message_id FROM dm_send_receipts WHERE dm_channel_id=$1 AND user_id=$2 AND request_id=$3",
    )
    .bind(channel)
    .bind(user)
    .bind(key)
    .fetch_optional(&mut *db)
    .await?;
    let Some(row) = row else { return Ok(None) };
    let saved: String = row.try_get(0)?;
    let id: String = row.try_get(1)?;
    let conflict = |what: &str| Fail::Go(GoError::new(Sentinel::Conflict, what));
    if saved != hash {
        return Err(conflict("dm_send_request_conflict"));
    }
    let Some(mut msg) = message_by_id(db, &id).await? else {
        return Err(conflict("dm_send_original_unavailable"));
    };
    if msg.edited_at.is_some() {
        return Err(conflict("dm_send_original_edited"));
    }
    if msg.dm_channel_id != channel || msg.user_id != user {
        return Err(conflict("dm_send_scope_mismatch"));
    }
    let mut atts = attachments_by_messages(db, std::slice::from_ref(&id)).await?;
    msg.attachments = Some(atts.remove(&id).unwrap_or_default());
    msg.replayed = true;
    Ok(Some(msg))
}

/// RecordDMSend.
pub async fn record_send(
    db: &mut PgConnection,
    channel: &str,
    user: &str,
    key: &str,
    hash: &str,
    message: &str,
) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO dm_send_receipts(dm_channel_id,user_id,request_id,request_hash,message_id) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(channel)
    .bind(user)
    .bind(key)
    .bind(hash)
    .bind(message)
    .execute(db)
    .await?;
    Ok(())
}

// --------------------------------------------------------------- read state

/// IncrementUnread.
pub async fn increment_unread(db: &mut PgConnection, user: &str, channel: &str) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO dm_reads (user_id, dm_channel_id, last_read_message_id, last_read_at, unread_count) \
         VALUES ($1, $2, NULL, CURRENT_TIMESTAMP, 1) ON CONFLICT(user_id, dm_channel_id) \
         DO UPDATE SET unread_count = dm_reads.unread_count + 1",
    )
    .bind(user)
    .bind(channel)
    .execute(db)
    .await.map_err(wrap("failed to increment DM unread count"))?;
    Ok(())
}

/// DMRead.MarkRead: to the given message (bare ErrNotFound when it is not
/// in the channel), else to the newest one, else just the counter reset.
pub async fn mark_read(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
    message: Option<&str>,
) -> Result<(), Fail> {
    let latest;
    let message = match message {
        Some(m) => m,
        None => {
            let newest: Option<String> = sqlx::query_scalar(
                "SELECT id FROM dm_messages WHERE dm_channel_id=$1 ORDER BY source_sequence DESC LIMIT 1",
            )
            .bind(channel)
            .fetch_optional(&mut *db)
            .await?;
            match newest {
                Some(id) => {
                    latest = id;
                    &latest
                }
                None => {
                    sqlx::query(
                        "INSERT INTO dm_reads(user_id,dm_channel_id,last_read_at,unread_count) VALUES($1,$2,CURRENT_TIMESTAMP,0) \
                         ON CONFLICT(user_id,dm_channel_id) DO UPDATE SET last_read_at=excluded.last_read_at,unread_count=0",
                    )
                    .bind(user)
                    .bind(channel)
                    .execute(db)
                    .await?;
                    return Ok(());
                }
            }
        }
    };
    let done = sqlx::query(
        "INSERT INTO dm_reads(user_id,dm_channel_id,last_read_message_id,last_read_source_sequence,last_read_at,unread_count) \
         SELECT $1,m.dm_channel_id, \
         CASE WHEN m.source_sequence>=COALESCE(dr.last_read_source_sequence,0) THEN m.id ELSE dr.last_read_message_id END, \
         CASE WHEN m.source_sequence>=COALESCE(dr.last_read_source_sequence,0) THEN m.source_sequence ELSE dr.last_read_source_sequence END, \
         CURRENT_TIMESTAMP,(SELECT COUNT(*) FROM dm_messages u WHERE u.dm_channel_id=m.dm_channel_id AND u.user_id<>$2 AND u.source_sequence>(CASE WHEN m.source_sequence>=COALESCE(dr.last_read_source_sequence,0) THEN m.source_sequence ELSE dr.last_read_source_sequence END)) \
         FROM dm_messages m LEFT JOIN dm_reads dr ON dr.dm_channel_id=m.dm_channel_id AND dr.user_id=$3 WHERE m.id=$4 AND m.dm_channel_id=$5 \
         ON CONFLICT(user_id,dm_channel_id) DO UPDATE SET last_read_message_id=excluded.last_read_message_id,last_read_source_sequence=excluded.last_read_source_sequence,last_read_at=excluded.last_read_at,unread_count=excluded.unread_count",
    )
    .bind(user)
    .bind(user)
    .bind(user)
    .bind(message)
    .bind(channel)
    .execute(db)
    .await?;
    if done.rows_affected() != 1 {
        return Err(Fail::Go(GoError::bare(Sentinel::NotFound)));
    }
    Ok(())
}

/// DMRead.MarkUnreadFrom: the watermark just before the message.
pub async fn mark_unread_from(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
    message: &str,
) -> Result<i64, Fail> {
    let done = sqlx::query(
        "INSERT INTO dm_reads(user_id,dm_channel_id,last_read_message_id,last_read_source_sequence,last_read_at,unread_count) \
         SELECT $1,m.dm_channel_id,(SELECT p.id FROM dm_messages p WHERE p.dm_channel_id=m.dm_channel_id AND p.source_sequence<m.source_sequence ORDER BY p.source_sequence DESC LIMIT 1),m.source_sequence-1,CURRENT_TIMESTAMP, \
         (SELECT COUNT(*) FROM dm_messages u WHERE u.dm_channel_id=m.dm_channel_id AND u.user_id<>$2 AND u.source_sequence>=m.source_sequence) \
         FROM dm_messages m WHERE m.id=$3 AND m.dm_channel_id=$4 \
         ON CONFLICT(user_id,dm_channel_id) DO UPDATE SET last_read_message_id=excluded.last_read_message_id,last_read_source_sequence=excluded.last_read_source_sequence,last_read_at=excluded.last_read_at,unread_count=excluded.unread_count",
    )
    .bind(user)
    .bind(user)
    .bind(message)
    .bind(channel)
    .execute(&mut *db)
    .await
    .map_err(|e| Fail::Db(format!("mark DM unread: {e}", e = err_text(&e))))?;
    if done.rows_affected() != 1 {
        return Err(Fail::Go(GoError::bare(Sentinel::NotFound)));
    }
    Ok(read_state(db, user, channel).await?.1)
}

/// DMTxRepos.ReadState: the read cursor and unread count.
pub async fn read_state(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
) -> DbResult<(Option<String>, i64)> {
    let row = sqlx::query(
        "SELECT last_read_message_id,unread_count FROM dm_reads WHERE user_id=$1 AND dm_channel_id=$2",
    )
    .bind(user)
    .bind(channel)
    .fetch_one(db)
    .await?;
    Ok((row.try_get(0)?, row.try_get(1)?))
}

// ------------------------------------------------------------ notifications

/// The payload of an incoming-DM inbox row.
const INCOMING_DM_PAYLOAD: &str = r#"{"action":"incoming_message","source":"dm"}"#;

/// notificationRepo.Create for the dm_request row.
pub async fn create_request_notification(
    db: &mut PgConnection,
    user: &str,
    actor: &str,
    channel: &str,
) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO notifications (id, user_id, kind, actor_id, server_id, channel_id, message_id, dm_channel_id, payload) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(random_hex(8))
    .bind(user)
    .bind("dm_request")
    .bind(actor)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(channel)
    .bind("{}")
    .execute(db)
    .await.map_err(wrap("failed to create notification"))?;
    Ok(())
}

/// CreateDMMessageIfAbsent: one inbox row per recipient and message.
pub async fn create_dm_message_notification(
    db: &mut PgConnection,
    user: &str,
    actor: &str,
    message: &str,
    channel: &str,
) -> DbResult<bool> {
    let id = format!(
        "dm-message-{}",
        identity_hash(&["dm", user, channel, message])
    );
    let done = sqlx::query(
        "INSERT INTO notifications(id,user_id,kind,actor_id,message_id,dm_channel_id,payload) \
         SELECT $1,$2,$3,$4,$5,$6,$7 FROM dm_messages m JOIN dm_channels c ON c.id=m.dm_channel_id \
         WHERE m.id=$8 AND m.dm_channel_id=$9 AND m.user_id=$10 AND c.status='accepted' \
         AND ((c.user1_id=$11 AND c.user2_id=$12) OR (c.user2_id=$13 AND c.user1_id=$14)) \
         ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(user)
    .bind("system")
    .bind(actor)
    .bind(message)
    .bind(channel)
    .bind(INCOMING_DM_PAYLOAD)
    .bind(message)
    .bind(channel)
    .bind(actor)
    .bind(user)
    .bind(actor)
    .bind(user)
    .bind(actor)
    .execute(&mut *db)
    .await
    .map_err(wrap("create DM notification"))?;
    if done.rows_affected() == 0 {
        return Ok(false);
    }
    let _: Option<i64> = sqlx::query_scalar(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM notifications WHERE id=$1"
    ))
    .bind(&id)
    .fetch_one(db)
    .await?;
    Ok(true)
}

/// MarkDMMessagesRead: the caller's incoming-DM inbox rows up to the read
/// cursor; the ids (at most 513) of the rows it marks.
pub async fn mark_dm_messages_read(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
    message: Option<&str>,
) -> DbResult<Vec<String>> {
    let cutoff: i64 = if message.is_some() {
        sqlx::query_scalar(
            "SELECT last_read_source_sequence FROM dm_reads WHERE user_id=$1 AND dm_channel_id=$2",
        )
        .bind(user)
        .bind(channel)
        .fetch_one(&mut *db)
        .await?
    } else {
        sqlx::query_scalar(
            "SELECT COALESCE(MAX(source_sequence),0) FROM dm_messages WHERE dm_channel_id=$1",
        )
        .bind(channel)
        .fetch_one(&mut *db)
        .await?
    };
    let query = "SELECT n.id FROM notifications n \
         JOIN dm_messages m ON m.id=n.message_id AND m.dm_channel_id=n.dm_channel_id \
         WHERE n.user_id=$1 AND n.dm_channel_id=$2 AND n.kind='system' AND n.payload=$3 AND n.read_at IS NULL \
         AND m.source_sequence<=$4";
    let ids: Vec<String> =
        sqlx::query_scalar(AssertSqlSafe(format!("{query} ORDER BY n.id LIMIT 513")))
            .bind(user)
            .bind(channel)
            .bind(INCOMING_DM_PAYLOAD)
            .bind(cutoff)
            .fetch_all(&mut *db)
            .await?;
    if ids.is_empty() {
        return Ok(ids);
    }
    sqlx::query(AssertSqlSafe(format!(
        "UPDATE notifications SET read_at=CURRENT_TIMESTAMP WHERE read_at IS NULL AND id IN ({query})"
    )))
    .bind(user)
    .bind(channel)
    .bind(INCOMING_DM_PAYLOAD)
    .bind(cutoff)
    .execute(db)
    .await?;
    Ok(ids)
}

/// CreateReactionIfAbsent for a DM message.
pub async fn create_reaction_notification(
    db: &mut PgConnection,
    user: &str,
    actor: &str,
    message: &str,
    channel: &str,
    emoji: &str,
    payload: &str,
) -> DbResult<bool> {
    let id = format!("reaction-{}", identity_hash(&[user, actor, message, emoji]));
    let done = sqlx::query(
        "INSERT INTO notifications(id,user_id,kind,actor_id,server_id,channel_id,message_id,dm_channel_id,payload) \
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9 WHERE NOT EXISTS ( \
         SELECT 1 FROM notifications WHERE user_id=$10 AND kind=$11 AND actor_id=$12 AND message_id=$13 AND payload=$14 \
         ) ON CONFLICT(id) DO NOTHING",
    )
    .bind(&id)
    .bind(user)
    .bind("system")
    .bind(actor)
    .bind(None::<String>)
    .bind(None::<String>)
    .bind(message)
    .bind(channel)
    .bind(payload)
    .bind(user)
    .bind("system")
    .bind(actor)
    .bind(message)
    .bind(payload)
    .execute(db)
    .await.map_err(wrap("notification create reaction"))?;
    Ok(done.rows_affected() > 0)
}

/// notificationRepo.DeleteByMessageID.
pub async fn delete_notifications_by_message(
    db: &mut PgConnection,
    id: &str,
) -> Result<(), String> {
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
        .execute(db)
        .await
        .map_err(|e| {
            format!(
                "failed to delete notifications for message: {e}",
                e = err_text(&e)
            )
        })?;
    Ok(())
}

// ----------------------------------------------------------------- settings

/// SetHidden / SetPinned: the upsert of one flag.
pub async fn set_flag(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
    column: Flag,
    value: bool,
) -> DbResult<()> {
    let (sql, context) = match column {
        Flag::Hidden => (
            "INSERT INTO user_dm_settings (user_id, dm_channel_id, is_hidden) VALUES ($1, $2, $3) \
             ON CONFLICT(user_id, dm_channel_id) DO UPDATE SET is_hidden = excluded.is_hidden",
            "failed to set DM hidden",
        ),
        Flag::Pinned => (
            "INSERT INTO user_dm_settings (user_id, dm_channel_id, is_pinned) VALUES ($1, $2, $3) \
             ON CONFLICT(user_id, dm_channel_id) DO UPDATE SET is_pinned = excluded.is_pinned",
            "failed to set DM pinned",
        ),
    };
    sqlx::query(sql)
        .bind(user)
        .bind(channel)
        .bind(i64::from(value))
        .execute(db)
        .await
        .map_err(wrap(context))?;
    Ok(())
}

#[derive(Clone, Copy)]
pub enum Flag {
    Hidden,
    Pinned,
}

/// IsHidden: any failure reads as not hidden.
pub async fn is_hidden(db: &mut PgConnection, user: &str, channel: &str) -> bool {
    let v: Result<i64, _> = sqlx::query_scalar(
        "SELECT is_hidden FROM user_dm_settings WHERE user_id = $1 AND dm_channel_id = $2",
    )
    .bind(user)
    .bind(channel)
    .fetch_one(db)
    .await;
    // database/sql scans 0/1 into a bool; anything else fails the scan.
    matches!(v, Ok(1))
}

/// SetMutedUntil: the time text as the handler formats it.
pub async fn set_muted_until(
    db: &mut PgConnection,
    user: &str,
    channel: &str,
    until: &str,
) -> DbResult<()> {
    sqlx::query(
        "INSERT INTO user_dm_settings (user_id, dm_channel_id, muted_until) VALUES ($1, $2, $3::timestamptz) \
         ON CONFLICT(user_id, dm_channel_id) DO UPDATE SET muted_until = excluded.muted_until",
    )
    .bind(user)
    .bind(channel)
    .bind(until)
    .execute(db)
    .await.map_err(wrap("failed to set DM muted"))?;
    Ok(())
}

/// DeleteMute.
pub async fn delete_mute(db: &mut PgConnection, user: &str, channel: &str) -> DbResult<()> {
    sqlx::query(
        "UPDATE user_dm_settings SET muted_until = NULL WHERE user_id = $1 AND dm_channel_id = $2",
    )
    .bind(user)
    .bind(channel)
    .execute(db)
    .await
    .map_err(wrap("failed to delete DM mute"))?;
    Ok(())
}

/// GetPinnedChannelIDs.
pub async fn pinned_channel_ids(db: &mut PgConnection, user: &str) -> DbResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT dm_channel_id FROM user_dm_settings WHERE user_id = $1 AND is_pinned = 1",
    )
    .bind(user)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get pinned DM channel ids"))
}

/// GetMutedChannelIDs.
pub async fn muted_channel_ids(db: &mut PgConnection, user: &str) -> DbResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT dm_channel_id FROM user_dm_settings WHERE user_id = $1 \
         AND muted_until IS NOT NULL AND muted_until > CURRENT_TIMESTAMP",
    )
    .bind(user)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to get muted DM channel ids"))
}

// -------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_terms_follow_postgres_search_terms() {
        assert_eq!(
            search_terms(r#" ab "abc" 10%_x a\b ** "#),
            vec!["%abc%", "%10\\%\\_x%", "%a\\\\b%"]
        );
        assert!(search_terms("ab  cd").is_empty());
    }

    #[test]
    fn identities_hash_the_marshalled_list() {
        // sha256 of ["dm","u","c","m"] as json.Marshal writes it.
        let want = hex(&Sha256::digest(br#"["dm","u","c","m"]"#));
        assert_eq!(identity_hash(&["dm", "u", "c", "m"]), want);
    }
}
