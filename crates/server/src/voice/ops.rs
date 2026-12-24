//! The WebSocket voice ops (ws/client_voice.go), their callbacks
//! (voice_callback_wiring.go), the moderation pre-check
//! (voice_authorizer.go) and the voice activity writer
//! (voice_activity_writer.go).
use crate::logx::err_text;

use super::Voice;
use super::state::{DEAFEN_MEMBERS, MOVE_MEMBERS, MUTE_MEMBERS};
use crate::gojson::Field;
use crate::servers::perm;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

fn opt_bool(f: &Field) -> Option<bool> {
    match f {
        Field::Bool(b) => Some(*b),
        _ => None,
    }
}

/// One decoded voice op.
pub enum Op {
    Join {
        channel: String,
        muted: bool,
        deafened: bool,
    },
    Leave,
    Activity,
    State {
        muted: Option<bool>,
        deafened: Option<bool>,
        streaming: Option<bool>,
    },
    AdminState {
        target: String,
        muted: Option<bool>,
        deafened: Option<bool>,
    },
    Move {
        target: String,
        channel: String,
    },
    Disconnect {
        target: String,
    },
    Watch {
        streamer: String,
        watching: bool,
    },
}

impl Op {
    /// The op from its decoded `d` fields (see hub/inbound.rs for the
    /// field specs), or None for what Go drops before the callback.
    pub fn from_fields(op: &str, user: &str, f: &[Field]) -> Option<Op> {
        let warn = |msg: &str| {
            eprintln!("WARN ws.dispatch {msg} user_id={user}");
            crate::logx::Rec::warn("ws.dispatch", msg)
                .str("user_id", user)
                .forward();
        };
        Some(match op {
            "voice_join" => {
                let channel = f[0].string();
                if channel.is_empty() {
                    warn("voice_join without channel_id");
                    return None;
                }
                Op::Join {
                    channel,
                    muted: f[1].boolean(),
                    deafened: f[2].boolean(),
                }
            }
            "voice_state_update_request" => Op::State {
                muted: opt_bool(&f[0]),
                deafened: opt_bool(&f[1]),
                streaming: opt_bool(&f[2]),
            },
            "voice_admin_state_update" => {
                let target = f[0].string();
                if target.is_empty() {
                    warn("voice_admin_state_update missing target_user_id");
                    return None;
                }
                Op::AdminState {
                    target,
                    muted: opt_bool(&f[1]),
                    deafened: opt_bool(&f[2]),
                }
            }
            "voice_move_user" => {
                let (target, channel) = (f[0].string(), f[1].string());
                if target.is_empty() || channel.is_empty() {
                    warn("voice_move_user missing fields");
                    return None;
                }
                Op::Move { target, channel }
            }
            "voice_disconnect_user" => {
                let target = f[0].string();
                if target.is_empty() {
                    warn("voice_disconnect_user missing target_user_id");
                    return None;
                }
                Op::Disconnect { target }
            }
            "screen_share_watch" => {
                let streamer = f[0].string();
                if streamer.is_empty() {
                    warn("screen_share_watch missing streamer_user_id");
                    return None;
                }
                Op::Watch {
                    streamer,
                    watching: f[1].boolean(),
                }
            }
            _ => return None,
        })
    }
}

/// voiceAdminAuthorizer.CanModerateVoiceTarget.
async fn authorized(v: &Voice, actor: &str, target: &str, action: &str) -> bool {
    if action == "move" && actor == target {
        return true;
    }
    let Some(state) = v.user_state(target) else {
        return false;
    };
    if state.channel_id.is_empty() {
        return false;
    }
    let deadline = crate::db::broadcast_deadline();
    let Ok(p) = super::state::bounded_perms(&v.pool, deadline, actor, &state.channel_id).await
    else {
        return false;
    };
    match action {
        "mute" => perm::has(p, MUTE_MEMBERS) || perm::has(p, DEAFEN_MEMBERS),
        "move" | "disconnect" => perm::has(p, MOVE_MEMBERS),
        _ => false,
    }
}

/// The voice callbacks' error record (voice_callback_wiring.go: hubLogger,
/// component "server"); `fields` is the stderr text, `attrs` the record's.
fn log_err(what: &str, fields: &str, attrs: &[(&str, &str)], e: &crate::goresp::GoError) {
    eprintln!(
        "ERROR ws.hub {what} area=voice {fields} err={:?}",
        e.message()
    );
    crate::logx::Rec::error("server", what)
        .str("area", "voice")
        .strs(attrs)
        .err("err", &e.message())
        .forward();
}

/// Runs the op's callback (inside the user's ordered dispatch).
pub async fn run(user: String, info: crate::hub::UserInfo, op: Op) {
    let Some(v) = super::get() else { return };
    match op {
        Op::Join {
            channel,
            muted,
            deafened,
        } => {
            match v
                .join(
                    &user,
                    &info.username,
                    &info.display_name,
                    &info.avatar_url,
                    &channel,
                    muted,
                    deafened,
                )
                .await
            {
                Ok(()) => enqueue_activity(&user, &channel),
                Err(e) => log_err(
                    "voice join failed",
                    &format!("user_id={user} channel_id={channel}"),
                    &[("user_id", &user), ("channel_id", &channel)],
                    &e,
                ),
            }
        }
        Op::Leave => v.leave(&user, true).await,
        Op::Activity => v.update_activity(&user),
        Op::State {
            muted,
            deafened,
            streaming,
        } => {
            if let Err(e) = v.update_state(&user, muted, deafened, streaming).await {
                log_err(
                    "voice state update failed",
                    &format!("user_id={user}"),
                    &[("user_id", &user)],
                    &e,
                );
            }
        }
        Op::AdminState {
            target,
            muted,
            deafened,
        } => {
            if !authorized(&v, &user, &target, "mute").await {
                eprintln!(
                    "WARN ws.dispatch voice_admin_state_update denied: insufficient perms actor_id={user} target_id={target}"
                );
                crate::logx::Rec::warn(
                    "ws.dispatch",
                    "voice_admin_state_update denied: insufficient perms",
                )
                .str("actor_id", &user)
                .str("target_id", &target)
                .forward();
                return;
            }
            if let Err(e) = v.admin_update_state(&user, &target, muted, deafened).await {
                log_err(
                    "voice admin state update failed",
                    &format!("admin_user_id={user} target_user_id={target}"),
                    &[("admin_user_id", &user), ("target_user_id", &target)],
                    &e,
                );
            }
        }
        Op::Move { target, channel } => {
            if !authorized(&v, &user, &target, "move").await {
                eprintln!(
                    "WARN ws.dispatch voice_move_user denied: insufficient perms actor_id={user} target_id={target}"
                );
                crate::logx::Rec::warn("ws.dispatch", "voice_move_user denied: insufficient perms")
                    .str("actor_id", &user)
                    .str("target_id", &target)
                    .forward();
                return;
            }
            if let Err(e) = v.move_user(&user, &target, &channel).await {
                log_err(
                    "voice move user failed",
                    &format!("mover_user_id={user} target_user_id={target} channel_id={channel}"),
                    &[
                        ("mover_user_id", &user),
                        ("target_user_id", &target),
                        ("channel_id", &channel),
                    ],
                    &e,
                );
            }
        }
        Op::Disconnect { target } => {
            if !authorized(&v, &user, &target, "disconnect").await {
                eprintln!(
                    "WARN ws.dispatch voice_disconnect_user denied: insufficient perms actor_id={user} target_id={target}"
                );
                crate::logx::Rec::warn(
                    "ws.dispatch",
                    "voice_disconnect_user denied: insufficient perms",
                )
                .str("actor_id", &user)
                .str("target_id", &target)
                .forward();
                return;
            }
            if let Err(e) = v.admin_disconnect(&user, &target).await {
                log_err(
                    "voice admin disconnect user failed",
                    &format!("disconnecter_user_id={user} target_user_id={target}"),
                    &[("disconnecter_user_id", &user), ("target_user_id", &target)],
                    &e,
                );
            }
        }
        Op::Watch { streamer, watching } => v.watch_screen_share(&user, &streamer, watching),
    }
}

// ---------------------------------------------------------------- activity

type Update = (String, String);

/// voiceActivityWriter's admission: `stopped` and the queue's sending side
/// under one lock, as Go keeps `stopped` and `close(w.queue)` under `w.mu`
/// (voice_activity_writer.go:71-84, 97-100). `queue` is None before the
/// writer starts and after the stop closed it.
struct Admission {
    started: bool,
    stopped: bool,
    queue: Option<mpsc::Sender<Update>>,
}

/// The writer's lifecycle: the admission, the count of updates that were
/// never written, and the worker.
struct Activity {
    admission: std::sync::Mutex<Admission>,
    dropped: std::sync::atomic::AtomicU64,
    worker: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Activity {
    const fn new() -> Activity {
        Activity {
            admission: std::sync::Mutex::new(Admission {
                started: false,
                stopped: false,
                queue: None,
            }),
            dropped: std::sync::atomic::AtomicU64::new(0),
            worker: std::sync::Mutex::new(None),
        }
    }

    fn admission(&self) -> std::sync::MutexGuard<'_, Admission> {
        self.admission.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// enqueue (voice_activity_writer.go:71-84): refused without a word
    /// once stopped; a full queue counts the update as dropped. Under the
    /// admission lock, so a stop cannot close the queue between the check
    /// and the send. True when the update is in the queue.
    fn enqueue(&self, update: Update) -> bool {
        let admission = self.admission();
        if admission.stopped {
            return false;
        }
        let Some(queue) = &admission.queue else {
            return false;
        };
        if queue.try_send(update).is_err() {
            self.add_dropped(1);
            return false;
        }
        true
    }

    /// The first half of stop: admission closes and the queue with it
    /// (dropping the only sender is `close(w.queue)`); the worker writes
    /// what the queue still holds and then sees its end.
    fn close(&self) {
        let mut admission = self.admission();
        admission.stopped = true;
        admission.queue = None;
    }

    fn add_dropped(&self, n: usize) {
        let n = u64::try_from(n).unwrap_or(u64::MAX);
        let _ = self.dropped.try_update(
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
            |c| Some(c.saturating_add(n)),
        );
    }

    /// reportDropped: the count since the last report, if any.
    fn report_dropped(&self) {
        let count = self.dropped.swap(0, std::sync::atomic::Ordering::SeqCst);
        if count > 0 {
            crate::logx::Rec::warn("server", "voice activity updates dropped")
                .str("area", "voice")
                .raw("count", count)
                .log();
        }
    }
}

static ACTIVITY: Activity = Activity::new();

/// The writer's context (`context.WithCancel` in newVoiceActivityWriter):
/// the stop cancels it once its budget is spent.
static ACTIVITY_CANCEL: std::sync::LazyLock<tokio::sync::watch::Sender<bool>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(false).0);

/// voiceActivityBudget.
const ACTIVITY_BUDGET: Duration = Duration::from_secs(5);

fn enqueue_activity(user: &str, channel: &str) {
    let _ = ACTIVITY.enqueue((user.to_string(), channel.to_string()));
}

/// voiceActivityWriter.stop: admission closes and the queued updates are
/// written within one budget of five seconds; past it the writer's context
/// is cancelled, so the write in flight fails (and logs, as Go's does) and
/// the rest is discarded. Returns when the worker is gone. A statement the
/// cancel cuts off is cancelled on the server and its connection closed in
/// the background (`pgcancel`), as pgx's asyncClose does, so the stop does
/// not wait for that either.
pub async fn stop_activity_writer() {
    ACTIVITY.close();
    let worker = ACTIVITY
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(mut worker) = worker else { return };
    if tokio::time::timeout(ACTIVITY_BUDGET, &mut worker)
        .await
        .is_err()
    {
        ACTIVITY_CANCEL.send_replace(true);
        let _ = worker.await;
    }
    ACTIVITY_CANCEL.send_replace(true);
}

/// The three statements of one activity write.
enum Stmt<'a> {
    User(&'a str),
    Channel(&'a str),
    Server(&'a str),
}

/// What a statement returned: the channel's server for the lookup.
enum Done {
    Exec,
    Channel(Option<String>),
}

async fn run_stmt(conn: &mut sqlx::PgConnection, stmt: &Stmt<'_>) -> Result<Done, sqlx::Error> {
    match stmt {
        Stmt::User(user) => {
            sqlx::query("UPDATE users SET last_voice_activity = CURRENT_TIMESTAMP WHERE id = $1")
                .bind(*user)
                .execute(&mut *conn)
                .await?;
            Ok(Done::Exec)
        }
        Stmt::Channel(channel) => {
            let row: Option<(String, String, String)> =
                sqlx::query_as("SELECT server_id, type, name FROM channels WHERE id = $1")
                    .bind(*channel)
                    .fetch_optional(&mut *conn)
                    .await?;
            Ok(Done::Channel(row.map(|(server, _, _)| server)))
        }
        Stmt::Server(server) => {
            sqlx::query("UPDATE servers SET last_voice_activity = CURRENT_TIMESTAMP WHERE id = $1")
                .bind(*server)
                .execute(&mut *conn)
                .await?;
            Ok(Done::Exec)
        }
    }
}

/// One repository call under the write's context (workCtx: the writer's
/// context with a five second deadline). database/sql refuses a context
/// that has already ended, and gives up taking a connection when it ends,
/// with the context's own text. One that ends once the statement is on its
/// way makes pgx cancel it on the server and drop the connection in the
/// background (asyncClose), and the caller has "context canceled" or
/// "timeout: context deadline exceeded" at once. `pgcancel::Session` does
/// both; the `SELECT pg_backend_pid()` it sends first counts as part of the
/// statement.
async fn under(
    pool: &sqlx::PgPool,
    cancel: &mut crate::shutdown::Cancel,
    deadline: tokio::time::Instant,
    stmt: Stmt<'_>,
) -> Result<Done, String> {
    use crate::export::pgcancel;
    let mut session = pgcancel::Session::new(pool);
    let out = tokio::select! {
        biased;
        ended = pgcancel::ended(cancel, Some(deadline)) => Err(ended),
        done = async {
            let conn = session.conn().await?;
            run_stmt(conn, &stmt).await
        } => Ok(done),
    };
    match out {
        Ok(done) => {
            session.finish();
            done.map_err(|e| crate::logx::db_err_text(&e))
        }
        Err(ended) => {
            let text = ended.text(session.holds());
            session.abort();
            Err(text)
        }
    }
}

/// voiceActivityWrite: the user's timestamp, the channel's server, the
/// server's timestamp; each failure is logged with the repository's text,
/// and a context that has ended stops the rest.
async fn activity_write(
    pool: &sqlx::PgPool,
    user: &str,
    channel: &str,
    mut cancel: crate::shutdown::Cancel,
) {
    let deadline = tokio::time::Instant::now() + ACTIVITY_BUDGET;
    let ended =
        |c: &crate::shutdown::Cancel| c.is_cancelled() || tokio::time::Instant::now() >= deadline;
    if let Err(e) = under(pool, &mut cancel, deadline, Stmt::User(user)).await {
        let err = format!(
            "failed to update user voice activity: {e}",
            e = err_text(&e)
        );
        crate::logx::Rec::error("server", "failed to update user voice activity")
            .str("area", "voice")
            .str("user_id", user)
            .err("err", &err)
            .log();
    }
    if ended(&cancel) {
        return;
    }
    let server = match under(pool, &mut cancel, deadline, Stmt::Channel(channel)).await {
        Ok(Done::Channel(Some(server))) => server,
        other => {
            // GetByID: pkg.ErrNotFound as it is, anything else wrapped.
            let err = match other {
                Err(e) => format!("failed to get channel by id: {e}", e = err_text(&e)),
                Ok(_) => "not found".to_string(),
            };
            crate::logx::Rec::error("server", "channel lookup for activity tracking failed")
                .str("area", "voice")
                .str("channel_id", channel)
                .err("err", &err)
                .log();
            return;
        }
    };
    if ended(&cancel) {
        return;
    }
    if let Err(e) = under(pool, &mut cancel, deadline, Stmt::Server(&server)).await {
        let err = format!(
            "failed to update last voice activity: {e}",
            e = err_text(&e)
        );
        crate::logx::Rec::error("server", "failed to update server voice activity")
            .str("area", "voice")
            .str("server_id", &server)
            .err("err", &err)
            .log();
    }
}

/// newVoiceActivityWriter: a queue of 256, each write within 5 s, the
/// dropped count reported every minute and when the worker ends.
pub fn start_activity_writer(v: Arc<Voice>) {
    let (tx, mut rx) = mpsc::channel::<Update>(256);
    {
        let mut admission = ACTIVITY.admission();
        if admission.started || admission.stopped {
            return;
        }
        admission.started = true;
        admission.queue = Some(tx);
    }
    let worker = tokio::spawn(async move {
        let mut cancel = crate::shutdown::Cancel::new(ACTIVITY_CANCEL.subscribe());
        let mut report = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(60),
            Duration::from_secs(60),
        );
        loop {
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    ACTIVITY.add_dropped(rx.len());
                    break;
                }
                _ = report.tick() => {
                    ACTIVITY.report_dropped();
                    continue;
                }
                next = rx.recv() => next,
            };
            // None: the stop closed the queue and it is empty.
            let Some((user, channel)) = next else { break };
            if cancel.is_cancelled() {
                ACTIVITY.add_dropped(rx.len().saturating_add(1));
                break;
            }
            activity_write(&v.pool, &user, &channel, cancel.clone()).await;
        }
        ACTIVITY.report_dropped();
    });
    *ACTIVITY.worker.lock().unwrap_or_else(|e| e.into_inner()) = Some(worker);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    /// Go's enqueue and stop share w.mu (voice_activity_writer.go:71-84,
    /// 95-100): an update either gets into the queue before it closes or is
    /// refused silently because the writer stopped; it never fails on a
    /// queue the stop just closed, which would count it as dropped. Many
    /// senders race one stop, and the receiver closes right after the stop
    /// (the worker's end once its context is cancelled), so a send that
    /// slipped past the stop would fail and count. Every update reported as
    /// queued must be in the queue.
    #[test]
    fn an_enqueue_racing_the_stop_is_never_counted_as_dropped() {
        for _ in 0..200 {
            let activity = Arc::new(Activity::new());
            let (tx, mut rx) = mpsc::channel::<Update>(10_000);
            {
                let mut admission = activity.admission();
                admission.started = true;
                admission.queue = Some(tx);
            }
            let go = Arc::new(std::sync::Barrier::new(5));
            let senders: Vec<_> = (0..4)
                .map(|_| {
                    let (activity, go) = (activity.clone(), go.clone());
                    std::thread::spawn(move || {
                        go.wait();
                        let mut queued = 0usize;
                        for _ in 0..200 {
                            if activity.enqueue(("u".into(), "c".into())) {
                                queued += 1;
                            }
                            std::thread::yield_now();
                        }
                        queued
                    })
                })
                .collect();
            go.wait();
            std::thread::sleep(Duration::from_micros(200));
            activity.close();
            rx.close();
            let queued: usize = senders.into_iter().map(|s| s.join().unwrap()).sum();
            let mut drained = 0usize;
            while rx.try_recv().is_ok() {
                drained += 1;
            }
            assert_eq!(activity.dropped.load(Ordering::SeqCst), 0);
            assert_eq!(drained, queued);
        }
    }

    /// A full queue drops (and counts) the update; a stopped writer
    /// refuses without counting.
    #[test]
    fn a_full_queue_counts_and_a_stopped_writer_does_not() {
        let activity = Activity::new();
        let (tx, _rx) = mpsc::channel::<Update>(1);
        activity.admission().queue = Some(tx);
        activity.enqueue(("a".into(), "c".into()));
        activity.enqueue(("b".into(), "c".into()));
        assert_eq!(activity.dropped.load(Ordering::SeqCst), 1);
        activity.close();
        activity.enqueue(("c".into(), "c".into()));
        assert_eq!(activity.dropped.load(Ordering::SeqCst), 1);
    }
}
