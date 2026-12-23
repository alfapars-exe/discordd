//! The WebSocket voice ops (ws/client_voice.go), their callbacks
//! (voice_callback_wiring.go), the moderation pre-check
//! (voice_authorizer.go) and the voice activity writer
//! (voice_activity_writer.go).

use super::Voice;
use super::state::{DEAFEN_MEMBERS, MOVE_MEMBERS, MUTE_MEMBERS};
use crate::gojson::Field;
use crate::servers::perm;
use std::sync::{Arc, OnceLock};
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
    let Ok(p) = super::state::bounded_perms(&v.pool, actor, &state.channel_id).await else {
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

static ACTIVITY: OnceLock<mpsc::Sender<(String, String)>> = OnceLock::new();

/// voiceActivityWriter's lifecycle: `stopped` closes admission, `drain`
/// tells the worker to finish what is queued and end, `dropped` counts the
/// updates that were never written.
struct ActivityControl {
    stopped: std::sync::atomic::AtomicBool,
    drain: tokio::sync::Notify,
    dropped: std::sync::atomic::AtomicU64,
    worker: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

static ACTIVITY_CONTROL: ActivityControl = ActivityControl {
    stopped: std::sync::atomic::AtomicBool::new(false),
    drain: tokio::sync::Notify::const_new(),
    dropped: std::sync::atomic::AtomicU64::new(0),
    worker: std::sync::Mutex::new(None),
};

/// The writer's context (`context.WithCancel` in newVoiceActivityWriter):
/// the stop cancels it once its budget is spent.
static ACTIVITY_CANCEL: std::sync::LazyLock<tokio::sync::watch::Sender<bool>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(false).0);

/// voiceActivityBudget.
const ACTIVITY_BUDGET: Duration = Duration::from_secs(5);

fn enqueue_activity(user: &str, channel: &str) {
    if ACTIVITY_CONTROL
        .stopped
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    if let Some(tx) = ACTIVITY.get()
        && tx
            .try_send((user.to_string(), channel.to_string()))
            .is_err()
    {
        add_dropped(1);
    }
}

fn add_dropped(n: usize) {
    let n = u64::try_from(n).unwrap_or(u64::MAX);
    let _ = ACTIVITY_CONTROL.dropped.try_update(
        std::sync::atomic::Ordering::SeqCst,
        std::sync::atomic::Ordering::SeqCst,
        |c| Some(c.saturating_add(n)),
    );
}

/// reportDropped: the count since the last report, if any.
fn report_dropped() {
    let count = ACTIVITY_CONTROL
        .dropped
        .swap(0, std::sync::atomic::Ordering::SeqCst);
    if count > 0 {
        crate::logx::Rec::warn("server", "voice activity updates dropped")
            .str("area", "voice")
            .raw("count", count)
            .log();
    }
}

/// voiceActivityWriter.stop: admission closes and the queued updates are
/// written within one budget of five seconds; past it the writer's context
/// is cancelled, so the write in flight fails (and logs, as Go's does) and
/// the rest is discarded. Returns when the worker is gone.
pub async fn stop_activity_writer() {
    let control = &ACTIVITY_CONTROL;
    control
        .stopped
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let worker = control
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(mut worker) = worker else { return };
    control.drain.notify_one();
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
/// with the context's own text. One that ends during the statement makes
/// pgx send PostgreSQL a cancel request for it and drop the connection;
/// the error reads "context canceled" or "timeout: context deadline
/// exceeded". Here the cancel request is pg_cancel_backend on another
/// connection, and the connection is closed rather than reused.
async fn under(
    pool: &sqlx::PgPool,
    cancel: &mut crate::shutdown::Cancel,
    deadline: tokio::time::Instant,
    stmt: Stmt<'_>,
) -> Result<Done, String> {
    const CANCELED: &str = "context canceled";
    const EXPIRED: &str = "context deadline exceeded";
    if cancel.is_cancelled() {
        return Err(CANCELED.to_string());
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(EXPIRED.to_string());
    }
    let acquired = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(CANCELED.to_string()),
        _ = tokio::time::sleep_until(deadline) => return Err(EXPIRED.to_string()),
        acquired = pool.acquire() => acquired,
    };
    let mut conn = acquired.map_err(|e| crate::logx::db_err_text(&e))?;
    let pid = tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        _ = tokio::time::sleep_until(deadline) => None,
        pid = sqlx::query_scalar::<_, i32>("SELECT pg_backend_pid()").fetch_one(&mut *conn) => {
            Some(pid.map_err(|e| crate::logx::db_err_text(&e))?)
        }
    };
    let failed = match pid {
        None => {
            // Not yet in the statement: the context's own text.
            conn.close_on_drop();
            return Err(if cancel.is_cancelled() {
                CANCELED
            } else {
                EXPIRED
            }
            .to_string());
        }
        Some(pid) => {
            let failed = tokio::select! {
                biased;
                _ = cancel.cancelled() => CANCELED.to_string(),
                _ = tokio::time::sleep_until(deadline) => format!("timeout: {EXPIRED}"),
                done = run_stmt(&mut conn, &stmt) => {
                    return done.map_err(|e| crate::logx::db_err_text(&e));
                }
            };
            let _ = sqlx::query("SELECT pg_cancel_backend($1)")
                .bind(pid)
                .execute(pool)
                .await;
            failed
        }
    };
    conn.close_on_drop();
    drop(conn);
    Err(failed)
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
        let err = format!("failed to update user voice activity: {e}");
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
                Err(e) => format!("failed to get channel by id: {e}"),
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
        let err = format!("failed to update last voice activity: {e}");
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
    let (tx, mut rx) = mpsc::channel::<(String, String)>(256);
    if ACTIVITY.set(tx).is_err() {
        return;
    }
    let worker = tokio::spawn(async move {
        let mut cancel = crate::shutdown::Cancel::new(ACTIVITY_CANCEL.subscribe());
        let mut report = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(60),
            Duration::from_secs(60),
        );
        loop {
            // Queued updates first; once told to drain, the queue is closed
            // and what it still holds is written before the loop ends.
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    add_dropped(rx.len());
                    break;
                }
                _ = report.tick() => {
                    report_dropped();
                    continue;
                }
                next = rx.recv() => next,
                _ = ACTIVITY_CONTROL.drain.notified() => {
                    rx.close();
                    continue;
                }
            };
            let Some((user, channel)) = next else { break };
            if cancel.is_cancelled() {
                add_dropped(rx.len().saturating_add(1));
                break;
            }
            activity_write(&v.pool, &user, &channel, cancel.clone()).await;
        }
        report_dropped();
    });
    *ACTIVITY_CONTROL
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(worker);
}
