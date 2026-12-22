//! maintenance.go's startMaintenanceSweeper: once at boot, then hourly,
//! delete expired refresh-token sessions and link-preview cache rows older
//! than a week, then run the read-only orphan census, which only logs.
//!
//! Go's sweep also purges expired data exports and restarts their pending
//! archive jobs; that part keeps archive files on disk and goes with the
//! export domain (PARITY.md).

use crate::gotime;
use sqlx::PgPool;
use std::time::Duration;

const INTERVAL: Duration = Duration::from_secs(3600);
/// The sweep's bounded context.
const DEADLINE: Duration = Duration::from_secs(60);
/// linkPreviewRetention.
const LINK_PREVIEW_RETENTION_SECS: i64 = 7 * 24 * 3600;

/// orphanChecks: table, reason, count query. Read-only: deleting orphans is
/// a per-table judgement, not the sweeper's.
const ORPHAN_CHECKS: [(&str, &str, &str); 8] = [
    (
        "user_roles",
        "missing user, role or server",
        "SELECT COUNT(*) FROM user_roles ur \
         WHERE NOT EXISTS (SELECT 1 FROM users u WHERE u.id = ur.user_id) \
            OR NOT EXISTS (SELECT 1 FROM roles r WHERE r.id = ur.role_id) \
            OR NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = ur.server_id)",
    ),
    (
        "channels",
        "missing server",
        "SELECT COUNT(*) FROM channels c WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = c.server_id)",
    ),
    (
        "invites",
        "missing server",
        "SELECT COUNT(*) FROM invites i WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = i.server_id)",
    ),
    (
        "categories",
        "missing server",
        "SELECT COUNT(*) FROM categories c WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = c.server_id)",
    ),
    (
        "attachments",
        "missing message",
        "SELECT COUNT(*) FROM attachments a WHERE NOT EXISTS (SELECT 1 FROM messages m WHERE m.id = a.message_id)",
    ),
    (
        "roles",
        "missing server",
        "SELECT COUNT(*) FROM roles r WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = r.server_id)",
    ),
    (
        "bans",
        "missing server",
        "SELECT COUNT(*) FROM bans b WHERE NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = b.server_id)",
    ),
    (
        "messages",
        "channel's server missing",
        "SELECT COUNT(*) FROM messages m WHERE EXISTS (SELECT 1 FROM channels c \
         WHERE c.id = m.channel_id AND NOT EXISTS (SELECT 1 FROM servers s WHERE s.id = c.server_id))",
    ),
];

/// Starts the sweeper; errors are logged, never fatal.
pub fn start(pool: PgPool) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        // The first tick fires at once: Go sweeps at boot.
        let mut ticker = tokio::time::interval(INTERVAL);
        loop {
            ticker.tick().await;
            if tokio::time::timeout(DEADLINE, sweep(&pool)).await.is_err() {
                eprintln!("ERROR maintenance sweep exceeded its one-minute deadline");
            }
        }
    })
}

/// The `fetched_at` cutoff Go binds: a week ago, UTC, cut to the second.
fn link_preview_cutoff(now_nanos: i128) -> String {
    let secs = now_nanos.div_euclid(1_000_000_000) as i64 - LINK_PREVIEW_RETENTION_SECS;
    gotime::rfc3339_nano(secs * 1_000_000)
}

async fn sweep(pool: &PgPool) {
    if let Err(e) = sqlx::query("DELETE FROM sessions WHERE expires_at < CURRENT_TIMESTAMP")
        .execute(pool)
        .await
    {
        eprintln!(
            "ERROR maintenance expired session sweep failed: failed to delete expired sessions: {e}"
        );
        maintenance_error(
            "expired session sweep failed",
            &format!(
                "failed to delete expired sessions: {}",
                crate::logx::db_err_text(&e)
            ),
        );
    }
    let (purged, restarted) = crate::export::purge_expired(pool).await;
    if let Err(e) = purged {
        crate::logx::Rec::error("maintenance", "expired data export cleanup failed")
            .err("err", &e)
            .log();
    }
    if let Err(e) = restarted {
        crate::logx::Rec::error("maintenance", "data export archive worker recovery failed")
            .err("err", &e)
            .log();
    }
    match sqlx::query("DELETE FROM link_previews WHERE fetched_at < $1::timestamptz")
        .bind(link_preview_cutoff(gotime::now_nanos()))
        .execute(pool)
        .await
    {
        Err(e) => {
            eprintln!("ERROR maintenance link preview sweep failed: {e}");
            maintenance_error("link preview sweep failed", &crate::logx::db_err_text(&e));
        }
        Ok(r) if r.rows_affected() > 0 => eprintln!(
            "INFO maintenance link preview sweep deleted_rows={}",
            r.rows_affected()
        ),
        Ok(_) => {}
    }
    // censusOrphans: the failed checks join into one error.
    let mut errs = Vec::new();
    for (table, reason, sql) in ORPHAN_CHECKS {
        match sqlx::query_scalar::<_, i64>(sql).fetch_one(pool).await {
            Err(e) => {
                eprintln!("ERROR maintenance orphan census failed: {table}: {e}");
                errs.push(format!("{table}: {}", crate::logx::db_err_text(&e)));
            }
            Ok(n) if n > 0 => {
                eprintln!(
                    "WARN maintenance orphaned rows detected table={table} orphan_rows={n} reason=\"{reason}\""
                );
                crate::logx::Rec::warn("maintenance", "orphaned rows detected")
                    .str("table", table)
                    .raw("orphan_rows", n)
                    .str("reason", reason)
                    .forward();
            }
            Ok(_) => {}
        }
    }
    if !errs.is_empty() {
        maintenance_error("orphan census failed", &errs.join("\n"));
    }
}

/// The maintenance logger's Error with its `err`.
fn maintenance_error(message: &str, err: &str) {
    crate::logx::Rec::error("maintenance", message)
        .err("err", err)
        .forward();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cutoff_is_a_week_ago_to_the_second() {
        let now = gotime::parse_rfc3339("2026-12-19T12:34:56.789Z").unwrap();
        let cut = link_preview_cutoff(now);
        assert!(!cut.contains('.'), "{cut}");
        assert_eq!(cut, "2026-12-12T12:34:56Z");
    }
}
