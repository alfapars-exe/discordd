//! maintenance.go's startMaintenanceSweeper: once at boot, then hourly,
//! delete expired refresh-token sessions and link-preview cache rows older
//! than a week, then run the read-only orphan census, which only logs.
//!
//! In between it purges expired data exports and restarts their pending
//! archive jobs (`export::purge_expired`).

use crate::export::pgcancel::CallCtx;
use crate::gotime;
use crate::shutdown::Cancel;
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

/// Starts the sweeper; errors are logged, never fatal. The loop looks at
/// its stop between sweeps only: Go's `func() { close(stop) }` is read by
/// the loop's select (maintenance.go:216-227), and the sweep itself runs
/// under context.Background() (:172), so a stop neither cuts a running
/// sweep nor waits for it (`shutdown::Worker::cancel_only`).
pub fn start(pool: PgPool, mut stop: Cancel) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(INTERVAL);
        // The first tick is immediate; Go's ticker has none.
        ticker.tick().await;
        loop {
            sweep(&pool).await;
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = ticker.tick() => {}
            }
        }
    })
}

/// The `fetched_at` cutoff Go binds: a week ago, UTC, cut to the second.
fn link_preview_cutoff(now_nanos: i128) -> String {
    let secs = now_nanos.div_euclid(1_000_000_000) as i64 - LINK_PREVIEW_RETENTION_SECS;
    gotime::rfc3339_nano(secs * 1_000_000)
}

/// One sweep under its minute. The statement in flight when that ends fails
/// with the driver's text and is cancelled on the server, every later step
/// is refused with ctx.Err(), and each writes its own record.
async fn sweep(pool: &PgPool) {
    let mut background = Cancel::never();
    let mut ctx = CallCtx::new(pool, &mut background, DEADLINE);
    let expired = ctx
        .call(async |c| {
            sqlx::query("DELETE FROM sessions WHERE expires_at < CURRENT_TIMESTAMP")
                .execute(c)
                .await
        })
        .await;
    if let Err(e) = expired {
        maintenance_error(
            "expired session sweep failed",
            &format!("failed to delete expired sessions: {e}"),
        );
    }
    // The export steps run on sessions of their own.
    ctx.release();
    let (purged, pending) = crate::export::purge_expired(pool, Some(ctx.deadline())).await;
    if let Err(e) = purged {
        maintenance_error("expired data export cleanup failed", &e);
    }
    if let Err(e) = pending {
        maintenance_error("data export archive worker recovery failed", &e);
    }
    let cutoff = link_preview_cutoff(gotime::now_nanos());
    let previews = ctx
        .call(async |c| {
            sqlx::query("DELETE FROM link_previews WHERE fetched_at < $1::timestamptz")
                .bind(cutoff)
                .execute(c)
                .await
        })
        .await;
    match previews {
        Err(e) => maintenance_error("link preview sweep failed", &e),
        Ok(r) if r.rows_affected() > 0 => eprintln!(
            "INFO maintenance link preview sweep deleted_rows={}",
            r.rows_affected()
        ),
        Ok(_) => {}
    }
    // censusOrphans: every check runs, the failed ones join into one error,
    // and its record comes before the counts'.
    let mut errs = Vec::new();
    let mut found = Vec::new();
    for (table, reason, sql) in ORPHAN_CHECKS {
        let count = ctx
            .call(async |c| sqlx::query_scalar::<_, i64>(sql).fetch_one(c).await)
            .await;
        match count {
            Err(e) => errs.push(format!("{table}: {e}")),
            Ok(n) if n > 0 => found.push((table, reason, n)),
            Ok(_) => {}
        }
    }
    if !errs.is_empty() {
        maintenance_error("orphan census failed", &errs.join("\n"));
    }
    for (table, reason, n) in found {
        eprintln!(
            "WARN maintenance orphaned rows detected table={table} orphan_rows={n} reason=\"{reason}\""
        );
        crate::logx::Rec::warn("maintenance", "orphaned rows detected")
            .str("table", table)
            .raw("orphan_rows", n)
            .str("reason", reason)
            .forward();
    }
}

/// The maintenance logger's Error with its `err`.
fn maintenance_error(message: &str, err: &str) {
    crate::logx::Rec::error("maintenance", message)
        .err("err", err)
        .log();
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
