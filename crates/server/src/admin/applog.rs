//! services/app_log_service.go over repository/sqlite_app_log.go: the
//! structured app log. Producers enqueue without blocking (errors on a
//! 512-slot queue served first, the rest on 256 slots; a full queue counts a
//! drop), one writer task groups identical entries into batches of up to 64
//! rows, flushes every second, purges rows older than 7 days at start and
//! hourly, reports drops every minute, and drains within five seconds on stop.
//!
//! Go also feeds every slog warn/error record into this service
//! (logx.SetAppSink); the Rust server logs to stderr, so only the explicit
//! producers (client log, feedback, diagnostics) reach it.
use crate::logx::err_text;

use crate::goresp::{self, Obj};
use crate::gotime;
use sqlx::{PgPool, Row};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::task::JoinHandle;

pub const RETENTION_DAYS: i64 = 7;
const BATCH: usize = 64;
const MAX_BYTES: usize = 8 * 1024;
const NORMAL_CAPACITY: usize = 256;
const ERROR_CAPACITY: usize = 512;
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const DRAIN: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Error,
    Warn,
    Info,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Info => "info",
        }
    }
}

/// models.AppLog as the writer stores it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row_ {
    level: Level,
    category: String,
    user_id: Option<String>,
    server_id: Option<String>,
    message: String,
    metadata: String,
    created_at: String,
    last_seen_at: String,
    request_id: String,
    event_code: String,
    component: String,
    error_kind: String,
    occurrence_count: i64,
}

struct Pending {
    entry: Row_,
    metadata: BTreeMap<String, String>,
}

#[derive(Default)]
struct Counters {
    dropped: AtomicU64,
    dropped_error: AtomicU64,
    dropped_warn: AtomicU64,
    dropped_info: AtomicU64,
    write_failures: AtomicU64,
    failed_events: AtomicU64,
    excluded_deleted: AtomicU64,
    grouped_events: AtomicU64,
    /// Nanoseconds since the epoch of the last good write, 0 for never.
    last_success: AtomicI64,
}

struct Inner {
    pool: PgPool,
    normal: mpsc::Sender<Pending>,
    errors: mpsc::Sender<Pending>,
    stopped: AtomicBool,
    stop: Notify,
    /// stopDeadline: `DRAIN` after the stop was asked for.
    deadline: std::sync::OnceLock<tokio::time::Instant>,
    counters: Counters,
    writer: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct AppLog {
    inner: Arc<Inner>,
}

/// pkg.IsSecretLogKey.
pub(crate) fn is_secret_key(key: &str) -> bool {
    let k: String = key
        .chars()
        .filter(|c| !matches!(c, '-' | '_' | '.'))
        .collect::<String>()
        .to_lowercase();
    matches!(
        k.as_str(),
        "password"
            | "passwd"
            | "passwordhash"
            | "authorization"
            | "cookie"
            | "setcookie"
            | "token"
            | "authtoken"
            | "accesstoken"
            | "refreshtoken"
            | "apikey"
            | "secret"
            | "clientsecret"
            | "ticket"
            | "dsn"
            | "privatekey"
    )
}

/// pkg.SafeLogString: redacted, then cut to `limit` bytes on a character
/// boundary.
pub fn safe_log_string(s: &str, limit: usize) -> String {
    if limit == 0 {
        return String::new();
    }
    let s = crate::redact::redact_secrets(s);
    if s.len() <= limit {
        return s;
    }
    let mut end = limit;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// json.Marshal(map[string]string): sorted keys, Go's escapes.
fn marshal_map(m: &BTreeMap<String, String>) -> String {
    goresp::go_escape(serde_json::to_string(m).unwrap_or_else(|_| "{}".into()))
}

impl AppLog {
    /// NewAppLogService + Start.
    pub fn start(pool: PgPool) -> AppLog {
        let (normal, normal_rx) = mpsc::channel(NORMAL_CAPACITY);
        let (errors, errors_rx) = mpsc::channel(ERROR_CAPACITY);
        let inner = Arc::new(Inner {
            pool,
            normal,
            errors,
            stopped: AtomicBool::new(false),
            stop: Notify::new(),
            deadline: std::sync::OnceLock::new(),
            counters: Counters::default(),
            writer: Mutex::new(None),
        });
        let handle = tokio::spawn(writer(inner.clone(), normal_rx, errors_rx));
        if let Ok(mut w) = inner.writer.try_lock() {
            *w = Some(handle);
        }
        AppLog { inner }
    }

    /// AppLogService.Log; `request_id` is what pkg.RequestIDFrom(ctx) gives
    /// ("" outside a request).
    #[allow(clippy::too_many_arguments)]
    pub fn log(
        &self,
        level: Level,
        category: &str,
        user_id: Option<&str>,
        server_id: Option<&str>,
        message: &str,
        metadata: &BTreeMap<String, String>,
        request_id: &str,
    ) {
        let mut meta: BTreeMap<String, String> = BTreeMap::new();
        let mut budget: usize = 4600;
        for (key, value) in metadata {
            if meta.len() >= 48 || budget == 0 {
                break;
            }
            let k = safe_log_string(key, 128);
            let v = if is_secret_key(key) {
                "***".to_string()
            } else {
                safe_log_string(value, budget.min(2048))
            };
            if k.len() + v.len() > budget {
                continue;
            }
            budget -= k.len() + v.len();
            meta.insert(k, v);
        }
        if !request_id.is_empty() {
            meta.insert("request_id".into(), request_id.to_string());
        }
        let stamp = gotime::rfc3339_nanos(gotime::now_nanos());
        let get = |k: &str| meta.get(k).map(String::as_str).unwrap_or("");
        let mut entry = Row_ {
            level,
            category: category.to_string(),
            user_id: user_id.map(|v| safe_log_string(v, 128)),
            server_id: server_id.map(|v| safe_log_string(v, 128)),
            message: safe_log_string(message, 1024),
            metadata: String::new(),
            created_at: stamp.clone(),
            last_seen_at: stamp,
            request_id: safe_log_string(get("request_id"), 128),
            event_code: safe_log_string(get("event_code"), 128),
            component: safe_log_string(get("component"), 128),
            error_kind: safe_log_string(get("error_kind"), 64),
            occurrence_count: 1,
        };
        if entry.event_code.is_empty() {
            entry.event_code = format!("APP_{}", level.as_str().to_uppercase());
        }
        if entry.error_kind.is_empty() {
            entry.error_kind = if level == Level::Error {
                "internal"
            } else {
                "operational"
            }
            .into();
        }
        if entry.component.is_empty() {
            entry.component = category.to_string();
        }
        if self.inner.stopped.load(Ordering::SeqCst) {
            self.count_drop(level);
            return;
        }
        let queue = if level == Level::Error {
            &self.inner.errors
        } else {
            &self.inner.normal
        };
        if queue
            .try_send(Pending {
                entry,
                metadata: meta,
            })
            .is_err()
        {
            self.count_drop(level);
        }
    }

    fn count_drop(&self, level: Level) {
        count_drop(&self.inner.counters, level);
    }

    /// Health(): GET /api/admin/logs/health.
    pub fn health_json(&self) -> String {
        let c = &self.inner.counters;
        let last = match c.last_success.load(Ordering::SeqCst) {
            n if n > 0 => gotime::rfc3339_nanos(i128::from(n)),
            _ => String::new(),
        };
        let len = |s: &mpsc::Sender<Pending>| s.max_capacity() - s.capacity();
        let n = |a: &AtomicU64| a.load(Ordering::SeqCst).to_string();
        Obj::new()
            .raw("error_queue", &len(&self.inner.errors).to_string())
            .raw("normal_queue", &len(&self.inner.normal).to_string())
            .raw("error_capacity", &ERROR_CAPACITY.to_string())
            .raw("normal_capacity", &NORMAL_CAPACITY.to_string())
            .raw("dropped_error", &n(&c.dropped_error))
            .raw("dropped_warn", &n(&c.dropped_warn))
            .raw("dropped_info", &n(&c.dropped_info))
            .raw("write_failures", &n(&c.write_failures))
            .raw("failed_events", &n(&c.failed_events))
            .raw("excluded_deleted", &n(&c.excluded_deleted))
            .raw("grouped_events", &n(&c.grouped_events))
            .str("last_success_at", &last)
            .raw("retention_days", &RETENTION_DAYS.to_string())
            .finish()
    }

    /// Stop: no new entries, then the writer drains within five seconds.
    pub async fn stop(&self) {
        self.inner
            .deadline
            .get_or_init(|| tokio::time::Instant::now() + DRAIN);
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.stop.notify_one();
        let handle = self.inner.writer.lock().await.take();
        if let Some(h) = handle {
            let _ = h.await;
        }
    }
}

fn count_drop(c: &Counters, level: Level) {
    c.dropped.fetch_add(1, Ordering::SeqCst);
    match level {
        Level::Error => c.dropped_error.fetch_add(1, Ordering::SeqCst),
        Level::Warn => c.dropped_warn.fetch_add(1, Ordering::SeqCst),
        Level::Info => c.dropped_info.fetch_add(1, Ordering::SeqCst),
    };
}

async fn writer(
    inner: Arc<Inner>,
    mut normal: mpsc::Receiver<Pending>,
    mut errors: mpsc::Receiver<Pending>,
) {
    let start = tokio::time::Instant::now();
    let mut ticker =
        tokio::time::interval_at(start + Duration::from_secs(1), Duration::from_secs(1));
    let mut hourly =
        tokio::time::interval_at(start + Duration::from_secs(3600), Duration::from_secs(3600));
    let mut watchdog =
        tokio::time::interval_at(start + Duration::from_secs(60), Duration::from_secs(60));
    let mut batch: Vec<Pending> = Vec::with_capacity(BATCH);
    // time.Ticker keeps one missed tick, not all of them.
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    purge(&inner).await;
    loop {
        if inner.stopped.load(Ordering::SeqCst) {
            drain(&inner, batch, &mut normal, &mut errors).await;
            return;
        }
        let entry = match errors.try_recv() {
            Ok(e) => Some(e),
            Err(_) => {
                tokio::select! {
                    biased;
                    _ = inner.stop.notified() => continue,
                    Some(e) = errors.recv() => Some(e),
                    Some(e) = normal.recv() => Some(e),
                    _ = ticker.tick() => {
                        if !batch.is_empty() {
                            flush(&inner, std::mem::take(&mut batch), WRITE_TIMEOUT).await;
                        }
                        None
                    }
                    _ = hourly.tick() => { purge(&inner).await; None }
                    _ = watchdog.tick() => {
                        let n = inner.counters.dropped.swap(0, Ordering::SeqCst);
                        if n > 0 {
                            eprintln!("WARN app log entries dropped component=service.applog count={n}");
                        }
                        None
                    }
                }
            }
        };
        if let Some(e) = entry {
            batch.push(e);
            if batch.len() >= BATCH {
                flush(&inner, std::mem::take(&mut batch), WRITE_TIMEOUT).await;
            }
        }
    }
}

/// drain: errors first, batches of 64, everything left after the deadline
/// counted as dropped.
async fn drain(
    inner: &Inner,
    mut batch: Vec<Pending>,
    normal: &mut mpsc::Receiver<Pending>,
    errors: &mut mpsc::Receiver<Pending>,
) {
    let now = tokio::time::Instant::now();
    let deadline = *inner.deadline.get_or_init(|| now + DRAIN);
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            for p in &batch {
                count_drop(&inner.counters, p.entry.level);
            }
            while let Ok(e) = errors.try_recv() {
                count_drop(&inner.counters, e.entry.level);
            }
            while let Ok(e) = normal.try_recv() {
                count_drop(&inner.counters, e.entry.level);
            }
            return;
        }
        if batch.len() >= BATCH {
            flush(inner, std::mem::take(&mut batch), left.min(WRITE_TIMEOUT)).await;
        }
        if let Ok(e) = errors.try_recv() {
            batch.push(e);
            continue;
        }
        match normal.try_recv() {
            Ok(e) => batch.push(e),
            Err(_) => {
                flush(inner, batch, left.min(WRITE_TIMEOUT)).await;
                return;
            }
        }
    }
}

/// The entry with the longest key plus value: Go walks a map, so ties fall
/// any way; here the first in key order wins.
fn longest_key(m: &BTreeMap<String, String>) -> Option<String> {
    let mut best: Option<(&String, usize)> = None;
    for (k, v) in m {
        let n = k.len() + v.len();
        if best.is_none_or(|(_, b)| n > b) {
            best = Some((k, n));
        }
    }
    best.map(|(k, _)| k.clone())
}

async fn flush(inner: &Inner, pending: Vec<Pending>, timeout: Duration) {
    if pending.is_empty() {
        return;
    }
    let total = pending.len() as u64;
    let mut rows: Vec<Row_> = Vec::with_capacity(pending.len());
    let mut keys: Vec<Row_> = Vec::new();
    for mut p in pending {
        p.entry.metadata = marshal_map(&p.metadata);
        let fixed = |e: &Row_| {
            e.message.len()
                + e.component.len()
                + e.event_code.len()
                + e.error_kind.len()
                + e.request_id.len()
                + 512
        };
        while p.entry.metadata.len() + fixed(&p.entry) > MAX_BYTES && !p.metadata.is_empty() {
            if let Some(k) = longest_key(&p.metadata) {
                p.metadata.remove(&k);
            }
            p.entry.metadata = marshal_map(&p.metadata);
        }
        // The grouping key: every stored field but the times and count.
        let mut key = p.entry.clone();
        key.created_at.clear();
        key.last_seen_at.clear();
        match keys.iter().position(|k| *k == key) {
            Some(i) => {
                let row = &mut rows[i];
                row.occurrence_count += 1;
                if p.entry.last_seen_at > row.last_seen_at {
                    row.last_seen_at = p.entry.last_seen_at.clone();
                }
                if p.entry.created_at < row.created_at {
                    row.created_at = p.entry.created_at.clone();
                }
                inner.counters.grouped_events.fetch_add(1, Ordering::SeqCst);
            }
            None => {
                keys.push(key);
                rows.push(p.entry);
            }
        }
    }
    let c = &inner.counters;
    match tokio::time::timeout(timeout, insert_batch(&inner.pool, &rows)).await {
        Ok(Ok(written)) => {
            if written < rows.len() as u64 {
                c.excluded_deleted
                    .fetch_add(rows.len() as u64 - written, Ordering::SeqCst);
            }
            c.last_success.store(
                i64::try_from(gotime::now_nanos()).unwrap_or(i64::MAX),
                Ordering::SeqCst,
            );
        }
        Ok(Err(e)) => {
            c.write_failures.fetch_add(1, Ordering::SeqCst);
            c.failed_events.fetch_add(total, Ordering::SeqCst);
            eprintln!(
                "ERROR failed to write log batch component=service.applog count={} written_rows=0 failed_events={total} err={}",
                rows.len(),
                crate::redact::redact_secrets(&format!(
                    "insert app log batch: {e}",
                    e = err_text(&e)
                ))
            );
        }
        Err(_) => {
            c.write_failures.fetch_add(1, Ordering::SeqCst);
            c.failed_events.fetch_add(total, Ordering::SeqCst);
            eprintln!(
                "ERROR failed to write log batch component=service.applog count={} written_rows=0 failed_events={total} err=context deadline exceeded",
                rows.len()
            );
        }
    }
}

/// InsertBatch: owners deleted meanwhile are filtered inside the statement.
async fn insert_batch(pool: &PgPool, rows: &[Row_]) -> Result<u64, sqlx::Error> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut values = Vec::with_capacity(rows.len());
    for i in 0..rows.len() {
        let b = i * 13;
        values.push(format!(
            "(${},${},${},${},${},${},CAST(${} AS TIMESTAMPTZ),${},${},${},${},CAST(${} AS BIGINT),CAST(${} AS TIMESTAMPTZ))",
            b + 1,
            b + 2,
            b + 3,
            b + 4,
            b + 5,
            b + 6,
            b + 7,
            b + 8,
            b + 9,
            b + 10,
            b + 11,
            b + 12,
            b + 13
        ));
    }
    let sql = format!(
        "WITH incoming(level,category,user_id,server_id,message,metadata,created_at,request_id,event_code,component,error_kind,occurrence_count,last_seen_at) AS (VALUES {})
 INSERT INTO app_logs(level,category,user_id,server_id,message,metadata,created_at,request_id,event_code,component,error_kind,occurrence_count,last_seen_at)
 SELECT i.* FROM incoming i WHERE NOT EXISTS(SELECT 1 FROM users u WHERE u.id=i.user_id AND u.deleted_at IS NOT NULL)",
        values.join(",")
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
    for r in rows {
        q = q
            .bind(r.level.as_str())
            .bind(&r.category)
            .bind(&r.user_id)
            .bind(&r.server_id)
            .bind(&r.message)
            .bind(&r.metadata)
            .bind(&r.created_at)
            .bind(&r.request_id)
            .bind(&r.event_code)
            .bind(&r.component)
            .bind(&r.error_kind)
            .bind(r.occurrence_count.max(1).to_string())
            .bind(&r.last_seen_at);
    }
    Ok(q.execute(pool).await?.rows_affected())
}

/// The purge cutoff, `time.Now().AddDate(0, 0, -7).UTC()` as
/// "2006-01-02 15:04:05": seven calendar days back in the process's local
/// zone (the same wall clock, so 167 or 169 hours across a daylight saving
/// change), printed in UTC.
fn purge_cutoff(now_nanos: i128) -> String {
    let cutoff = crate::localtime::add_days(now_nanos, -RETENTION_DAYS);
    let secs = cutoff.div_euclid(1_000_000_000) as i64;
    let s = gotime::rfc3339_nano(secs * 1_000_000);
    s.trim_end_matches('Z').replacen('T', " ", 1)
}

/// purgeExpired: up to 1000 rows a statement until fewer come back, within
/// two seconds. The stop cuts it off, silently.
async fn purge(inner: &Inner) {
    tokio::select! {
        biased;
        // The writer looks at `stopped` next.
        () = inner.stop.notified() => {}
        () = purge_expired(&inner.pool) => {}
    }
}

async fn purge_expired(pool: &PgPool) {
    let cutoff = purge_cutoff(gotime::now_nanos());
    let work = async {
        loop {
            match sqlx::query(
                "DELETE FROM app_logs WHERE id IN (SELECT id FROM app_logs WHERE created_at < $1::timestamptz ORDER BY created_at LIMIT 1000)",
            )
            .bind(&cutoff)
            .execute(pool)
            .await
            {
                Err(e) => {
                    eprintln!(
                        "WARN app log purge failed component=service.applog err=delete old app logs: {e}"
                    );
                    return;
                }
                Ok(r) if r.rows_affected() < 1000 => return,
                Ok(_) => {}
            }
        }
    };
    if tokio::time::timeout(WRITE_TIMEOUT, work).await.is_err() {
        eprintln!(
            "WARN app log purge failed component=service.applog err=delete old app logs: context deadline exceeded"
        );
    }
}

// ---------------------------------------------------------------- reads

/// models.AppLogFilter.
#[derive(Debug, Default)]
pub struct Filter {
    pub level: String,
    pub category: String,
    pub search: String,
    pub limit: i64,
    pub offset: i64,
    pub request_id: String,
    pub event_code: String,
    pub component: String,
    pub from: String,
    pub to: String,
}

/// AppLogService.List: `from` is raised to the retention cutoff, then the
/// repository's count and page.
pub async fn list(pool: &PgPool, mut f: Filter) -> Result<(String, i64), String> {
    let now = gotime::now_nanos();
    // time.Now().AddDate(0, 0, -7): calendar days in the local zone.
    let cutoff = crate::localtime::add_days(now, -RETENTION_DAYS);
    match gotime::parse_rfc3339(&f.from) {
        Some(t) if t >= cutoff => {}
        _ => f.from = gotime::rfc3339_nanos(cutoff),
    }
    let mut conds: Vec<String> = Vec::new();
    let mut args: Vec<String> = Vec::new();
    let push = |conds: &mut Vec<String>, args: &mut Vec<String>, sql: &str, v: &str| {
        args.push(v.to_string());
        conds.push(sql.replace('?', &format!("${}", args.len())));
    };
    for (col, v) in [
        ("a.request_id", &f.request_id),
        ("a.event_code", &f.event_code),
        ("a.component", &f.component),
    ] {
        if !v.is_empty() {
            push(&mut conds, &mut args, &format!("{col} = ?"), v);
        }
    }
    if !f.from.is_empty() {
        push(
            &mut conds,
            &mut args,
            "a.created_at >= ?::timestamptz",
            &f.from,
        );
    }
    if !f.to.is_empty() {
        push(
            &mut conds,
            &mut args,
            "a.created_at <= ?::timestamptz",
            &f.to,
        );
    }
    if !f.level.is_empty() {
        push(&mut conds, &mut args, "a.level = ?", &f.level);
    }
    if !f.category.is_empty() {
        push(&mut conds, &mut args, "a.category = ?", &f.category);
    }
    if !f.search.is_empty() {
        let like = format!("%{}%", f.search);
        let mut parts = Vec::new();
        for col in [
            "a.message",
            "u.username",
            "u.display_name",
            "a.request_id",
            "a.event_code",
            "a.component",
        ] {
            args.push(like.clone());
            parts.push(format!("{col} LIKE ${}", args.len()));
        }
        conds.push(format!("({})", parts.join(" OR ")));
    }
    let where_ = if conds.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", conds.join(" AND "))
    };
    let count_sql =
        format!("SELECT COUNT(*) FROM app_logs a LEFT JOIN users u ON a.user_id = u.id{where_}");
    let mut q = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(count_sql));
    for a in &args {
        q = q.bind(a);
    }
    let total = q
        .fetch_one(pool)
        .await
        .map_err(|e| format!("count app logs: {e}", e = err_text(&e)))?;
    let limit = if f.limit <= 0 || f.limit > 100 {
        50
    } else {
        f.limit
    };
    let offset = f.offset.max(0);
    let page_sql = format!(
        "SELECT a.id, a.level, a.category, a.user_id, a.server_id, a.message, a.metadata, {},
		u.username, u.display_name, a.request_id, a.event_code, a.component, a.error_kind, a.occurrence_count, {}
		FROM app_logs a LEFT JOIN users u ON a.user_id = u.id{where_} ORDER BY a.created_at DESC,a.id DESC LIMIT ${} OFFSET ${}",
        crate::epoch_micros!("a.created_at"),
        crate::epoch_micros!("COALESCE(a.last_seen_at,a.created_at)"),
        args.len() + 1,
        args.len() + 2
    );
    let mut q = sqlx::query(sqlx::AssertSqlSafe(page_sql));
    for a in &args {
        q = q.bind(a);
    }
    let rows = q
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .map_err(|e| format!("list app logs: {e}", e = err_text(&e)))?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let scan = || -> Result<String, sqlx::Error> {
            let metadata: Option<String> = row.try_get(6)?;
            let metadata = metadata.ok_or_else(|| sqlx::Error::Decode("NULL metadata".into()))?;
            let created: i64 = row.try_get(7)?;
            let last: i64 = row.try_get(15)?;
            Ok(Obj::new()
                .str("id", &row.try_get::<String, _>(0)?)
                .str("level", &row.try_get::<String, _>(1)?)
                .str("category", &row.try_get::<String, _>(2)?)
                .opt_str("user_id", row.try_get::<Option<String>, _>(3)?.as_deref())
                .opt_str("server_id", row.try_get::<Option<String>, _>(4)?.as_deref())
                .str("message", &row.try_get::<String, _>(5)?)
                .str("metadata", &metadata)
                .str("created_at", &gotime::rfc3339_nano(created))
                .opt_str("username", row.try_get::<Option<String>, _>(8)?.as_deref())
                .opt_str(
                    "display_name",
                    row.try_get::<Option<String>, _>(9)?.as_deref(),
                )
                .str("request_id", &row.try_get::<String, _>(10)?)
                .str("event_code", &row.try_get::<String, _>(11)?)
                .str("component", &row.try_get::<String, _>(12)?)
                .str("error_kind", &row.try_get::<String, _>(13)?)
                .raw("occurrence_count", &row.try_get::<i64, _>(14)?.to_string())
                .str("last_seen_at", &gotime::rfc3339_nano(last))
                .finish())
        };
        items.push(scan().map_err(|e| format!("scan app log: {e}", e = err_text(&e)))?);
    }
    let logs = if items.is_empty() {
        "null".to_string()
    } else {
        format!("[{}]", items.join(","))
    };
    Ok((logs, total))
}

/// DeleteAll.
pub async fn clear(pool: &PgPool) -> Result<(), String> {
    sqlx::query("DELETE FROM app_logs")
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|e| format!("clear app logs: {e}", e = err_text(&e)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The stop cuts a purge off, and a write of the drain has no more time
    /// than any other.
    #[tokio::test]
    async fn the_stop_ends_with_a_silent_database() {
        let ((), took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let log = AppLog::start(pool);
            tokio::time::sleep(Duration::from_millis(10)).await;
            log.stop().await;
        })
        .await;
        assert!(took < Duration::from_secs(1), "purge: {took:?}");
        tokio::time::resume();
        let ((), took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let log = AppLog::start(pool);
            log.log(
                Level::Error,
                "general",
                None,
                None,
                "m",
                &BTreeMap::new(),
                "",
            );
            log.stop().await;
        })
        .await;
        assert!(took < Duration::from_secs(4), "write: {took:?}");
    }

    /// A locked table costs the writes their two seconds and the pool
    /// nothing; the writes that were reported as failed do not follow later.
    #[tokio::test]
    async fn a_locked_table_does_not_eat_the_pool() {
        use sqlx::Connection;
        let tables = "
            CREATE TABLE users (id text, deleted_at timestamptz);
            CREATE TABLE app_logs (id bigserial, level text, category text, user_id text,
                server_id text, message text, metadata text, created_at timestamptz,
                request_id text, event_code text, component text, error_kind text,
                occurrence_count bigint, last_seen_at timestamptz)";
        let Some((pool, mut beside)) = crate::db::tests::schema(2, tables).await else {
            return;
        };
        let log = AppLog::start(pool.clone());
        log.stop().await;
        let write = async || {
            let pending = Pending {
                entry: Row_ {
                    level: Level::Error,
                    category: "general".into(),
                    user_id: None,
                    server_id: None,
                    message: "m".into(),
                    metadata: String::new(),
                    created_at: "2026-01-01 00:00:00".into(),
                    last_seen_at: "2026-01-01 00:00:00".into(),
                    request_id: String::new(),
                    event_code: String::new(),
                    component: String::new(),
                    error_kind: String::new(),
                    occurrence_count: 1,
                },
                metadata: BTreeMap::new(),
            };
            flush(&log.inner, vec![pending], WRITE_TIMEOUT).await;
        };
        // Open already: the limit of a write is for the statement.
        drop(crate::db::tests::both(&pool).await);
        write().await;
        let mut lock = beside.begin().await.unwrap();
        let sql = "LOCK TABLE app_logs";
        sqlx::raw_sql(sql).execute(&mut *lock).await.unwrap();
        for _ in 0..3 {
            write().await;
        }
        assert_eq!(log.inner.counters.write_failures.load(Ordering::SeqCst), 3);
        let waiting = "SELECT count(*) FROM pg_locks
             WHERE relation = 'app_logs'::regclass AND NOT granted";
        crate::db::tests::until(&mut lock, waiting, 0).await;
        drop(crate::db::tests::both(&pool).await);
        lock.rollback().await.unwrap();
        write().await;
        let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM app_logs")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 2);
        pool.close().await;
        crate::db::tests::drop_schema(beside).await;
    }

    #[test]
    fn secret_keys() {
        assert!(is_secret_key("Pass_word"));
        assert!(is_secret_key("api-key"));
        assert!(is_secret_key("Set-Cookie"));
        assert!(is_secret_key("private.key"));
        assert!(!is_secret_key("x_token"));
        assert!(!is_secret_key("component"));
    }

    #[test]
    fn safe_strings_cut_on_char_boundaries() {
        assert_eq!(safe_log_string("abc", 0), "");
        assert_eq!(safe_log_string("héllo", 2), "h");
        assert_eq!(safe_log_string("héllo", 3), "hé");
        assert_eq!(safe_log_string("x token=abc&y=1", 100), "x token=***&y=1");
    }

    #[test]
    fn cutoff_format() {
        // 2026-12-21T10:11:12.5Z
        let now = (1_797_847_872_i128) * 1_000_000_000 + 500_000_000;
        let c = purge_cutoff(now);
        assert_eq!(c.len(), 19);
        assert!(c.contains(' '));
    }

    #[test]
    fn longest_is_deterministic() {
        let mut m = BTreeMap::new();
        m.insert("b".to_string(), "xx".to_string());
        m.insert("a".to_string(), "yy".to_string());
        assert_eq!(longest_key(&m).as_deref(), Some("a"));
    }
}
