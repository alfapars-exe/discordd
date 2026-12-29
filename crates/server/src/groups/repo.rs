//! repository/sqlite_group_dm.go, sqlite_group_send.go,
//! sqlite_group_dm_pins.go, sqlite_group_dm_settings.go,
//! sqlite_group_dm_source_read.go, sqlite_group_notifications.go and
//! sqlite_group_admission.go as they run on PostgreSQL. database/sql's
//! scan rules apply: a NULL into a string, int, bool or time.Time fails.

use super::{Attachment, Group, GroupResult, Message, Reaction, ReadState, SendOp, bare, db};
use crate::auth::user::go_bool;
use crate::epoch_micros;
use crate::goresp::{GoError, Sentinel, Wrap};
use crate::messages::PublicUser;
use sha2::{Digest, Sha256};
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};
use std::collections::HashMap;

fn required<T>(v: Option<T>, what: &str) -> GroupResult<T> {
    v.ok_or_else(|| super::internal("scan", format!("converting NULL {what} is unsupported")))
}

fn get<'r, T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>>(
    r: &'r PgRow,
    i: usize,
) -> GroupResult<T> {
    r.try_get(i).map_err(db)
}

fn need<'r, T: sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres>>(
    r: &'r PgRow,
    i: usize,
    what: &str,
) -> GroupResult<T> {
    required(get::<Option<T>>(r, i)?, what)
}

fn bool_col(r: &PgRow, i: usize) -> GroupResult<bool> {
    go_bool(need::<i64>(r, i, "bool")?).map_err(db)
}

const GROUP_COLUMNS: &str = concat!(
    "id,owner_id,name,icon_url,key_epoch,call_room_key,",
    epoch_micros!("created_at"),
    ",",
    epoch_micros!("updated_at")
);

fn scan_group(r: &PgRow) -> GroupResult<Group> {
    Ok(Group {
        id: need(r, 0, "id")?,
        owner_id: need(r, 1, "owner_id")?,
        name: need(r, 2, "name")?,
        icon_url: get(r, 3)?,
        key_epoch: need(r, 4, "key_epoch")?,
        call_room_key: need(r, 5, "call_room_key")?,
        created_at: Some(need(r, 6, "created_at")?),
        updated_at: Some(need(r, 7, "updated_at")?),
        ..Default::default()
    })
}

/// GetByID.
pub async fn group_by_id(c: &mut PgConnection, id: &str) -> GroupResult<Group> {
    let sql = format!("SELECT {GROUP_COLUMNS} FROM group_dm_channels WHERE id=$1");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(c)
        .await
        .map_err(db)?;
    match row {
        None => Err(bare(Sentinel::NotFound)),
        Some(r) => scan_group(&r),
    }
}

/// IsMember.
pub async fn is_member(c: &mut PgConnection, group: &str, user: &str) -> GroupResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM group_dm_members WHERE group_id=$1 AND user_id=$2",
    )
    .bind(group)
    .bind(user)
    .fetch_one(c)
    .await
    .map_err(db)?;
    Ok(n > 0)
}

/// FilterExisting: the ids that still have a group.
pub async fn existing_groups(c: &mut PgConnection, ids: &[String]) -> GroupResult<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar("SELECT id FROM group_dm_channels WHERE id = ANY($1)")
        .bind(ids)
        .fetch_all(c)
        .await
        .map_err(db)
}

/// FilterExistingMessages: the ids that still have a channel, 1:1 or group
/// message.
pub async fn existing_messages(c: &mut PgConnection, ids: &[String]) -> GroupResult<Vec<String>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    sqlx::query_scalar(
        "SELECT id FROM messages WHERE id = ANY($1) \
         UNION ALL SELECT id FROM dm_messages WHERE id = ANY($1) \
         UNION ALL SELECT id FROM group_dm_messages WHERE id = ANY($1)",
    )
    .bind(ids)
    .fetch_all(c)
    .await
    .map_err(db)
}

/// ListMemberIDs: in joining order.
pub async fn member_ids(c: &mut PgConnection, group: &str) -> GroupResult<Vec<String>> {
    sqlx::query_scalar(
        "SELECT user_id FROM group_dm_members WHERE group_id=$1 ORDER BY joined_at,user_id",
    )
    .bind(group)
    .fetch_all(c)
    .await
    .map_err(db)
}

fn scan_public(r: &PgRow, at: usize) -> GroupResult<PublicUser> {
    Ok(PublicUser {
        id: need(r, at, "id")?,
        username: need(r, at + 1, "username")?,
        display_name: get(r, at + 2)?,
        avatar_url: get(r, at + 3)?,
        status: need(r, at + 4, "status")?,
        custom_status: get(r, at + 5)?,
        created_at: Some(need(r, at + 6, "created_at")?),
    })
}

/// PublicUsersByID.
pub async fn public_users(
    c: &mut PgConnection,
    ids: &[String],
) -> GroupResult<HashMap<String, PublicUser>> {
    let mut found = HashMap::new();
    if ids.is_empty() {
        return Ok(found);
    }
    let rows = sqlx::query(concat!(
        "SELECT id, username, display_name, avatar_url, status, custom_status, ",
        epoch_micros!("created_at"),
        " FROM users WHERE id = ANY($1)"
    ))
    .bind(ids)
    .fetch_all(c)
    .await
    .map_err(db)?;
    for r in &rows {
        let u = scan_public(r, 0)?;
        found.insert(u.id.clone(), u);
    }
    Ok(found)
}

/// ListForUser: each visible group with its ordered member profiles.
pub async fn list_for_user(c: &mut PgConnection, user: &str) -> GroupResult<Vec<Group>> {
    let rows = sqlx::query(concat!(
        "WITH viewer AS MATERIALIZED (",
        "SELECT m.group_id,m.is_muted,m.settings_revision,r.user_id AS reader,r.unread_count,r.revision,r.last_read_source_sequence,",
        "(SELECT msg.id FROM group_dm_messages msg WHERE msg.group_id=m.group_id AND msg.user_id<>m.user_id ",
        "AND msg.source_sequence>r.last_read_source_sequence ORDER BY msg.source_sequence LIMIT 1) AS anchor ",
        "FROM group_dm_members m LEFT JOIN group_dm_reads r ON r.group_id=m.group_id AND r.user_id=m.user_id ",
        "WHERE m.user_id=$1) ",
        "SELECT g.id,g.owner_id,g.name,g.icon_url,g.key_epoch,g.call_room_key,",
        epoch_micros!("g.created_at"),
        ",",
        epoch_micros!("g.updated_at"),
        ",viewer.reader,COALESCE(viewer.unread_count,0)::bigint,COALESCE(viewer.revision,0),COALESCE(viewer.last_read_source_sequence,0),",
        "viewer.anchor,viewer.is_muted::bigint,viewer.settings_revision,",
        "u.id,u.username,u.display_name,u.avatar_url,u.status,u.custom_status,",
        epoch_micros!("u.created_at"),
        " FROM viewer JOIN group_dm_channels g ON g.id=viewer.group_id ",
        "JOIN group_dm_members member ON member.group_id=g.id JOIN users u ON u.id=member.user_id ",
        "ORDER BY g.updated_at DESC,g.id,member.joined_at,member.user_id"
    ))
    .bind(user)
    .fetch_all(c)
    .await
    .map_err(db)?;
    let mut out: Vec<Group> = Vec::new();
    for r in &rows {
        let mut g = scan_group(r)?;
        let reader: Option<String> = get(r, 8)?;
        g.unread_count = need(r, 9, "unread_count")?;
        g.read_revision = need(r, 10, "revision")?;
        g.last_read_source_sequence = need(r, 11, "last_read_source_sequence")?;
        g.oldest_unread_message_id = get(r, 12)?;
        g.is_muted = bool_col(r, 13)?;
        g.settings_revision = need(r, 14, "settings_revision")?;
        let member = scan_public(r, 15)?;
        if reader.is_none() {
            return Err(bare(Sentinel::NotFound));
        }
        g.read_key_epoch = g.key_epoch;
        if out.last().is_none_or(|l| l.id != g.id) {
            g.members = Some(Vec::new());
            out.push(g);
        }
        if let Some(last) = out.last_mut() {
            last.members.get_or_insert_with(Vec::new).push(member);
        }
    }
    Ok(out)
}

/// groupReadState.
pub async fn read_state(c: &mut PgConnection, group: &str, user: &str) -> GroupResult<ReadState> {
    let row = sqlx::query(
        "SELECT r.last_read_message_id,r.last_read_source_sequence,r.unread_count::bigint,r.revision,m.is_muted::bigint,m.settings_revision,g.key_epoch, \
         (SELECT unread.id FROM group_dm_messages unread WHERE unread.group_id=r.group_id AND unread.user_id<>$1 AND unread.source_sequence>r.last_read_source_sequence ORDER BY unread.source_sequence LIMIT 1) \
         FROM group_dm_reads r JOIN group_dm_members m ON m.group_id=r.group_id AND m.user_id=r.user_id JOIN group_dm_channels g ON g.id=r.group_id WHERE r.group_id=$2 AND r.user_id=$3",
    )
    .bind(user)
    .bind(group)
    .bind(user)
    .fetch_optional(c)
    .await
    .map_err(db)?;
    let Some(r) = row else {
        return Err(bare(Sentinel::NotFound));
    };
    Ok(ReadState {
        group_id: group.to_string(),
        last_read_message_id: get(&r, 0)?,
        last_read_source_sequence: need(&r, 1, "last_read_source_sequence")?,
        unread_count: need(&r, 2, "unread_count")?,
        revision: need(&r, 3, "revision")?,
        is_muted: bool_col(&r, 4)?,
        settings_revision: need(&r, 5, "settings_revision")?,
        key_epoch: need(&r, 6, "key_epoch")?,
        oldest_unread_message_id: get(&r, 7)?,
    })
}

/// checkGroupAdmissionScope with the authenticated actor.
fn check_scope(actor: &str, owner: &str) -> GroupResult<()> {
    let trimmed = crate::devices::trim_space(actor);
    if trimmed.is_empty() || actor != trimmed {
        return Err(bare(Sentinel::BadRequest));
    }
    if actor != owner {
        return Err(bare(Sentinel::Forbidden));
    }
    Ok(())
}

/// lockGroupAdmissionFriends: the accepted pair
/// locked until commit, refused when missing or blocked.
async fn lock_admission_friends(
    c: &mut PgConnection,
    actor: &str,
    targets: &[String],
) -> GroupResult<()> {
    let mut ordered = targets.to_vec();
    ordered.sort();
    for target in &ordered {
        if target == actor {
            continue;
        }
        let n = sqlx::query(
            "UPDATE friendships SET status=status WHERE status='accepted' AND ((user_id=$1 AND friend_id=$2) OR (user_id=$3 AND friend_id=$4))",
        )
        .bind(actor)
        .bind(target)
        .bind(target)
        .bind(actor)
        .execute(&mut *c)
        .await
        .map_err(db)?
        .rows_affected();
        if n == 0 {
            return Err(bare(Sentinel::Forbidden));
        }
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM friendships WHERE status='blocked' AND ((user_id=$1 AND friend_id=$2) OR (user_id=$3 AND friend_id=$4)))",
        )
        .bind(actor)
        .bind(target)
        .bind(target)
        .bind(actor)
        .fetch_one(&mut *c)
        .await
        .map_err(db)?;
        if blocked {
            return Err(bare(Sentinel::Forbidden));
        }
    }
    Ok(())
}

/// Create: the group, its members and their read rows in one transaction,
/// then created_at/updated_at read back after the commit.
pub async fn create(
    c: &mut PgConnection,
    g: &mut Group,
    members: &[String],
    actor: &str,
) -> GroupResult<()> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    check_scope(actor, &g.owner_id)?;
    lock_admission_friends(&mut tx, actor, members).await?;
    sqlx::query(
        "INSERT INTO group_dm_channels(id,owner_id,name,key_epoch,call_room_key) VALUES($1,$2,$3,$4,$5)",
    )
    .bind(&g.id)
    .bind(&g.owner_id)
    .bind(&g.name)
    .bind(g.key_epoch)
    .bind(&g.call_room_key)
    .execute(&mut *tx)
    .await
    .wrap("create group")?;
    for id in members {
        sqlx::query("INSERT INTO group_dm_members(group_id,user_id) VALUES($1,$2)")
            .bind(&g.id)
            .bind(id)
            .execute(&mut *tx)
            .await
            .wrap("add group member")?;
        sqlx::query("INSERT INTO group_dm_reads(group_id,user_id) VALUES($1,$2)")
            .bind(&g.id)
            .bind(id)
            .execute(&mut *tx)
            .await
            .wrap("create group read state")?;
    }
    tx.commit().await.map_err(db)?;
    let r = sqlx::query(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        ",",
        epoch_micros!("updated_at"),
        " FROM group_dm_channels WHERE id=$1"
    ))
    .bind(&g.id)
    .fetch_one(&mut *c)
    .await
    .map_err(db)?;
    g.created_at = Some(need(&r, 0, "created_at")?);
    g.updated_at = Some(need(&r, 1, "updated_at")?);
    Ok(())
}

/// DeliverCommittedGroupNotifications: under the group lock, the unread
/// incoming-message inbox rows of one message (members only), each with its
/// actor. `deliver(user, notification)` runs on each row before the commit,
/// while the lock is still held: a membership removal waits for it, so a
/// removed member gets no push after the removal is acknowledged. The rows
/// were committed with the message; a failed commit here is reported after
/// the pushes went out, as in Go.
pub async fn committed_notifications(
    c: &mut PgConnection,
    group: &str,
    message: &str,
    mut deliver: impl FnMut(&str, &str),
) -> GroupResult<()> {
    use sqlx::Connection;
    // The caller only logs this error: it keeps the driver's text, as Go's
    // does.
    let db = |e: sqlx::Error| GoError::chain(Sentinel::Internal, crate::logx::db_err_text(&e));
    let scan = |e: sqlx::Error| {
        GoError::chain(
            Sentinel::Internal,
            format!(
                "failed to scan notification: {}",
                crate::logx::db_err_text(&e)
            ),
        )
    };
    let mut tx = c.begin().await.map_err(db)?;
    // lockGroupDM, with the driver's text kept.
    let locked = sqlx::query("UPDATE group_dm_channels SET key_epoch=key_epoch WHERE id=$1")
        .bind(group)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
    if locked != 1 {
        return Err(bare(Sentinel::NotFound));
    }
    let sql = concat!(
        "SELECT n.id,n.user_id,n.kind,n.actor_id,n.server_id,n.channel_id,n.message_id,n.dm_channel_id,n.payload,",
        crate::epoch_micros!("n.read_at"),
        ",",
        crate::epoch_micros!("n.created_at"),
        ",n.group_dm_channel_id,u.id,u.username,u.display_name,u.avatar_url,u.status,u.custom_status,",
        crate::epoch_micros!("u.created_at"),
        " FROM notifications n JOIN group_dm_members gm ON gm.group_id=n.group_dm_channel_id AND gm.user_id=n.user_id \
         JOIN group_dm_messages src ON src.group_id=gm.group_id AND src.id=n.message_id AND src.user_id=n.actor_id \
         LEFT JOIN users u ON u.id=n.actor_id \
         WHERE n.group_dm_channel_id=$1 AND n.message_id=$2 AND n.kind='system' AND n.payload=$3 AND n.read_at IS NULL"
    );
    let rows = sqlx::query(sql)
        .bind(group)
        .bind(message)
        .bind(INCOMING_PAYLOAD)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    // Every row is scanned before the first push: a scan failure sends
    // nothing.
    let mut out: Vec<(String, String)> = Vec::with_capacity(rows.len());
    for row in &rows {
        let user: String = row.try_get(1).map_err(scan)?;
        out.push((user, crate::notifications::scan_row(row).map_err(scan)?));
    }
    for (user, json) in &out {
        deliver(user, json);
    }
    tx.commit().await.map_err(db)
}

/// lockGroupDM: 404 for a missing group.
async fn lock_group(c: &mut PgConnection, id: &str) -> GroupResult<()> {
    let n = sqlx::query("UPDATE group_dm_channels SET key_epoch=key_epoch WHERE id=$1")
        .bind(id)
        .execute(c)
        .await
        .map_err(db)?
        .rows_affected();
    if n != 1 {
        return Err(bare(Sentinel::NotFound));
    }
    Ok(())
}

/// changeMember: admission (with the owner's scope and the friendship lock)
/// or removal, then the key epoch rotated; returns the new epoch.
pub async fn change_member(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    add_by: Option<&str>,
) -> GroupResult<i64> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    lock_group(&mut tx, group).await?;
    if let Some(actor) = add_by {
        let owner: String =
            sqlx::query_scalar("SELECT owner_id FROM group_dm_channels WHERE id=$1")
                .bind(group)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        check_scope(actor, &owner)?;
        lock_admission_friends(&mut tx, actor, &[user.to_string()]).await?;
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM group_dm_members WHERE group_id=$1")
                .bind(group)
                .fetch_one(&mut *tx)
                .await
                .map_err(db)?;
        if count >= 10 {
            return Err(GoError::new(
                Sentinel::Conflict,
                "group member limit reached",
            ));
        }
    }
    let changed = if add_by.is_some() {
        sqlx::query("INSERT INTO group_dm_members(group_id,user_id) VALUES($1,$2) ON CONFLICT(group_id,user_id) DO NOTHING")
    } else {
        sqlx::query("DELETE FROM group_dm_members WHERE group_id=$1 AND user_id=$2")
    }
    .bind(group)
    .bind(user)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if changed == 0 {
        return Err(bare(Sentinel::Conflict));
    }
    if add_by.is_some() {
        sqlx::query("INSERT INTO group_dm_reads(group_id,user_id,last_read_source_sequence) SELECT $1,$2,last_source_sequence FROM group_dm_channels WHERE id=$3 ON CONFLICT(group_id,user_id) DO NOTHING")
            .bind(group)
            .bind(user)
            .bind(group)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    } else {
        sqlx::query("DELETE FROM group_dm_reads WHERE group_id=$1 AND user_id=$2")
            .bind(group)
            .bind(user)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    let updated = sqlx::query(
        "UPDATE group_dm_channels SET key_epoch=key_epoch+1,updated_at=CURRENT_TIMESTAMP WHERE id=$1",
    )
    .bind(group)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if updated == 0 {
        return Err(bare(Sentinel::NotFound));
    }
    let epoch: i64 = sqlx::query_scalar("SELECT key_epoch FROM group_dm_channels WHERE id=$1")
        .bind(group)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok(epoch)
}

/// UpdateProfile.
pub async fn update_profile(
    c: &mut PgConnection,
    id: &str,
    name: &str,
    icon: Option<&str>,
) -> GroupResult<()> {
    let n = sqlx::query(
        "UPDATE group_dm_channels SET name=$1,icon_url=$2,updated_at=CURRENT_TIMESTAMP WHERE id=$3",
    )
    .bind(name)
    .bind(icon)
    .bind(id)
    .execute(c)
    .await
    .map_err(db)?
    .rows_affected();
    if n == 0 {
        return Err(bare(Sentinel::NotFound));
    }
    Ok(())
}

/// TransferOwner.
pub async fn transfer_owner(c: &mut PgConnection, id: &str, user: &str) -> GroupResult<()> {
    let n = sqlx::query(
        "UPDATE group_dm_channels SET owner_id=$1,updated_at=CURRENT_TIMESTAMP WHERE id=$2 AND EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=$3 AND user_id=$4)",
    )
    .bind(user)
    .bind(id)
    .bind(id)
    .bind(user)
    .execute(c)
    .await
    .map_err(db)?
    .rows_affected();
    if n == 0 {
        return Err(bare(Sentinel::NotFound));
    }
    Ok(())
}

/// Delete.
pub async fn delete_group(c: &mut PgConnection, id: &str) -> GroupResult<()> {
    let n = sqlx::query("DELETE FROM group_dm_channels WHERE id=$1")
        .bind(id)
        .execute(c)
        .await
        .map_err(db)?
        .rows_affected();
    if n == 0 {
        return Err(bare(Sentinel::NotFound));
    }
    Ok(())
}

/// GetAttachmentFileURLsByGroup.
pub async fn group_file_urls(c: &mut PgConnection, group: &str) -> GroupResult<Vec<String>> {
    sqlx::query_scalar("SELECT a.file_url FROM group_dm_attachments a JOIN group_dm_messages m ON m.id=a.group_message_id WHERE m.group_id=$1")
        .bind(group)
        .fetch_all(c)
        .await
        .map_err(db)
}

const MESSAGE_COLUMNS: &str = concat!(
    "id,group_id,user_id,content,encryption_version::bigint,ciphertext,sender_device_id,e2ee_metadata,key_epoch,reply_to_id,",
    epoch_micros!("edited_at"),
    ",",
    epoch_micros!("created_at"),
    ",source_sequence"
);

fn scan_message(r: &PgRow) -> GroupResult<Message> {
    Ok(Message {
        id: need(r, 0, "id")?,
        group_id: need(r, 1, "group_id")?,
        user_id: need(r, 2, "user_id")?,
        content: get(r, 3)?,
        encryption_version: need(r, 4, "encryption_version")?,
        ciphertext: get(r, 5)?,
        sender_device_id: get(r, 6)?,
        e2ee_metadata: get(r, 7)?,
        key_epoch: need(r, 8, "key_epoch")?,
        reply_to_id: get(r, 9)?,
        edited_at: get(r, 10)?,
        created_at: Some(need(r, 11, "created_at")?),
        source_sequence: need(r, 12, "source_sequence")?,
        ..Default::default()
    })
}

/// GetMessage: within the group, 404 otherwise.
pub async fn message(c: &mut PgConnection, group: &str, id: &str) -> GroupResult<Message> {
    let sql =
        format!("SELECT {MESSAGE_COLUMNS} FROM group_dm_messages WHERE id=$1 AND group_id=$2");
    let row = sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .bind(group)
        .fetch_optional(c)
        .await
        .map_err(db)?;
    match row {
        None => Err(bare(Sentinel::NotFound)),
        Some(r) => scan_message(&r),
    }
}

/// ListMessages: newest first, before an anchor of this group.
pub async fn list_messages(
    c: &mut PgConnection,
    group: &str,
    before: &str,
    limit: i64,
) -> GroupResult<Vec<Message>> {
    let rows = if before.is_empty() {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM group_dm_messages WHERE group_id=$1 ORDER BY source_sequence DESC LIMIT $2"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(group)
            .bind(limit)
            .fetch_all(c)
            .await
    } else {
        let sql = format!(
            "SELECT {MESSAGE_COLUMNS} FROM group_dm_messages WHERE group_id=$1 AND EXISTS (SELECT 1 FROM group_dm_messages anchor WHERE anchor.id=$2 AND anchor.group_id=$3 \
             AND group_dm_messages.source_sequence<anchor.source_sequence) ORDER BY source_sequence DESC LIMIT $4"
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(group)
            .bind(before)
            .bind(group)
            .bind(limit)
            .fetch_all(c)
            .await
    }
    .map_err(db)?;
    rows.iter().map(scan_message).collect()
}

/// GetMessagesAround: an ascending window; (items, has more before, after).
pub async fn messages_around(
    c: &mut PgConnection,
    group: &str,
    anchor: &str,
    mut limit: i64,
) -> GroupResult<(Vec<Message>, bool, bool)> {
    let exists: Option<i32> =
        sqlx::query_scalar("SELECT 1 FROM group_dm_messages WHERE id=$1 AND group_id=$2")
            .bind(anchor)
            .bind(group)
            .fetch_optional(&mut *c)
            .await
            .map_err(db)?;
    if exists.is_none() {
        return Err(bare(Sentinel::NotFound));
    }
    if limit <= 0 || limit > 100 {
        limit = 50;
    }
    let half = limit / 2;
    let after_count = limit - half;
    let read = |cmp: &str, order: &str| {
        format!(
            "SELECT {MESSAGE_COLUMNS} FROM group_dm_messages WHERE group_id=$1 AND source_sequence{cmp}(SELECT source_sequence FROM group_dm_messages WHERE id=$2 AND group_id=$3) ORDER BY source_sequence {order} LIMIT $4"
        )
    };
    let mut older = sqlx::query(sqlx::AssertSqlSafe(read("<", "DESC")))
        .bind(group)
        .bind(anchor)
        .bind(group)
        .bind(half + 1)
        .fetch_all(&mut *c)
        .await
        .map_err(db)?
        .iter()
        .map(scan_message)
        .collect::<GroupResult<Vec<_>>>()?;
    let more_before = older.len() as i64 > half;
    older.truncate(half as usize);
    let mut newer = sqlx::query(sqlx::AssertSqlSafe(read(">=", "ASC")))
        .bind(group)
        .bind(anchor)
        .bind(group)
        .bind(after_count + 1)
        .fetch_all(&mut *c)
        .await
        .map_err(db)?
        .iter()
        .map(scan_message)
        .collect::<GroupResult<Vec<_>>>()?;
    let more_after = newer.len() as i64 > after_count;
    newer.truncate(after_count as usize);
    older.reverse();
    older.extend(newer);
    Ok((older, more_before, more_after))
}

/// GetReactions: grouped per message by emoji in first-seen order.
pub async fn reactions(
    c: &mut PgConnection,
    ids: &[String],
) -> GroupResult<HashMap<String, Vec<Reaction>>> {
    let mut out: HashMap<String, Vec<Reaction>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    // Go binds each id as its own placeholder; ANY keeps the same rows.
    let rows = sqlx::query(
        "SELECT group_message_id,emoji,user_id FROM group_dm_reactions WHERE group_message_id = ANY($1) ORDER BY created_at",
    )
    .bind(ids)
    .fetch_all(c)
    .await
    .map_err(db)?;
    for r in &rows {
        let mid: String = need(r, 0, "group_message_id")?;
        let emoji: String = need(r, 1, "emoji")?;
        let uid: String = need(r, 2, "user_id")?;
        let groups = out.entry(mid).or_default();
        let idx = match groups.iter().position(|g| g.emoji == emoji) {
            Some(i) => i,
            None => {
                groups.push(Reaction {
                    emoji,
                    ..Default::default()
                });
                groups.len() - 1
            }
        };
        groups[idx].count += 1;
        groups[idx].users.push(uid);
    }
    Ok(out)
}

/// GetAttachments.
pub async fn attachments(
    c: &mut PgConnection,
    ids: &[String],
) -> GroupResult<HashMap<String, Vec<Attachment>>> {
    let mut out: HashMap<String, Vec<Attachment>> = HashMap::new();
    if ids.is_empty() {
        return Ok(out);
    }
    let rows = sqlx::query(concat!(
        "SELECT id,group_message_id,filename,file_url,file_size,mime_type,",
        epoch_micros!("created_at"),
        ",file_key_index::bigint FROM group_dm_attachments WHERE group_message_id = ANY($1) ORDER BY created_at,id"
    ))
    .bind(ids)
    .fetch_all(c)
    .await
    .map_err(db)?;
    for r in &rows {
        let a = Attachment {
            id: need(r, 0, "id")?,
            group_message_id: need(r, 1, "group_message_id")?,
            filename: need(r, 2, "filename")?,
            file_url: need(r, 3, "file_url")?,
            file_size: get(r, 4)?,
            mime_type: get(r, 5)?,
            created_at: Some(need(r, 6, "created_at")?),
            file_key_index: get(r, 7)?,
        };
        out.entry(a.group_message_id.clone()).or_default().push(a);
    }
    Ok(out)
}

const INCOMING_PAYLOAD: &str = r#"{"action":"incoming_message","source":"group"}"#;

/// markGroupNotificationsRead.
async fn mark_notifications_read(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    watermark: i64,
) -> GroupResult<()> {
    sqlx::query("UPDATE notifications SET read_at=COALESCE(read_at,CURRENT_TIMESTAMP) WHERE user_id=$1 AND group_dm_channel_id=$2 AND kind='system' AND payload=$3 AND message_id IN(SELECT id FROM group_dm_messages WHERE group_id=$4 AND source_sequence<=$5)")
        .bind(user)
        .bind(group)
        .bind(INCOMING_PAYLOAD)
        .bind(group)
        .bind(watermark)
        .execute(c)
        .await
        .map_err(db)?;
    Ok(())
}

/// refreshGroupReadCounts.
async fn refresh_read_counts(c: &mut PgConnection, group: &str) -> GroupResult<()> {
    sqlx::query("UPDATE group_dm_reads SET last_read_message_id=(SELECT seen.id FROM group_dm_messages seen WHERE seen.group_id=group_dm_reads.group_id AND seen.source_sequence<=group_dm_reads.last_read_source_sequence ORDER BY seen.source_sequence DESC LIMIT 1), \
         unread_count=(SELECT COUNT(*) FROM group_dm_messages unread WHERE unread.group_id=group_dm_reads.group_id AND unread.user_id<>group_dm_reads.user_id AND unread.source_sequence>group_dm_reads.last_read_source_sequence),revision=revision+1,updated_at=CURRENT_TIMESTAMP WHERE group_id=$1")
        .bind(group)
        .execute(c)
        .await
        .map_err(db)?;
    Ok(())
}

/// The inbox row id of a group message for one recipient.
pub fn incoming_notification_id(recipient: &str, group: &str, message: &str) -> String {
    use crate::goresp::json_string;
    let identity = format!(
        "[\"group\",{},{},{}]",
        json_string(recipient),
        json_string(group),
        json_string(message)
    );
    format!(
        "group-message-{}",
        crate::auth::repo::hex_lower(&Sha256::digest(identity.as_bytes()))
    )
}

/// readGroupSend.
async fn read_send(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    key: &str,
) -> GroupResult<SendOp> {
    let row = sqlx::query(concat!(
        "SELECT group_id,user_id,request_id,request_hash,message_id,file_count::bigint,phase,failed_indices,",
        epoch_micros!("created_at"),
        ",",
        epoch_micros!("updated_at"),
        ",",
        epoch_micros!("cancelled_at"),
        " FROM group_dm_send_operations WHERE group_id=$1 AND user_id=$2 AND request_id=$3"
    ))
    .bind(group)
    .bind(user)
    .bind(key)
    .fetch_optional(c)
    .await
    .map_err(db)?;
    let Some(r) = row else {
        return Err(bare(Sentinel::NotFound));
    };
    let _: String = need(&r, 1, "user_id")?;
    let mut op = SendOp {
        group_id: need(&r, 0, "group_id")?,
        request_id: need(&r, 2, "request_id")?,
        request_hash: need(&r, 3, "request_hash")?,
        message_id: need(&r, 4, "message_id")?,
        file_count: need(&r, 5, "file_count")?,
        phase: need(&r, 6, "phase")?,
        created_at: Some(need(&r, 8, "created_at")?),
        updated_at: Some(need(&r, 9, "updated_at")?),
        ..Default::default()
    };
    let failed: String = need(&r, 7, "failed_indices")?;
    let cancelled: Option<i64> = get(&r, 10)?;
    if cancelled.is_some() {
        op.phase = "cancelled".into();
    }
    op.failed_indices = parse_int_list(&failed)
        .ok_or_else(|| super::internal("read group send outcome", "bad failed_indices"))?;
    Ok(op)
}

/// json.Unmarshal into []int: None is an error; Some(None) a `null`.
fn parse_int_list(raw: &str) -> Option<Option<Vec<i64>>> {
    use crate::gojson::Value;
    match crate::gojson::parse_document(raw.as_bytes())? {
        Value::Null => Some(None),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for v in items {
                match v {
                    Value::Null => out.push(0),
                    Value::Num(n) => out.push(crate::gojson::go_int(&n)?),
                    _ => return None,
                }
            }
            Some(Some(out))
        }
        _ => None,
    }
}

/// GetSendOperation.
pub async fn send_op(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    key: &str,
) -> GroupResult<SendOp> {
    read_send(c, group, user, key).await
}

/// CreateMessage: under the group's epoch and membership fence, the
/// message (bound to its prepared operation), the recipients' inbox rows,
/// the author's read watermark and every member's counts, in one
/// transaction.
pub async fn create_message(
    c: &mut PgConnection,
    m: &mut Message,
    send_request: &str,
) -> GroupResult<()> {
    use sqlx::Connection;
    if m.id.is_empty() && send_request.is_empty() {
        m.id = crate::auth::repo::random_hex(8);
    }
    let mut tx = c.begin().await.map_err(db)?;
    let n = sqlx::query("UPDATE group_dm_channels SET key_epoch=key_epoch WHERE id=$1 AND key_epoch=$2 AND EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=$3 AND user_id=$4)")
        .bind(&m.group_id)
        .bind(m.key_epoch)
        .bind(&m.group_id)
        .bind(&m.user_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
    if n != 1 {
        return Err(bare(Sentinel::Conflict));
    }
    if !send_request.is_empty() {
        let locked = sqlx::query("UPDATE group_dm_send_operations SET phase=phase WHERE group_id=$1 AND user_id=$2 AND request_id=$3 AND phase='prepared' AND cancelled_at IS NULL")
            .bind(&m.group_id)
            .bind(&m.user_id)
            .bind(send_request)
            .execute(&mut *tx)
            .await
            .map_err(db)?
            .rows_affected();
        if locked != 1 {
            return Err(bare(Sentinel::Conflict));
        }
        let op = read_send(&mut tx, &m.group_id, &m.user_id, send_request).await?;
        if !m.id.is_empty() && m.id != op.message_id {
            return Err(bare(Sentinel::Conflict));
        }
        m.id = op.message_id;
    }
    sqlx::query("INSERT INTO group_dm_messages(id,group_id,user_id,content,encryption_version,ciphertext,sender_device_id,e2ee_metadata,key_epoch,reply_to_id,source_sequence) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)")
        .bind(&m.id)
        .bind(&m.group_id)
        .bind(&m.user_id)
        .bind(&m.content)
        .bind(m.encryption_version)
        .bind(&m.ciphertext)
        .bind(&m.sender_device_id)
        .bind(&m.e2ee_metadata)
        .bind(m.key_epoch)
        .bind(&m.reply_to_id)
        .bind(m.source_sequence)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let r = sqlx::query(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        ",source_sequence FROM group_dm_messages WHERE id=$1"
    ))
    .bind(&m.id)
    .fetch_one(&mut *tx)
    .await
    .map_err(db)?;
    m.created_at = Some(need(&r, 0, "created_at")?);
    m.source_sequence = need(&r, 1, "source_sequence")?;
    // insertGroupMessageNotifications.
    let recipients: Vec<String> = sqlx::query_scalar("SELECT gm.user_id FROM group_dm_members gm JOIN users u ON u.id=gm.user_id WHERE gm.group_id=$1 AND gm.user_id<>$2 AND u.deleted_at IS NULL")
        .bind(&m.group_id)
        .bind(&m.user_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(db)?;
    for recipient in &recipients {
        let id = incoming_notification_id(recipient, &m.group_id, &m.id);
        sqlx::query("INSERT INTO notifications(id,user_id,kind,actor_id,message_id,group_dm_channel_id,payload) VALUES($1,$2,'system',$3,$4,$5,$6) ON CONFLICT(id) DO NOTHING")
            .bind(&id)
            .bind(recipient)
            .bind(&m.user_id)
            .bind(&m.id)
            .bind(&m.group_id)
            .bind(INCOMING_PAYLOAD)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    mark_notifications_read(&mut tx, &m.group_id, &m.user_id, m.source_sequence).await?;
    sqlx::query("UPDATE group_dm_reads SET last_read_source_sequence=CASE WHEN last_read_source_sequence<$1 THEN $2 ELSE last_read_source_sequence END WHERE group_id=$3 AND user_id=$4")
        .bind(m.source_sequence)
        .bind(m.source_sequence)
        .bind(&m.group_id)
        .bind(&m.user_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    refresh_read_counts(&mut tx, &m.group_id).await?;
    if !send_request.is_empty() {
        sqlx::query("UPDATE group_dm_send_operations SET phase='committed',updated_at=CURRENT_TIMESTAMP WHERE group_id=$1 AND user_id=$2 AND request_id=$3")
            .bind(&m.group_id)
            .bind(&m.user_id)
            .bind(send_request)
            .execute(&mut *tx)
            .await
            .map_err(db)?;
    }
    tx.commit().await.map_err(db)
}

/// UpdateMessage: under the same fence as a send.
pub async fn update_message(
    c: &mut PgConnection,
    group: &str,
    id: &str,
    user: &str,
    req: &super::service::EditReq,
) -> GroupResult<()> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    let n = sqlx::query("UPDATE group_dm_channels SET key_epoch=key_epoch WHERE id=$1 AND key_epoch=$2 AND EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=$3 AND user_id=$4)")
        .bind(group)
        .bind(req.key_epoch)
        .bind(group)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
    if n != 1 {
        return Err(bare(Sentinel::Conflict));
    }
    let n = sqlx::query("UPDATE group_dm_messages SET content=NULL,ciphertext=$1,sender_device_id=$2,e2ee_metadata=$3,key_epoch=$4,edited_at=CURRENT_TIMESTAMP WHERE id=$5 AND group_id=$6 AND user_id=$7")
        .bind(&req.ciphertext)
        .bind(&req.sender_device_id)
        .bind(&req.e2ee_metadata)
        .bind(req.key_epoch)
        .bind(id)
        .bind(group)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?
        .rows_affected();
    if n == 0 {
        return Err(bare(Sentinel::NotFound));
    }
    tx.commit().await.map_err(db)
}

/// DeleteMessage: the author's message, its send operation marked deleted,
/// the counts refreshed.
pub async fn delete_message(
    c: &mut PgConnection,
    group: &str,
    id: &str,
    user: &str,
) -> GroupResult<()> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    lock_group(&mut tx, group).await?;
    let created: Option<Option<i64>> = sqlx::query_scalar(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM group_dm_messages WHERE id=$1 AND group_id=$2 AND user_id=$3"
    ))
    .bind(id)
    .bind(group)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    match created {
        None => return Err(bare(Sentinel::NotFound)),
        Some(v) => {
            required(v, "created_at")?;
        }
    }
    sqlx::query("UPDATE group_dm_send_operations SET phase='deleted',failed_indices='[]',updated_at=CURRENT_TIMESTAMP WHERE message_id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("DELETE FROM group_dm_messages WHERE id=$1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    refresh_read_counts(&mut tx, group).await?;
    tx.commit().await.map_err(db)
}

/// ToggleReaction: true when added.
pub async fn toggle_reaction(
    c: &mut PgConnection,
    message: &str,
    user: &str,
    emoji: &str,
) -> GroupResult<bool> {
    let n = sqlx::query(
        "DELETE FROM group_dm_reactions WHERE group_message_id=$1 AND user_id=$2 AND emoji=$3",
    )
    .bind(message)
    .bind(user)
    .bind(emoji)
    .execute(&mut *c)
    .await
    .map_err(db)?
    .rows_affected();
    if n > 0 {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO group_dm_reactions(id,group_message_id,user_id,emoji) VALUES($1,$2,$3,$4)",
    )
    .bind(crate::auth::repo::random_hex(8))
    .bind(message)
    .bind(user)
    .bind(emoji)
    .execute(c)
    .await
    .map_err(db)?;
    Ok(true)
}

/// CreateReactionIfAbsent: one inbox row per recipient, actor, message and
/// emoji; true when a row was written.
pub async fn create_reaction_notification(
    c: &mut PgConnection,
    recipient: &str,
    actor: &str,
    message: &str,
    emoji: &str,
    payload: &str,
) -> GroupResult<Option<String>> {
    use crate::goresp::json_string;
    let identity = format!(
        "[{},{},{},{}]",
        json_string(recipient),
        json_string(actor),
        json_string(message),
        json_string(emoji)
    );
    let id = format!(
        "reaction-{}",
        crate::auth::repo::hex_lower(&Sha256::digest(identity.as_bytes()))
    );
    let n = sqlx::query("INSERT INTO notifications(id,user_id,kind,actor_id,server_id,channel_id,message_id,dm_channel_id,payload) \
         SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9 WHERE NOT EXISTS (SELECT 1 FROM notifications WHERE user_id=$10 AND kind=$11 AND actor_id=$12 AND message_id=$13 AND payload=$14) ON CONFLICT(id) DO NOTHING")
        .bind(&id)
        .bind(recipient)
        .bind("system")
        .bind(actor)
        .bind(None::<String>)
        .bind(None::<String>)
        .bind(message)
        .bind(None::<String>)
        .bind(payload)
        .bind(recipient)
        .bind("system")
        .bind(actor)
        .bind(message)
        .bind(payload)
        .execute(c)
        .await;
    match n {
        Ok(r) if r.rows_affected() > 0 => Ok(Some(id)),
        Ok(_) => Ok(None),
        Err(e) => {
            crate::logx::Rec::warn("service.reaction", "reaction notification create failed")
                .err("err", &crate::logx::err_text(&e))
                .log();
            Ok(None)
        }
    }
}

/// verifyGroupKeyEpoch.
async fn verify_epoch(c: &mut PgConnection, group: &str, expected: Option<i64>) -> GroupResult<()> {
    let Some(expected) = expected else {
        return Ok(());
    };
    if expected <= 0 {
        return Err(bare(Sentinel::BadRequest));
    }
    let actual: i64 = sqlx::query_scalar("SELECT key_epoch FROM group_dm_channels WHERE id=$1")
        .bind(group)
        .fetch_one(c)
        .await
        .map_err(db)?;
    if actual != expected {
        return Err(bare(Sentinel::Conflict));
    }
    Ok(())
}

/// SetMuted: the member's own setting, revised only when it changes.
pub async fn set_muted(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    muted: bool,
    expected: Option<i64>,
) -> GroupResult<ReadState> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    lock_group(&mut tx, group).await?;
    verify_epoch(&mut tx, group, expected).await?;
    let value = i64::from(muted);
    sqlx::query("UPDATE group_dm_members SET is_muted=$1,settings_revision=settings_revision+1 WHERE group_id=$2 AND user_id=$3 AND is_muted<>$4")
        .bind(value as i32)
        .bind(group)
        .bind(user)
        .bind(value as i32)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let state = read_state(&mut tx, group, user).await?;
    tx.commit().await.map_err(db)?;
    Ok(state)
}

/// setReadCursor: read up to a message (never backwards) or, for unread,
/// to just before it.
pub async fn set_read_cursor(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    message: Option<&str>,
    unread: bool,
    expected: Option<i64>,
) -> GroupResult<ReadState> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    lock_group(&mut tx, group).await?;
    verify_epoch(&mut tx, group, expected).await?;
    let watermark: Option<i64> = sqlx::query_scalar(
        "SELECT last_read_source_sequence FROM group_dm_reads WHERE group_id=$1 AND user_id=$2",
    )
    .bind(group)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await
    .map_err(db)?;
    let Some(mut watermark) = watermark else {
        return Err(bare(Sentinel::NotFound));
    };
    let target: Option<Option<i64>> = match message {
        None => {
            sqlx::query_scalar("SELECT last_source_sequence FROM group_dm_channels WHERE id=$1")
                .bind(group)
                .fetch_optional(&mut *tx)
                .await
                .map(|v: Option<i64>| v.map(Some))
        }
        Some(id) => {
            sqlx::query_scalar(
                "SELECT source_sequence FROM group_dm_messages WHERE id=$1 AND group_id=$2",
            )
            .bind(id)
            .bind(group)
            .fetch_optional(&mut *tx)
            .await
        }
    }
    .map_err(db)?;
    let Some(target) = target else {
        return Err(bare(Sentinel::NotFound));
    };
    let mut target = required(target, "source_sequence")?;
    if unread {
        if target > 0 {
            target -= 1;
        }
        watermark = target;
    } else if target > watermark {
        watermark = target;
    }
    sqlx::query("UPDATE group_dm_reads SET last_read_source_sequence=$1,last_read_message_id=(SELECT id FROM group_dm_messages WHERE group_id=$2 AND source_sequence<=$3 ORDER BY source_sequence DESC LIMIT 1), \
         unread_count=(SELECT COUNT(*) FROM group_dm_messages WHERE group_id=$4 AND user_id<>$5 AND source_sequence>$6),revision=revision+1,updated_at=CURRENT_TIMESTAMP WHERE group_id=$7 AND user_id=$8")
        .bind(watermark)
        .bind(group)
        .bind(watermark)
        .bind(group)
        .bind(user)
        .bind(watermark)
        .bind(group)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    if !unread {
        mark_notifications_read(&mut tx, group, user, watermark).await?;
    }
    let state = read_state(&mut tx, group, user).await?;
    tx.commit().await.map_err(db)?;
    Ok(state)
}

/// SetMessagePinned (PostgreSQL branch: the group row locked for a pin).
pub async fn set_pinned(
    c: &mut PgConnection,
    group: &str,
    message_id: &str,
    user: &str,
    pinned: bool,
) -> GroupResult<()> {
    use sqlx::Connection;
    if !is_member(c, group, user).await? {
        return Err(bare(Sentinel::Forbidden));
    }
    message(c, group, message_id).await?;
    if !pinned {
        let n = sqlx::query("DELETE FROM group_dm_pins WHERE group_id=$1 AND message_id=$2 AND EXISTS (SELECT 1 FROM group_dm_members WHERE group_id=$3 AND user_id=$4)")
            .bind(group)
            .bind(message_id)
            .bind(group)
            .bind(user)
            .execute(&mut *c)
            .await
            .map_err(db)?
            .rows_affected();
        if n > 0 {
            return Ok(());
        }
        if !is_member(c, group, user).await? {
            return Err(bare(Sentinel::Forbidden));
        }
        return Ok(());
    }
    let mut tx = c.begin().await.map_err(db)?;
    let locked: Option<String> =
        sqlx::query_scalar("SELECT id FROM group_dm_channels WHERE id=$1 FOR UPDATE")
            .bind(group)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
    if locked.is_none() {
        // database/sql's ErrNoRows, unwrapped: a plain 500.
        return Err(super::internal("pin", "sql: no rows in result set"));
    }
    let n = sqlx::query(
        "INSERT INTO group_dm_pins(group_id,message_id,pinned_by) \
         SELECT m.group_id,m.id,$1 FROM group_dm_messages m WHERE m.group_id=$2 AND m.id=$3 \
         AND EXISTS (SELECT 1 FROM group_dm_members WHERE group_id=m.group_id AND user_id=$4) \
         AND (SELECT COUNT(*) FROM group_dm_pins WHERE group_id=m.group_id)<$5 \
         ON CONFLICT(group_id,message_id) DO NOTHING",
    )
    .bind(user)
    .bind(group)
    .bind(message_id)
    .bind(user)
    .bind(50i64)
    .execute(&mut *tx)
    .await
    .map_err(db)?
    .rows_affected();
    if n == 0 {
        if !is_member(&mut tx, group, user).await? {
            return Err(bare(Sentinel::Forbidden));
        }
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM group_dm_pins WHERE group_id=$1 AND message_id=$2)",
        )
        .bind(group)
        .bind(message_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(db)?;
        if !exists {
            message(&mut tx, group, message_id).await?;
            return Err(GoError::new(
                Sentinel::BadRequest,
                "group has reached the maximum number of pins (50)",
            ));
        }
    }
    tx.commit().await.map_err(db)
}

/// ListPinnedMessages: newest pin first.
pub async fn pinned(c: &mut PgConnection, group: &str, user: &str) -> GroupResult<Vec<Message>> {
    if !is_member(c, group, user).await? {
        return Err(bare(Sentinel::Forbidden));
    }
    let rows = sqlx::query(concat!(
        "SELECT m.id,m.group_id,m.user_id,m.content,m.encryption_version::bigint,m.ciphertext,m.sender_device_id,m.e2ee_metadata,m.key_epoch,m.reply_to_id,",
        epoch_micros!("m.edited_at"),
        ",",
        epoch_micros!("m.created_at"),
        ",m.source_sequence FROM group_dm_messages m JOIN group_dm_pins p ON p.message_id=m.id AND p.group_id=m.group_id ",
        "WHERE m.group_id=$1 AND EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=m.group_id AND user_id=$2) ",
        "ORDER BY p.created_at DESC,p.message_id DESC"
    ))
    .bind(group)
    .bind(user)
    .fetch_all(c)
    .await
    .map_err(db)?;
    rows.iter().map(scan_message).collect()
}

/// PrepareSend: the operation row for a member (or the existing one);
/// a different hash or file count is a conflict.
pub async fn prepare_send(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    key: &str,
    hash: &str,
    count: i64,
) -> GroupResult<SendOp> {
    let hex_ok = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    if !super::valid_request_id(key) || !hex_ok || !(0..=10).contains(&count) {
        return Err(bare(Sentinel::BadRequest));
    }
    sqlx::query("INSERT INTO group_dm_send_operations(group_id,user_id,request_id,request_hash,message_id,file_count) SELECT $1,$2,$3,$4,$5,$6::integer WHERE EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=$7 AND user_id=$8) ON CONFLICT(group_id,user_id,request_id) DO NOTHING")
        .bind(group)
        .bind(user)
        .bind(key)
        .bind(hash)
        .bind(crate::auth::repo::random_hex(8))
        .bind(count)
        .bind(group)
        .bind(user)
        .execute(&mut *c)
        .await
        .map_err(db)?;
    let op = read_send(c, group, user, key).await?;
    if op.request_hash != hash || op.file_count != count {
        return Err(bare(Sentinel::Conflict));
    }
    Ok(op)
}

/// CancelSend: a tombstone for an unknown request, a prepared one cancelled.
pub async fn cancel_send(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    key: &str,
) -> GroupResult<SendOp> {
    use sqlx::Connection;
    if !super::valid_request_id(key) {
        return Err(bare(Sentinel::BadRequest));
    }
    let id = crate::auth::repo::random_hex(8);
    let mut tx = c.begin().await.map_err(db)?;
    sqlx::query("INSERT INTO group_dm_send_operations(group_id,user_id,request_id,request_hash,message_id,file_count,cancelled_at) SELECT $1,$2,$3,$4,$5,0,CURRENT_TIMESTAMP WHERE EXISTS(SELECT 1 FROM group_dm_members WHERE group_id=$6 AND user_id=$7) ON CONFLICT(group_id,user_id,request_id) DO NOTHING")
        .bind(group)
        .bind(user)
        .bind(key)
        .bind("0".repeat(64))
        .bind(&id)
        .bind(group)
        .bind(user)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    sqlx::query("UPDATE group_dm_send_operations SET cancelled_at=CURRENT_TIMESTAMP,updated_at=CURRENT_TIMESTAMP WHERE group_id=$1 AND user_id=$2 AND request_id=$3 AND phase='prepared' AND cancelled_at IS NULL")
        .bind(group)
        .bind(user)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let op = read_send(&mut tx, group, user, key).await?;
    tx.commit().await.map_err(db)?;
    Ok(op)
}

/// CompleteSend: finalizes a committed send with its failed upload
/// positions; every position must be accounted for exactly once.
pub async fn complete_send(
    c: &mut PgConnection,
    group: &str,
    user: &str,
    key: &str,
    failed: &[i64],
) -> GroupResult<SendOp> {
    use sqlx::Connection;
    let mut tx = c.begin().await.map_err(db)?;
    sqlx::query("UPDATE group_dm_send_operations SET phase=phase WHERE group_id=$1 AND user_id=$2 AND request_id=$3")
        .bind(group)
        .bind(user)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let op = read_send(&mut tx, group, user, key).await?;
    let mut normalized = failed.to_vec();
    normalized.sort_unstable();
    for (i, index) in normalized.iter().enumerate() {
        if *index < 0 || *index >= op.file_count || (i > 0 && normalized[i - 1] == *index) {
            return Err(bare(Sentinel::BadRequest));
        }
    }
    if op.phase == "completed" {
        if op.failed_indices.as_deref().unwrap_or(&[]) != normalized.as_slice() {
            return Err(bare(Sentinel::Conflict));
        }
        tx.commit().await.map_err(db)?;
        return Ok(op);
    }
    if op.phase != "committed" {
        return Err(bare(Sentinel::Conflict));
    }
    let indexes: Vec<Option<i64>> = sqlx::query_scalar(
        "SELECT file_key_index::bigint FROM group_dm_attachments WHERE group_message_id=$1",
    )
    .bind(&op.message_id)
    .fetch_all(&mut *tx)
    .await
    .map_err(db)?;
    let mut present = std::collections::HashSet::new();
    for index in indexes {
        match index {
            Some(i) if i >= 0 && i < op.file_count && present.insert(i) => {}
            _ => return Err(bare(Sentinel::Conflict)),
        }
    }
    for index in &normalized {
        if !present.insert(*index) {
            return Err(bare(Sentinel::Conflict));
        }
    }
    if present.len() as i64 != op.file_count {
        return Err(bare(Sentinel::Conflict));
    }
    let encoded = format!(
        "[{}]",
        normalized
            .iter()
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(",")
    );
    sqlx::query("UPDATE group_dm_send_operations SET phase='completed',failed_indices=$1,updated_at=CURRENT_TIMESTAMP WHERE group_id=$2 AND user_id=$3 AND request_id=$4")
        .bind(&encoded)
        .bind(group)
        .bind(user)
        .bind(key)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let op = read_send(&mut tx, group, user, key).await?;
    tx.commit().await.map_err(db)?;
    Ok(op)
}
