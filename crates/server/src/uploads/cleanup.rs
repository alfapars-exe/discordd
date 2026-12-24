//! services/account_asset_cleanup.go and its repository: the personal
//! upload files that account anonymization queued in account_asset_cleanup
//! are removed once nothing references them. The job runs at start, then
//! every minute, each pass bounded to 30 s; /api/health reports its status
//! as `checks.account_asset_cleanup`.
use crate::logx::err_text;

use crate::export::pgcancel::Session;
use crate::gotime;
use crate::web::App;
use sqlx::{Connection, Row};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The bound of one pass.
const PASS_BOUND: Duration = Duration::from_secs(30);

/// AssetCleanupResult (no JSON tags: the Go field names).
#[derive(Default, Clone, Copy)]
pub struct CleanupResult {
    removed: i64,
    referenced: i64,
    retry: i64,
    skipped: i64,
}

/// AccountAssetCleanupStatus. Times are Unix nanoseconds.
#[derive(Default, Clone, Copy)]
pub struct Status {
    running: bool,
    last_checked_at: Option<i128>,
    last_success_at: Option<i128>,
    consecutive_failures: i64,
    result: CleanupResult,
}

impl Status {
    /// The JSON as Go encodes the struct, in field order.
    pub fn json(&self) -> String {
        let time = |t: Option<i128>| match t {
            // *time.Time of a time.Now(): the process's local zone.
            Some(n) => format!("\"{}\"", crate::localtime::rfc3339_nano(n)),
            None => "null".into(),
        };
        let r = self.result;
        format!(
            "{{\"running\":{},\"last_checked_at\":{},\"last_success_at\":{},\"consecutive_failures\":{},\"last_result\":{{\"Removed\":{},\"Referenced\":{},\"Retry\":{},\"Skipped\":{}}}}}",
            self.running,
            time(self.last_checked_at),
            time(self.last_success_at),
            self.consecutive_failures,
            r.removed,
            r.referenced,
            r.retry,
            r.skipped
        )
    }

    /// healthHandler's rule: degraded unless running, checked within the
    /// last three minutes, and without failures.
    pub fn degraded(&self, now_nanos: i128) -> bool {
        match self.last_checked_at {
            None => true,
            Some(t) => {
                !self.running
                    || now_nanos - t > 3 * 60 * 1_000_000_000
                    || self.consecutive_failures > 0
            }
        }
    }
}

#[derive(Default)]
pub struct Cleanup {
    status: Mutex<Status>,
}

impl Cleanup {
    pub fn status(&self) -> Status {
        *self.status.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn update(&self, f: impl FnOnce(&mut Status)) {
        f(&mut self.status.lock().unwrap_or_else(|e| e.into_inner()));
    }
}

impl Cleanup {
    /// The worker ended (the stop function `Start` returned was called):
    /// `status.Running = false`, which /api/health reports.
    pub fn stopped(&self) {
        self.update(|s| s.running = false);
    }
}

/// AccountAssetCleanup.Start: the first pass now, then once a minute.
pub fn start(app: Arc<App>) -> tokio::task::JoinHandle<()> {
    let cleanup = app.uploads.cleanup.clone();
    cleanup.update(|s| {
        s.running = true;
        s.last_checked_at = None;
    });
    let pool = app.state.pool.clone();
    let dir = app.uploads.upload_dir.clone();
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(60));
        loop {
            ticker.tick().await;
            let now = gotime::now_nanos();
            let unix = (now / 1_000_000_000) as i64;
            // The pass counts into `result` as it goes. When the bound
            // expires Go's RunOnce returns what it had counted so far with
            // the context's error, and the step in flight is not counted.
            // Its statement does not stay behind on the server: pgx cancels
            // it and closes the connection, so the transaction rolls back
            // and its locks (the advisory lock every pass takes first) are
            // free for the next pass. `Session::abort` does the same.
            let mut result = CleanupResult::default();
            let mut db = Session::new(&pool);
            let outcome =
                tokio::time::timeout(PASS_BOUND, run_once(&mut db, &dir, unix, &mut result)).await;
            match outcome {
                Err(_) => db.abort(),
                Ok(_) => db.finish(),
            }
            let failed = !matches!(outcome, Ok(None));
            let checked = gotime::now_nanos();
            cleanup.update(|s| {
                s.last_checked_at = Some(checked);
                s.result = result;
                if failed || result.retry > 0 {
                    s.consecutive_failures += 1;
                } else {
                    s.consecutive_failures = 0;
                    s.last_success_at = Some(checked);
                }
            });
            if failed || result.retry > 0 {
                eprintln!(
                    "WARN personal asset cleanup incomplete; durable retry remains component=account_asset_cleanup retry_count={} database_or_root_error={failed}",
                    result.retry
                );
                crate::logx::Rec::warn(
                    "account_asset_cleanup",
                    "personal asset cleanup incomplete; durable retry remains",
                )
                .raw("retry_count", result.retry)
                .raw("database_or_root_error", failed)
                .forward();
            }
        }
    })
}

/// RunOnce: counts each finished URL into `result` and returns the error
/// that stopped the pass, if any. The caller bounds the pass; when it drops
/// this future, `result` holds the URLs finished until then and `db` the
/// connection the pass was using.
async fn run_once(
    db: &mut Session,
    dir: &str,
    now: i64,
    result: &mut CleanupResult,
) -> Option<String> {
    if dir.is_empty() {
        return Some("upload cleanup is not configured".into());
    }
    match tokio::fs::symlink_metadata(dir).await {
        Err(e) => return Some(err_text(&e)),
        Ok(m) if !m.is_dir() || m.file_type().is_symlink() => {
            return Some("upload root must be a real directory".into());
        }
        Ok(_) => {}
    }
    let urls = match due(db, now).await {
        Ok(u) => u,
        Err(e) => return Some(err_text(&e)),
    };
    for url in urls {
        match process(db, dir, &url, now).await {
            Ok(Outcome::Removed) => result.removed += 1,
            Ok(Outcome::Referenced) => result.referenced += 1,
            Ok(Outcome::Retry) => result.retry += 1,
            Ok(Outcome::Skipped) => result.skipped += 1,
            Err(e) => return Some(e),
        }
    }
    None
}

/// Due: at most 25 queued URLs whose next attempt is due.
async fn due(db: &mut Session, now: i64) -> Result<Vec<String>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT file_url FROM account_asset_cleanup WHERE completed_at IS NULL AND next_attempt_at<=$1 ORDER BY requested_at,file_url LIMIT $2",
    )
    .bind(now)
    .bind(25i64)
    .fetch_all(db.conn().await?)
    .await?;
    rows.iter().map(|r| r.try_get::<String, _>(0)).collect()
}

enum Outcome {
    Removed,
    Referenced,
    Retry,
    Skipped,
}

const REFERENCES: &str = "SELECT EXISTS(SELECT 1 FROM users WHERE hichat_ascii_lower(avatar_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(avatar_animated_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(banner_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(banner_animated_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(wallpaper_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM servers WHERE hichat_ascii_lower(icon_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(banner_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM attachments WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM dm_attachments WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM report_attachments WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM feedback_attachments WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM server_emojis WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(animated_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM server_stickers WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(animated_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM user_entrance_sounds WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM soundboard_sounds WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM badges WHERE hichat_ascii_lower(icon)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM cosmetic_items WHERE hichat_ascii_lower(file_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(animated_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM link_previews WHERE hichat_ascii_lower(image_url)=hichat_ascii_lower($1) OR hichat_ascii_lower(favicon_url)=hichat_ascii_lower($1)) \
 OR EXISTS(SELECT 1 FROM user_equipped WHERE instr(lower(asset_snapshot),lower($1))>0)";

/// Process: claim the URL under the advisory lock, keep it while anything
/// references it, else retire it, remove the file and mark it complete.
async fn process(db: &mut Session, dir: &str, url: &str, now: i64) -> Result<Outcome, String> {
    let s = |e: sqlx::Error| err_text(&e);
    let mut tx = db.conn().await.map_err(s)?.begin().await.map_err(s)?;
    sqlx::query("SELECT pg_advisory_xact_lock(7341982002)")
        .execute(&mut *tx)
        .await
        .map_err(s)?;
    let claimed = sqlx::query(
        "UPDATE account_asset_cleanup SET attempts=attempts+1,next_attempt_at=$1 WHERE file_url=$2 AND completed_at IS NULL AND next_attempt_at<=$3",
    )
    .bind(now + 60)
    .bind(url)
    .bind(now)
    .execute(&mut *tx)
    .await
    .map_err(s)?;
    if claimed.rows_affected() != 1 {
        tx.commit().await.map_err(s)?;
        return Ok(Outcome::Skipped);
    }
    let referenced: bool = sqlx::query_scalar(REFERENCES)
        .bind(url)
        .fetch_one(&mut *tx)
        .await
        .map_err(s)?;
    if referenced {
        tx.commit().await.map_err(s)?;
        return Ok(Outcome::Referenced);
    }
    sqlx::query(
        "UPDATE account_asset_cleanup SET retired_at=COALESCE(retired_at,$1) WHERE file_url=$2",
    )
    .bind(now)
    .bind(url)
    .execute(&mut *tx)
    .await
    .map_err(s)?;
    tx.commit().await.map_err(s)?;
    let (d, u) = (dir.to_string(), url.to_string());
    let removed = tokio::task::spawn_blocking(move || remove_asset(&d, &u))
        .await
        .unwrap_or_else(|e| Err(err_text(&e)));
    if removed.is_err() {
        return Ok(Outcome::Retry);
    }
    match sqlx::query(
        "UPDATE account_asset_cleanup SET completed_at=$1 WHERE file_url=$2 AND retired_at IS NOT NULL",
    )
    .bind(now)
    .bind(url)
    .execute(db.conn().await.map_err(s)?)
    .await
    {
        Ok(_) => Ok(Outcome::Removed),
        // Go returns ("retry", err): the pass stops on the error.
        Err(e) => Err(err_text(&e)),
    }
}

/// removeAccountAsset: only a canonical local upload URL, never through a
/// symbolic link, only a regular file; a missing file is done.
fn remove_asset(dir: &str, url: &str) -> Result<(), String> {
    let Some(rel) = url.strip_prefix("/api/uploads/") else {
        return Err("not a local upload URL".into());
    };
    if rel.is_empty()
        || rel.contains(['%', '?', '#', ':', '\\', '\0'])
        || crate::mux::path_clean(rel) != rel
        || rel.starts_with('/')
        || rel == "."
        || rel == ".."
        || rel.starts_with("../")
    {
        return Err("noncanonical upload URL".into());
    }
    let parts: Vec<&str> = rel.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || p.trim_end_matches([' ', '.']) != *p)
    {
        return Err("ambiguous upload component".into());
    }
    let mut path = std::path::PathBuf::from(dir);
    for (i, part) in parts.iter().enumerate() {
        path.push(part);
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(err_text(&e)),
        };
        if meta.file_type().is_symlink() {
            return Err("symbolic upload path".into());
        }
        if i == parts.len() - 1 && !meta.is_file() {
            return Err("upload is not a regular file".into());
        }
    }
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(err_text(&e)),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_only_canonical_regular_files() {
        let dir = std::env::temp_dir().join(format!("hichat-cleanup-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("emojis")).unwrap();
        std::fs::write(dir.join("emojis").join("a.png"), b"1").unwrap();
        let base = dir.to_string_lossy().into_owned();
        for bad in [
            "/x/a.png",
            "/api/uploads/",
            "/api/uploads/a%20b",
            "/api/uploads/./a",
            "/api/uploads/../a",
            "/api/uploads/a./b",
            "/api/uploads/a\\b",
        ] {
            assert!(remove_asset(&base, bad).is_err(), "{bad}");
        }
        assert!(remove_asset(&base, "/api/uploads/emojis").is_err());
        assert!(remove_asset(&base, "/api/uploads/missing/x.png").is_ok());
        assert!(remove_asset(&base, "/api/uploads/emojis/a.png").is_ok());
        assert!(!dir.join("emojis").join("a.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn status_json_and_degraded() {
        let mut s = Status::default();
        assert_eq!(
            s.json(),
            "{\"running\":false,\"last_checked_at\":null,\"last_success_at\":null,\"consecutive_failures\":0,\"last_result\":{\"Removed\":0,\"Referenced\":0,\"Retry\":0,\"Skipped\":0}}"
        );
        assert!(s.degraded(0));
        s.running = true;
        s.last_checked_at = Some(10);
        assert!(!s.degraded(20));
        assert!(s.degraded(10 + 181 * 1_000_000_000));
    }
}
