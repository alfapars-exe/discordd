//! Go's boot-time startup hooks (startup_repair*.go), run in Go's order
//! after the ownership lock is held and before the server listens:
//! corrupt-ID repair, orphaned-server-data repair, orphaned soundboard,
//! entrance and cosmetic clean-up (rows and files), stale presence reset,
//! the 90-day notification purge, the platform LiveKit seed and the
//! platform admin bootstrap.
//!
//! Every statement runs on its own (autocommit), as in Go: a failure is
//! logged and the next step still runs. Go's data-export purge and archive
//! restart, which sit between the notification purge and the LiveKit seed,
//! go with the export domain (PARITY.md).

use crate::auth::repo::random_hex;
use crate::auth::user::go_bool;
use crate::logx::{Rec, Sev, db_err_text};
use crate::social::go_quote;
use crate::{gocrypto, gotime, uploads};
use regex::Regex;
use sqlx::{PgPool, Row};
use std::path::Path;

/// startupLogger's records (startup_repair.go:28). These run before
/// logx.SetAppSink, so nothing reaches app_logs.
fn rec(level: Sev, message: &str) -> Rec {
    Rec::new(level, "startup", message)
}

/// `"err", pkg.ErrText(err)` of a database error.
trait DbErr {
    fn db_err(self, e: &sqlx::Error) -> Rec;
}

impl DbErr for Rec {
    fn db_err(self, e: &sqlx::Error) -> Rec {
        self.err("err", &db_err_text(e))
    }
}

/// The LiveKit and admin settings the seed steps read.
pub struct Config {
    pub upload_dir: String,
    /// cfg.LiveKit: LIVEKIT_URL as set (default ws://localhost:7880),
    /// LIVEKIT_API_KEY and LIVEKIT_API_SECRET as set (default empty).
    pub livekit_url: String,
    pub livekit_key: String,
    pub livekit_secret: String,
    /// os.Getenv("PLATFORM_ADMIN_USERNAME").
    pub admin_username: String,
    pub encryption_key: [u8; 32],
}

pub async fn run(pool: &PgPool, cfg: &Config) {
    repair_corrupt_ids(pool).await;
    repair_orphaned_server_data(pool).await;
    repair_orphaned_soundboard(pool, &cfg.upload_dir).await;
    repair_orphaned_entrance_sounds(pool, &cfg.upload_dir).await;
    repair_orphaned_cosmetics(pool, &cfg.upload_dir).await;
    reset_stale_presence(pool).await;
    purge_expired_notifications(pool, gotime::now_nanos()).await;
    // main.go:190-195, the boot logger's.
    let (purged, restarted) = crate::export::purge_expired(pool, None).await;
    if let Err(e) = purged {
        crate::logx::Rec::warn("boot", "expired data export cleanup failed")
            .err("err", &e)
            .log();
    }
    if let Err(e) = restarted {
        crate::logx::Rec::warn("boot", "data export archive recovery failed")
            .err("err", &e)
            .log();
    }
    seed_platform_livekit(pool, cfg).await;
    bootstrap_platform_admin(pool, &cfg.admin_username).await;
}

/// Rows affected, or the error text.
async fn exec(pool: &PgPool, sql: &'static str) -> Result<u64, sqlx::Error> {
    sqlx::query(sql)
        .execute(pool)
        .await
        .map(|r| r.rows_affected())
}

/// repairCorruptIDs: empty-string ids left by an old bug.
async fn repair_corrupt_ids(pool: &PgPool) {
    let empty_lk: i64 =
        match sqlx::query_scalar("SELECT COUNT(*) FROM livekit_instances WHERE id = ''")
            .fetch_one(pool)
            .await
        {
            Ok(n) => n,
            Err(e) => {
                rec(Sev::Error, "failed to check empty-ID livekit instances")
                    .db_err(&e)
                    .log();
                0
            }
        };
    if empty_lk > 0 {
        let new_id = random_hex(8);
        if let Err(e) = sqlx::query("UPDATE livekit_instances SET id = $1 WHERE id = ''")
            .bind(&new_id)
            .execute(pool)
            .await
        {
            rec(Sev::Error, "failed to update empty-ID livekit instance")
                .db_err(&e)
                .log();
        }
        match sqlx::query(
            "UPDATE servers SET livekit_instance_id = $1 WHERE livekit_instance_id = ''",
        )
        .bind(&new_id)
        .execute(pool)
        .await
        {
            Err(e) => rec(Sev::Error, "failed to update server livekit refs")
                .db_err(&e)
                .log(),
            Ok(r) if r.rows_affected() > 0 => rec(Sev::Info, "fixed empty-ID livekit instance")
                .str("new_livekit_id", &new_id)
                .raw("server_refs_updated", r.rows_affected())
                .log(),
            Ok(_) => {}
        }
    }

    let empty_srv: i64 = match sqlx::query_scalar("SELECT COUNT(*) FROM servers WHERE id = ''")
        .fetch_one(pool)
        .await
    {
        Ok(n) => n,
        Err(e) => {
            rec(Sev::Error, "failed to check empty-ID servers")
                .db_err(&e)
                .log();
            0
        }
    };
    if empty_srv > 0 {
        const CLEANUP: [(&str, &str); 7] = [
            ("channels", "DELETE FROM channels WHERE server_id = ''"),
            ("categories", "DELETE FROM categories WHERE server_id = ''"),
            ("roles", "DELETE FROM roles WHERE server_id = ''"),
            ("user_roles", "DELETE FROM user_roles WHERE server_id = ''"),
            ("invites", "DELETE FROM invites WHERE server_id = ''"),
            ("bans", "DELETE FROM bans WHERE server_id = ''"),
            (
                "server_members",
                "DELETE FROM server_members WHERE server_id = ''",
            ),
        ];
        for (table, sql) in CLEANUP {
            if let Err(e) = exec(pool, sql).await {
                rec(Sev::Error, "failed to clean empty-ID rows")
                    .str("table", table)
                    .db_err(&e)
                    .log();
            }
        }
        if let Err(e) = exec(pool, "DELETE FROM servers WHERE id = ''").await {
            rec(Sev::Error, "failed to delete empty-ID servers")
                .db_err(&e)
                .log();
        }
        rec(Sev::Info, "cleaned up empty-ID server(s) and related data")
            .raw("count", empty_srv)
            .log();
    }
}

/// repairOrphanedServerData's statements, deepest first, verbatim.
const ORPHANED_SERVER_DATA: [(&str, &str); 29] = [
    (
        "attachments",
        "DELETE FROM attachments WHERE message_id IN (
			SELECT id FROM messages WHERE channel_id IN (
				SELECT id FROM channels c WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = c.server_id)))",
    ),
    (
        "reactions",
        "DELETE FROM reactions WHERE message_id IN (
			SELECT id FROM messages WHERE channel_id IN (
				SELECT id FROM channels c WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = c.server_id)))",
    ),
    (
        "message_mentions",
        "DELETE FROM message_mentions WHERE message_id IN (
			SELECT id FROM messages WHERE channel_id IN (
				SELECT id FROM channels c WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = c.server_id)))",
    ),
    (
        "message_role_mentions",
        "DELETE FROM message_role_mentions
			WHERE message_id IN (
				SELECT id FROM messages WHERE channel_id IN (
					SELECT id FROM channels c WHERE NOT EXISTS (
						SELECT 1 FROM servers s WHERE s.id = c.server_id)))
			   OR role_id IN (
				SELECT id FROM roles r WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = r.server_id))",
    ),
    (
        "pinned_messages",
        "DELETE FROM pinned_messages WHERE channel_id IN (
			SELECT id FROM channels c WHERE NOT EXISTS (
				SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
    (
        "messages",
        "DELETE FROM messages WHERE channel_id IN (
			SELECT id FROM channels c WHERE NOT EXISTS (
				SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
    (
        "channel_permissions",
        "DELETE FROM channel_permissions
			WHERE channel_id IN (
				SELECT id FROM channels c WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = c.server_id))
			   OR role_id IN (
				SELECT id FROM roles r WHERE NOT EXISTS (
					SELECT 1 FROM servers s WHERE s.id = r.server_id))",
    ),
    (
        "channel_reads",
        "DELETE FROM channel_reads WHERE channel_id IN (
			SELECT id FROM channels c WHERE NOT EXISTS (
				SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
    (
        "channel_group_sessions",
        "DELETE FROM channel_group_sessions WHERE channel_id IN (
			SELECT id FROM channels c WHERE NOT EXISTS (
				SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
    (
        "channel_sender_key_envelopes",
        "DELETE FROM channel_sender_key_envelopes WHERE channel_id IN (
			SELECT id FROM channels c WHERE NOT EXISTS (
				SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
    (
        "channels",
        "DELETE FROM channels WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = channels.server_id)",
    ),
    (
        "user_roles",
        "DELETE FROM user_roles WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = user_roles.server_id)",
    ),
    (
        "roles",
        "DELETE FROM roles WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = roles.server_id)",
    ),
    (
        "categories",
        "DELETE FROM categories WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = categories.server_id)",
    ),
    (
        "invites",
        "DELETE FROM invites WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = invites.server_id)",
    ),
    (
        "bans",
        "DELETE FROM bans WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = bans.server_id)",
    ),
    (
        "notifications",
        "DELETE FROM notifications WHERE server_id IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = notifications.server_id)",
    ),
    (
        "notifications",
        "DELETE FROM notifications WHERE channel_id IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM channels c WHERE c.id = notifications.channel_id)",
    ),
    (
        "channel_message_notification_jobs",
        "DELETE FROM channel_message_notification_jobs WHERE NOT EXISTS (
			SELECT 1 FROM messages m JOIN channels c ON c.id=m.channel_id
			WHERE m.id=channel_message_notification_jobs.message_id
			AND m.channel_id=channel_message_notification_jobs.channel_id
			AND c.server_id=channel_message_notification_jobs.server_id
			AND m.user_id=channel_message_notification_jobs.actor_id)",
    ),
    (
        "saved_messages",
        "DELETE FROM saved_messages WHERE message_id IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM messages m WHERE m.id = saved_messages.message_id)",
    ),
    (
        "saved_messages",
        "DELETE FROM saved_messages WHERE dm_message_id IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM dm_messages d WHERE d.id = saved_messages.dm_message_id)",
    ),
    (
        "server_emojis",
        "DELETE FROM server_emojis WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = server_emojis.server_id)",
    ),
    (
        "server_stickers",
        "DELETE FROM server_stickers WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = server_stickers.server_id)",
    ),
    (
        "user_entrance_selection",
        "DELETE FROM user_entrance_selection WHERE scope_server_id <> '' AND NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = user_entrance_selection.scope_server_id)",
    ),
    (
        "user_entrance_selection",
        "DELETE FROM user_entrance_selection WHERE NOT EXISTS (
			SELECT 1 FROM users u WHERE u.id = user_entrance_selection.user_id)",
    ),
    (
        "user_entrance_selection",
        "DELETE FROM user_entrance_selection WHERE sound_id IS NOT NULL AND NOT EXISTS (
			SELECT 1 FROM user_entrance_sounds e WHERE e.id = user_entrance_selection.sound_id)",
    ),
    (
        "server_entrance_settings",
        "DELETE FROM server_entrance_settings WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = server_entrance_settings.server_id)",
    ),
    (
        "channel_entrance_disabled",
        "DELETE FROM channel_entrance_disabled WHERE NOT EXISTS (
			SELECT 1 FROM channels c WHERE c.id = channel_entrance_disabled.channel_id)",
    ),
    (
        "server_entrance_mutes",
        "DELETE FROM server_entrance_mutes WHERE NOT EXISTS (
			SELECT 1 FROM servers s WHERE s.id = server_entrance_mutes.server_id)
			OR NOT EXISTS (SELECT 1 FROM users u WHERE u.id = server_entrance_mutes.user_id)",
    ),
    // soundboard_sounds is left to repair_orphaned_soundboard (its files).
];

/// repairOrphanedServerData: rows left behind by server deletions that
/// predate the cascade delete. Idempotent; only purged tables are logged.
async fn repair_orphaned_server_data(pool: &PgPool) {
    let mut total = 0;
    for (table, sql) in ORPHANED_SERVER_DATA {
        match exec(pool, sql).await {
            Err(e) => rec(Sev::Warn, "orphaned-server-data repair failed")
                .str("table", table)
                .db_err(&e)
                .log(),
            Ok(0) => {}
            Ok(n) => {
                rec(
                    Sev::Info,
                    "repaired orphaned row(s) (deleted server, pre-cascade-fix)",
                )
                .str("table", table)
                .raw("rows", n)
                .log();
                total += n;
            }
        }
    }
    if total > 0 {
        rec(Sev::Info, "orphaned-server-data repair complete")
            .raw("rows_removed", total)
            .log();
    }
}

/// os.Remove: a file, or an empty directory; a missing path is no error.
/// The error is the *PathError's text; a directory's is RemoveDirectory's
/// (file_windows.go:226-261, file_unix.go:357-388).
fn go_remove(path: &Path) -> Result<(), String> {
    let result = match std::fs::remove_file(path) {
        Err(_) if path.is_dir() => std::fs::remove_dir(path),
        other => other,
    };
    match result {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!(
            "remove {}: {}",
            path.display(),
            crate::ops::backup::os_text(&e)
        )),
        _ => Ok(()),
    }
}

/// pkg.SafeJoin's error for a path that leaves the base (safepath.go:43).
fn escapes(base: &str, child: &str) -> String {
    format!("safejoin: {} escapes {}", go_quote(child), go_quote(base))
}

/// The id and file_url of each orphaned clip, or None when the scan failed.
async fn scan_orphans(
    pool: &PgPool,
    sql: &'static str,
    what: &str,
) -> Option<Vec<(String, String)>> {
    let rows = match sqlx::query(sql).fetch_all(pool).await {
        Ok(rows) => rows,
        Err(e) => {
            rec(Sev::Warn, &format!("orphaned-{what} scan failed"))
                .db_err(&e)
                .log();
            return None;
        }
    };
    let mut out = Vec::new();
    for row in rows {
        match (row.try_get::<String, _>(0), row.try_get::<String, _>(1)) {
            (Ok(id), Ok(url)) => out.push((id, url)),
            (Err(e), _) | (_, Err(e)) => {
                rec(Sev::Warn, &format!("orphaned-{what} scan row failed"))
                    .db_err(&e)
                    .log()
            }
        }
    }
    Some(out)
}

/// repairOrphanedSoundboard: clips whose server is gone, row then file.
/// With no upload dir nothing is deleted.
async fn repair_orphaned_soundboard(pool: &PgPool, upload_dir: &str) {
    if upload_dir.is_empty() {
        return;
    }
    let Some(orphans) = scan_orphans(
        pool,
        "SELECT id, file_url FROM soundboard_sounds
		WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = soundboard_sounds.server_id)",
        "soundboard",
    )
    .await
    else {
        return;
    };
    let mut removed = 0;
    for (id, file_url) in orphans {
        if let Err(e) = sqlx::query("DELETE FROM soundboard_sounds WHERE id = $1")
            .bind(&id)
            .execute(pool)
            .await
        {
            rec(Sev::Warn, "orphaned-soundboard row delete failed")
                .str("id", &id)
                .db_err(&e)
                .log();
            continue;
        }
        removed += 1;
        let rel = match file_url.strip_prefix("/api/uploads/") {
            Some(rel) if file_url.starts_with("/api/uploads/soundboard/") => rel,
            _ => {
                rec(
                    Sev::Warn,
                    "orphaned-soundboard file_url has an unexpected shape, file left",
                )
                .str("id", &id)
                .log();
                continue;
            }
        };
        let Some(full) = uploads::safe_join(upload_dir, rel) else {
            rec(
                Sev::Warn,
                "refusing to remove soundboard file outside upload dir",
            )
            .str("id", &id)
            .err("err", &escapes(upload_dir, rel))
            .log();
            continue;
        };
        if let Err(e) = go_remove(&full) {
            rec(Sev::Warn, "failed to remove orphaned soundboard file")
                .str("id", &id)
                .err("err", &e)
                .log();
        }
    }
    if removed > 0 {
        rec(
            Sev::Info,
            "repaired orphaned soundboard clip(s) (deleted server, pre-cascade-fix)",
        )
        .raw("rows", removed)
        .log();
    }
}

/// repairOrphanedEntranceSounds: clips whose user is gone, their
/// selections, row, then file (only for the generated URL shape).
async fn repair_orphaned_entrance_sounds(pool: &PgPool, upload_dir: &str) {
    if upload_dir.is_empty() {
        return;
    }
    let Some(orphans) = scan_orphans(
        pool,
        "SELECT id, file_url FROM user_entrance_sounds
		WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = user_entrance_sounds.user_id)",
        "entrance-sound",
    )
    .await
    else {
        return;
    };
    let shape = Regex::new(r"^/api/uploads/entrance/[a-f0-9]{16}\.wav$").expect("valid pattern");
    let mut removed = 0;
    for (id, file_url) in orphans {
        if let Err(e) = sqlx::query("DELETE FROM user_entrance_selection WHERE sound_id = $1")
            .bind(&id)
            .execute(pool)
            .await
        {
            rec(Sev::Warn, "orphaned-entrance-sound selection delete failed")
                .str("id", &id)
                .db_err(&e)
                .log();
            continue;
        }
        if let Err(e) = sqlx::query("DELETE FROM user_entrance_sounds WHERE id = $1")
            .bind(&id)
            .execute(pool)
            .await
        {
            rec(Sev::Warn, "orphaned-entrance-sound row delete failed")
                .str("id", &id)
                .db_err(&e)
                .log();
            continue;
        }
        removed += 1;
        remove_generated_file(
            upload_dir,
            &shape,
            &id,
            &file_url,
            "entrance-sound",
            "entrance",
        );
    }
    if removed > 0 {
        rec(
            Sev::Info,
            "repaired orphaned entrance clip(s) (deleted user)",
        )
        .raw("rows", removed)
        .log();
    }
}

/// Deletes the file behind `file_url` when it has exactly the generated
/// shape (the pattern is anchored, so `../` never matches).
fn remove_generated_file(
    upload_dir: &str,
    shape: &Regex,
    id: &str,
    file_url: &str,
    what: &str,
    kind: &str,
) {
    if !shape.is_match(file_url) {
        rec(
            Sev::Warn,
            &format!("orphaned-{what} file_url has an unexpected shape, file left"),
        )
        .str("id", id)
        .log();
        return;
    }
    let rel = file_url.strip_prefix("/api/uploads/").unwrap_or(file_url);
    let Some(full) = uploads::safe_join(upload_dir, rel) else {
        rec(
            Sev::Warn,
            &format!("refusing to remove {kind} file outside upload dir"),
        )
        .str("id", id)
        .err("err", &escapes(upload_dir, rel))
        .log();
        return;
    };
    if let Err(e) = go_remove(&full) {
        rec(Sev::Warn, &format!("failed to remove orphaned {kind} file"))
            .str("id", id)
            .err("err", &e)
            .log();
    }
}

/// repairOrphanedCosmetics: server items whose server is gone (with their
/// slots, grants and files), then slots, grants and plain switches whose
/// user, item or server is gone. Built-in items are never touched.
async fn repair_orphaned_cosmetics(pool: &PgPool, upload_dir: &str) {
    let rows = match sqlx::query(
        "SELECT id, file_url, animated_url FROM cosmetic_items
		WHERE server_id IS NOT NULL
		  AND NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = cosmetic_items.server_id)",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            rec(Sev::Warn, "orphaned-cosmetic scan failed")
                .db_err(&e)
                .log();
            return;
        }
    };
    let mut orphans: Vec<(String, Vec<String>)> = Vec::new();
    for row in rows {
        let scanned = (|| -> Result<_, sqlx::Error> {
            Ok((
                row.try_get::<String, _>(0)?,
                row.try_get::<Option<String>, _>(1)?,
                row.try_get::<Option<String>, _>(2)?,
            ))
        })();
        match scanned {
            Ok((id, file, animated)) => {
                let files = [file, animated]
                    .into_iter()
                    .flatten()
                    .filter(|u| !u.is_empty())
                    .collect();
                orphans.push((id, files));
            }
            Err(e) => rec(Sev::Warn, "orphaned-cosmetic scan row failed")
                .db_err(&e)
                .log(),
        }
    }

    let shape =
        Regex::new(r"^/api/uploads/cosmetics/[a-f0-9]{16}\.(png|gif)$").expect("valid pattern");
    let mut removed = 0;
    'items: for (id, files) in orphans {
        if !files.is_empty() && upload_dir.is_empty() {
            continue;
        }
        for sql in [
            "DELETE FROM user_equipped WHERE item_id = $1",
            "DELETE FROM user_cosmetics WHERE item_id = $1",
            "DELETE FROM cosmetic_items WHERE id = $1",
        ] {
            if let Err(e) = sqlx::query(sql).bind(&id).execute(pool).await {
                rec(Sev::Warn, "orphaned-cosmetic row delete failed")
                    .str("id", &id)
                    .db_err(&e)
                    .log();
                continue 'items;
            }
        }
        removed += 1;
        for url in &files {
            remove_generated_file(upload_dir, &shape, &id, url, "cosmetic", "cosmetic");
        }
    }
    if removed > 0 {
        rec(
            Sev::Info,
            "repaired orphaned cosmetic item(s) (deleted server)",
        )
        .raw("rows", removed)
        .log();
    }

    const PURGES: [(&str, &str); 3] = [
        (
            "equipped",
            "DELETE FROM user_equipped
			WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = user_equipped.user_id)
			   OR NOT EXISTS (SELECT 1 FROM cosmetic_items ci WHERE ci.id = user_equipped.item_id)
			   OR (scope_server_id <> ''
			       AND NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = user_equipped.scope_server_id))",
        ),
        (
            "grant",
            "DELETE FROM user_cosmetics
			WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = user_cosmetics.user_id)
			   OR NOT EXISTS (SELECT 1 FROM cosmetic_items ci WHERE ci.id = user_cosmetics.item_id)
			   OR NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = user_cosmetics.server_id)",
        ),
        (
            "plain-server",
            "DELETE FROM user_cosmetic_plain_servers
			WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = user_cosmetic_plain_servers.user_id)
			   OR NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = user_cosmetic_plain_servers.server_id)",
        ),
    ];
    for (what, sql) in PURGES {
        match exec(pool, sql).await {
            Err(e) => rec(Sev::Warn, "orphaned-cosmetic row purge failed")
                .str("table", what)
                .db_err(&e)
                .log(),
            Ok(0) => {}
            Ok(n) => rec(Sev::Info, "repaired orphaned cosmetic row(s)")
                .str("table", what)
                .raw("rows", n)
                .log(),
        }
    }
}

/// resetStalePresence: nobody is connected right after boot.
async fn reset_stale_presence(pool: &PgPool) {
    match exec(
        pool,
        "UPDATE users SET status = 'offline', last_seen_at = CURRENT_TIMESTAMP WHERE status IN ('online', 'idle')",
    )
    .await
    {
        Err(e) => rec(Sev::Error, "failed to reset stale presence").db_err(&e).log(),
        Ok(0) => {}
        Ok(n) => rec(Sev::Info, "reset stale user status(es) to offline").raw("count", n).log(),
    }
}

const NOTIFICATION_RETENTION_SECS: i128 = 90 * 24 * 3600;

/// notificationRetentionCutoff for PostgreSQL: 90 days ago as a time.Time,
/// which pgx sends cut to the microsecond.
fn notification_cutoff(now_nanos: i128) -> String {
    let cutoff = now_nanos - NOTIFICATION_RETENTION_SECS * 1_000_000_000;
    gotime::rfc3339_nano(cutoff.div_euclid(1000) as i64)
}

/// purgeExpiredNotifications: channel notification jobs and inbox rows
/// older than 90 days.
async fn purge_expired_notifications(pool: &PgPool, now_nanos: i128) {
    let cutoff = notification_cutoff(now_nanos);
    match sqlx::query(
        "DELETE FROM channel_message_notification_jobs WHERE created_at < $1::timestamptz",
    )
    .bind(&cutoff)
    .execute(pool)
    .await
    {
        Err(e) => rec(
            Sev::Error,
            "failed to purge expired channel notification job(s)",
        )
        .db_err(&e)
        .log(),
        Ok(r) if r.rows_affected() > 0 => {
            rec(Sev::Info, "purged expired channel notification job(s)")
                .raw("count", r.rows_affected())
                .log()
        }
        Ok(_) => {}
    }
    match sqlx::query("DELETE FROM notifications WHERE created_at < $1::timestamptz")
        .bind(&cutoff)
        .execute(pool)
        .await
    {
        Err(e) => rec(Sev::Error, "failed to purge expired notifications")
            .db_err(&e)
            .log(),
        Ok(r) if r.rows_affected() > 0 => rec(Sev::Info, "purged expired notification(s)")
            .raw("count", r.rows_affected())
            .log(),
        Ok(_) => {}
    }
}

/// The scanned livekit_instances row the seed keeps in sync.
struct Instance {
    id: String,
    url: String,
    api_key: String,
    api_secret: String,
    is_platform_managed: bool,
    max_servers: i64,
    hetzner_server_id: String,
    priority: i64,
    monthly_quota_minutes: i64,
    quota_reset_day: i64,
    auto_switch_enabled: bool,
    switch_threshold_minutes: i64,
}

/// GetLeastLoadedPlatformInstance, scanned as scanInstance does: any
/// failure (no row, a value Go cannot scan) is None, as Go's error is.
async fn least_loaded_platform_instance(pool: &PgPool) -> Option<Instance> {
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
    .fetch_optional(pool)
    .await
    .ok()??;
    let scan = || -> Result<Instance, sqlx::Error> {
        row.try_get::<i64, _>(5)?;
        Ok(Instance {
            id: row.try_get(0)?,
            url: row.try_get(1)?,
            api_key: row.try_get(2)?,
            api_secret: row.try_get(3)?,
            is_platform_managed: go_bool(row.try_get(4)?)?,
            max_servers: row.try_get(6)?,
            hetzner_server_id: row.try_get(7)?,
            priority: row.try_get(9)?,
            monthly_quota_minutes: row.try_get(10)?,
            quota_reset_day: row.try_get(11)?,
            auto_switch_enabled: go_bool(row.try_get(12)?)?,
            switch_threshold_minutes: row.try_get(13)?,
        })
    };
    scan().ok()
}

/// seedPlatformLiveKit: with the LIVEKIT_URL/KEY/SECRET triplet set, make
/// sure a platform instance exists with those (encrypted) credentials, then
/// link every server without an instance to it.
async fn seed_platform_livekit(pool: &PgPool, cfg: &Config) {
    if cfg.livekit_url.is_empty() || cfg.livekit_key.is_empty() || cfg.livekit_secret.is_empty() {
        return;
    }
    let key = &cfg.encryption_key;
    let instance_id = match least_loaded_platform_instance(pool).await {
        None => {
            let id = random_hex(8);
            // sqliteLiveKitRepo.Create with Go's zero values and its quota
            // defaults; auto_switch_enabled is the zero bool, not the
            // column default.
            let created = sqlx::query(
                "INSERT INTO livekit_instances (
			id, url, api_key, api_secret, is_platform_managed,
			server_count, max_servers, hetzner_server_id,
			priority, monthly_quota_minutes, quota_reset_day,
			auto_switch_enabled, switch_threshold_minutes
		)
		VALUES ($1, $2, $3, $4, 1, 0, 0, '', 100, 5000, 1, 0, 20)",
            )
            .bind(&id)
            .bind(&cfg.livekit_url)
            .bind(gocrypto::encrypt(&cfg.livekit_key, key))
            .bind(gocrypto::encrypt(&cfg.livekit_secret, key))
            .execute(pool)
            .await;
            let read_back = match created {
                Ok(_) => sqlx::query("SELECT created_at FROM livekit_instances WHERE id = $1")
                    .bind(&id)
                    .fetch_one(pool)
                    .await
                    .map(|_| ()),
                Err(e) => Err(e),
            };
            if let Err(e) = read_back {
                crate::logx::fatal(
                    "startup",
                    "failed to seed platform livekit instance",
                    Some(&crate::logx::db_err_text(&e)),
                );
            }
            rec(Sev::Info, "seeded platform LiveKit instance")
                .str("url", &cfg.livekit_url)
                .str("livekit_instance_id", &id)
                .log();
            id
        }
        Some(mut inst) => {
            let mut changed = false;
            if inst.url != cfg.livekit_url {
                inst.url = cfg.livekit_url.clone();
                changed = true;
            }
            let stale = |stored: &str, want: &str| {
                gocrypto::decrypt(stored, key).map_or(true, |cur| cur != want.as_bytes())
            };
            if stale(&inst.api_key, &cfg.livekit_key) {
                inst.api_key = gocrypto::encrypt(&cfg.livekit_key, key);
                changed = true;
            }
            if stale(&inst.api_secret, &cfg.livekit_secret) {
                inst.api_secret = gocrypto::encrypt(&cfg.livekit_secret, key);
                changed = true;
            }
            if changed {
                let updated = sqlx::query(
                    "UPDATE livekit_instances SET
			url = $1, api_key = $2, api_secret = $3,
			max_servers = $4, hetzner_server_id = $5, is_platform_managed = $6,
			priority = $7, monthly_quota_minutes = $8, quota_reset_day = $9,
			auto_switch_enabled = $10, switch_threshold_minutes = $11
		WHERE id = $12",
                )
                .bind(&inst.url)
                .bind(&inst.api_key)
                .bind(&inst.api_secret)
                .bind(inst.max_servers)
                .bind(&inst.hetzner_server_id)
                .bind(i64::from(inst.is_platform_managed))
                .bind(inst.priority)
                .bind(inst.monthly_quota_minutes)
                .bind(inst.quota_reset_day)
                .bind(i64::from(inst.auto_switch_enabled))
                .bind(inst.switch_threshold_minutes)
                .bind(&inst.id)
                .execute(pool)
                .await;
                match updated {
                    Err(e) => rec(
                        Sev::Error,
                        "failed to sync platform livekit credentials from env",
                    )
                    .err(
                        "err",
                        &format!("failed to update livekit instance: {}", db_err_text(&e)),
                    )
                    .log(),
                    Ok(r) if r.rows_affected() == 0 => rec(
                        Sev::Error,
                        "failed to sync platform livekit credentials from env",
                    )
                    .err("err", "not found")
                    .log(),
                    Ok(_) => rec(Sev::Info, "synced platform LiveKit credentials from env")
                        .str("livekit_instance_id", &inst.id)
                        .log(),
                }
            }
            inst.id
        }
    };

    match sqlx::query(
        "UPDATE servers SET livekit_instance_id = $1 WHERE livekit_instance_id IS NULL",
    )
    .bind(&instance_id)
    .execute(pool)
    .await
    {
        Err(e) => rec(
            Sev::Error,
            "failed to link orphan servers to platform livekit",
        )
        .db_err(&e)
        .log(),
        Ok(r) if r.rows_affected() > 0 => rec(
            Sev::Info,
            "linked orphan server(s) to platform LiveKit instance",
        )
        .raw("count", r.rows_affected())
        .log(),
        Ok(_) => {}
    }
}

/// bootstrapPlatformAdmin: promotes the configured user only while the
/// platform has no admin at all, and never a bot. Every promotion is a
/// warning, so an unexpected one is noticed.
async fn bootstrap_platform_admin(pool: &PgPool, username: &str) {
    if username.is_empty() {
        return;
    }
    // strconv.Quote, although the handler quotes the value again.
    let quoted = go_quote(username);
    let promoted = match sqlx::query(
        "UPDATE users SET is_platform_admin = 1
		 WHERE username = $1
		   AND is_platform_admin = 0
		   AND is_bot = 0
		   AND NOT EXISTS (SELECT 1 FROM users WHERE is_platform_admin = 1)",
    )
    .bind(username)
    .execute(pool)
    .await
    {
        Ok(r) => r.rows_affected(),
        Err(e) => {
            rec(Sev::Error, "bootstrap platform admin failed")
                .str("username", &quoted)
                .db_err(&e)
                .log();
            return;
        }
    };
    if promoted == 0 {
        return;
    }
    let row = sqlx::query(
        "SELECT id, (extract(epoch FROM created_at) * 1000000)::bigint \
         FROM users WHERE username = $1 AND is_platform_admin = 1",
    )
    .bind(username)
    .fetch_one(pool)
    .await
    .and_then(|r| Ok((r.try_get::<String, _>(0)?, r.try_get::<i64, _>(1)?)));
    match row {
        Ok((id, micros)) => rec(Sev::Warn, "bootstrapped platform admin")
            .str("username", &quoted)
            .str("user_id", &go_quote(&id))
            .time("created_at", i128::from(micros) * 1000)
            .log(),
        Err(e) => rec(
            Sev::Warn,
            "bootstrapped platform admin (id/created_at lookup failed)",
        )
        .str("username", &quoted)
        .db_err(&e)
        .log(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_cutoff_is_ninety_days_ago_to_the_microsecond() {
        let now = gotime::parse_rfc3339("2026-12-19T12:34:56.789123456Z").unwrap();
        assert_eq!(notification_cutoff(now), "2026-09-20T12:34:56.789123Z");
    }

    #[test]
    fn orphaned_server_data_matches_go() {
        assert!(
            ORPHANED_SERVER_DATA
                .iter()
                .all(|(_, sql)| sql.starts_with("DELETE FROM"))
        );
        assert_eq!(
            ORPHANED_SERVER_DATA
                .iter()
                .filter(|(t, _)| *t == "user_entrance_selection")
                .count(),
            3
        );
    }

    // pkg.SafeJoin's and os.Remove's error texts.
    #[test]
    fn file_errors_read_like_go() {
        assert_eq!(
            escapes("data/uploads", "../a \"b\""),
            r#"safejoin: "../a \"b\"" escapes "data/uploads""#
        );
        let base = std::env::temp_dir().join(format!("hichat-startup-{}", random_hex(4)));
        std::fs::create_dir_all(base.join("d")).unwrap();
        // RemoveDirectory's error (rmdir's on Unix), not the file call's.
        let not_empty = if cfg!(windows) {
            crate::ops::backup::os_text(&std::io::Error::from_raw_os_error(145))
        } else {
            "directory not empty".to_string()
        };
        assert_eq!(
            go_remove(&base).unwrap_err(),
            format!("remove {}: {not_empty}", base.display())
        );
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn os_remove_ignores_missing_and_removes_empty_dirs() {
        let base = std::env::temp_dir().join(format!("hichat-startup-{}", random_hex(4)));
        std::fs::create_dir_all(base.join("d")).unwrap();
        std::fs::write(base.join("f"), b"x").unwrap();
        go_remove(&base.join("f")).unwrap();
        go_remove(&base.join("d")).unwrap();
        go_remove(&base.join("missing")).unwrap();
        assert!(!base.join("f").exists() && !base.join("d").exists());
        std::fs::remove_dir(&base).unwrap();
    }
}
