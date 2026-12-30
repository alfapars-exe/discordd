//! The write side of services/audit_log_service.go: Write enqueues without
//! blocking (256 entries, a full queue drops the event), one writer task
//! snapshots the actor and target users, inserts the audit_logs row and hands
//! the event to the hub, and Stop drains what was accepted within five
//! seconds. The audit_event broadcast goes to the hub seam, which has no
//! connected viewers until `/ws` is ported.

use crate::goresp::Obj;
use sqlx::PgPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::sync::{Mutex, Notify, mpsc};
use tokio::task::JoinHandle;

const QUEUE: usize = 256;
const SHUTDOWN: Duration = Duration::from_secs(5);
const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(2);

/// models.UserSnapshot.
#[derive(Debug, Clone)]
pub struct Snapshot {
    pub id: String,
    pub username: String,
    pub display_name: String,
    pub avatar_url: String,
}

impl Snapshot {
    /// json.Marshal(UserSnapshot): the empty optional fields are omitted.
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("username", &self.username);
        if !self.display_name.is_empty() {
            o = o.str("display_name", &self.display_name);
        }
        if !self.avatar_url.is_empty() {
            o = o.str("avatar_url", &self.avatar_url);
        }
        o.finish()
    }
}

/// models.AuditLog as a caller hands it to Write.
#[derive(Debug, Clone, Default)]
pub struct Entry {
    pub server_id: String,
    pub actor_user_id: Option<String>,
    pub target_user_id: Option<String>,
    pub event_type: &'static str,
    /// Raw JSON; empty becomes "{}".
    pub metadata: String,
    pub actor_snapshot: Option<Snapshot>,
    pub target_snapshot: Option<Snapshot>,
}

struct Inner {
    tx: mpsc::Sender<Entry>,
    stopped: AtomicBool,
    stop: Notify,
    /// stopDeadline: five seconds after the stop was asked for.
    deadline: std::sync::OnceLock<tokio::time::Instant>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

#[derive(Clone)]
pub struct Audit {
    inner: Arc<Inner>,
}

impl Audit {
    /// NewAuditLogService + Start.
    pub fn start(pool: PgPool) -> Audit {
        let (tx, rx) = mpsc::channel(QUEUE);
        let inner = Arc::new(Inner {
            tx,
            stopped: AtomicBool::new(false),
            stop: Notify::new(),
            deadline: std::sync::OnceLock::new(),
            writer: Mutex::new(None),
        });
        let handle = tokio::spawn(writer(pool, rx, inner.clone()));
        inner
            .writer
            .try_lock()
            .expect("fresh audit writer")
            .replace(handle);
        Audit { inner }
    }

    /// A service's `audit` helper: its own logger's line, then Write.
    pub fn emit(&self, component: &'static str, entry: Entry) {
        crate::logx::Rec::info(component, "audit event emitted")
            .str("event_type", entry.event_type)
            .str("server_id", &entry.server_id)
            .log();
        self.write(entry);
    }

    /// auditLogService.Write.
    fn write(&self, mut entry: Entry) {
        if self.inner.stopped.load(Ordering::SeqCst) {
            return;
        }
        if entry.metadata.is_empty() {
            entry.metadata = "{}".to_string();
        }
        if let Err(e) = self.inner.tx.try_send(entry) {
            let event_type = match &e {
                tokio::sync::mpsc::error::TrySendError::Full(en)
                | tokio::sync::mpsc::error::TrySendError::Closed(en) => en.event_type,
            };
            crate::logx::Rec::warn("service.auditlog", "buffer full, dropping event")
                .str("event_type", event_type)
                .log();
        }
    }

    /// auditLogService.Stop: no new events, then the accepted ones are
    /// written for up to five seconds.
    pub async fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner
            .deadline
            .get_or_init(|| tokio::time::Instant::now() + SHUTDOWN);
        self.inner.stop.notify_one();
        if let Some(handle) = self.inner.writer.lock().await.take() {
            let _ = handle.await;
        }
        crate::logx::Rec::info("service.auditlog", "audit log service stopped").log();
    }
}

/// The stop has one deadline for the entry being written and the backlog. Go
/// cuts the one being written off at once and loses it; here it may finish.
async fn writer(pool: PgPool, mut rx: mpsc::Receiver<Entry>, inner: Arc<Inner>) {
    let deadline = || {
        let now = tokio::time::Instant::now();
        *inner.deadline.get_or_init(|| now + SHUTDOWN)
    };
    let mut dropped = 0;
    loop {
        tokio::select! {
            biased;
            () = inner.stop.notified() => break,
            entry = rx.recv() => match entry {
                Some(entry) => {
                    let work = persist(&pool, entry);
                    tokio::pin!(work);
                    tokio::select! {
                        biased;
                        () = &mut work => {}
                        () = inner.stop.notified() => {
                            if tokio::time::timeout_at(deadline(), work).await.is_err() {
                                dropped += 1;
                            }
                            break;
                        }
                    }
                }
                None => return,
            },
        }
    }
    let drained = tokio::time::timeout_at(deadline(), async {
        while let Ok(entry) = rx.try_recv() {
            persist(&pool, entry).await;
        }
    })
    .await;
    if drained.is_err() || dropped > 0 {
        while rx.try_recv().is_ok() {
            dropped += 1;
        }
        if dropped > 0 {
            crate::logx::Rec::warn(
                "service.auditlog",
                "audit shutdown deadline exceeded, dropping queued events",
            )
            .raw("count", dropped)
            .log();
        }
    }
}

/// userSnapshot: None when the user cannot be read. The read is
/// userRepo.GetByID, every column of it: a row Go cannot scan (a NULL
/// status, an infinite platform_banned_at) gives no snapshot here either.
/// `deadline` is persistAndBroadcast's snapshot context, two seconds for
/// the actor and the target together.
async fn snapshot(
    pool: &PgPool,
    user_id: &str,
    deadline: tokio::time::Instant,
) -> Option<Snapshot> {
    let read = async {
        let mut conn = pool.acquire().await.ok()?;
        crate::auth::repo::user_by_id(&mut conn, user_id)
            .await
            .ok()
            .flatten()
    };
    let user = tokio::time::timeout_at(deadline, read).await.ok()??;
    Some(Snapshot {
        id: user.id,
        username: user.username,
        display_name: user.display_name.unwrap_or_default(),
        avatar_url: user.avatar_url.unwrap_or_default(),
    })
}

/// A *string attribute.
fn opt_id(rec: crate::logx::Rec, key: &str, id: Option<&str>) -> crate::logx::Rec {
    // Go passes the pointer, so its line has the address of the string; the
    // id itself is written here.
    rec.str(key, id.unwrap_or("<nil>"))
}

/// persistAndBroadcast.
async fn persist(pool: &PgPool, mut entry: Entry) {
    let deadline = tokio::time::Instant::now() + SNAPSHOT_TIMEOUT;
    if entry.actor_snapshot.is_none()
        && let Some(id) = &entry.actor_user_id
    {
        entry.actor_snapshot = snapshot(pool, id, deadline).await;
    }
    if entry.target_snapshot.is_none()
        && let Some(id) = &entry.target_user_id
    {
        entry.target_snapshot = snapshot(pool, id, deadline).await;
    }
    let id = crate::auth::repo::random_hex(8);
    let inserted = sqlx::query(concat!(
        "INSERT INTO audit_logs (id, server_id, actor_user_id, target_user_id, ",
        "event_type, metadata, actor_snapshot, target_snapshot) ",
        "VALUES ($1, $2, $3, $4, $5, $6, $7, $8)"
    ))
    .bind(&id)
    .bind(&entry.server_id)
    .bind(&entry.actor_user_id)
    .bind(&entry.target_user_id)
    .bind(entry.event_type)
    .bind(&entry.metadata)
    .bind(entry.actor_snapshot.as_ref().map(Snapshot::to_json))
    .bind(entry.target_snapshot.as_ref().map(Snapshot::to_json))
    .execute(pool)
    .await;
    if let Err(e) = inserted {
        crate::logx::Rec::error("service.auditlog", "failed to insert audit entry")
            .err(
                "err",
                &format!("insert audit log: {}", crate::logx::db_err_text(&e)),
            )
            .str("event_type", entry.event_type)
            .str("server_id", &entry.server_id)
            .log();
        return;
    }
    // The best-effort created_at read-back; a failed read falls back to now.
    let created: Option<Option<i64>> = sqlx::query_scalar(concat!(
        "SELECT ",
        crate::epoch_micros!("created_at"),
        " FROM audit_logs WHERE id = $1"
    ))
    .bind(&id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let created_at = match created.flatten() {
        Some(micros) => crate::gotime::rfc3339_nano(micros),
        None => crate::gotime::rfc3339_nanos(crate::gotime::now_nanos()),
    };
    let viewers = allowed_viewers(pool, &entry.server_id).await;
    let rec = crate::logx::Rec::info("service.auditlog", "audit entry persisted")
        .str("id", &id)
        .str("event_type", entry.event_type)
        .str("server_id", &entry.server_id);
    let rec = opt_id(rec, "actor_id", entry.actor_user_id.as_deref());
    opt_id(rec, "target_id", entry.target_user_id.as_deref())
        .raw("viewers", viewers.len())
        .log();
    if viewers.is_empty() {
        return;
    }
    let mut o = Obj::new()
        .str("id", &id)
        .str("server_id", &entry.server_id)
        .opt_str("actor_user_id", entry.actor_user_id.as_deref())
        .opt_str("target_user_id", entry.target_user_id.as_deref())
        .str("event_type", entry.event_type)
        .str("metadata", &entry.metadata);
    if let Some(s) = &entry.actor_snapshot {
        o = o.raw("actor", &s.to_json());
    }
    if let Some(s) = &entry.target_snapshot {
        o = o.raw("target", &s.to_json());
    }
    let data = o.str("created_at", &created_at).finish();
    crate::hub::publish::to_users(
        &viewers,
        crate::hub::Frame {
            op: "audit_event",
            data: &data,
            ..Default::default()
        },
    );
}

/// canViewAudit: admin, kick, ban, mute or deafen members.
fn can_view_audit(p: i64) -> bool {
    use crate::servers::perm::{bit, has};
    [
        "PermAdmin",
        "PermKickMembers",
        "PermBanMembers",
        "PermMuteMembers",
        "PermDeafenMembers",
    ]
    .iter()
    .any(|name| has(p, bit(name).unwrap_or(0)))
}

/// allowedViewers: the online members of the server whose roles, OR-ed
/// together, pass canViewAudit (one batched role query, as in Go).
async fn allowed_viewers(pool: &PgPool, server: &str) -> Vec<String> {
    let online = crate::hub::publish::online_user_ids_for_server(server);
    if online.is_empty() {
        return Vec::new();
    }
    let rows: Result<Vec<(String, i64)>, sqlx::Error> = sqlx::query_as(
        "SELECT ur.user_id, r.permissions FROM roles r INNER JOIN user_roles ur ON r.id = ur.role_id \
         WHERE ur.server_id = $1 AND ur.user_id = ANY($2) ORDER BY r.position DESC",
    )
    .bind(server)
    .bind(&online)
    .fetch_all(pool)
    .await;
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            crate::logx::Rec::error("service.auditlog", "bulk role resolve failed")
                .str("server_id", server)
                .err("err", &crate::logx::err_text(&e))
                .log();
            return Vec::new();
        }
    };
    online
        .into_iter()
        .filter(|user| {
            let perms = rows
                .iter()
                .filter(|(u, _)| u == user)
                .fold(0, |acc, (_, p)| acc | p);
            can_view_audit(perms)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The entry being written and the ones behind it share the stop's five
    /// seconds.
    #[tokio::test]
    async fn the_stop_ends_with_a_silent_database() {
        let ((), took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let audit = Audit::start(pool);
            for _ in 0..3 {
                audit.write(Entry::default());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            audit.stop().await;
        })
        .await;
        assert!(took < Duration::from_secs(7), "{took:?}");
    }
}
