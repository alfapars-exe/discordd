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
    let Ok(p) = super::repo::channel_perms(&v.pool, actor, &state.channel_id).await else {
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
/// tells the worker to finish what is queued and end.
struct ActivityControl {
    stopped: std::sync::atomic::AtomicBool,
    drain: tokio::sync::Notify,
    worker: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

static ACTIVITY_CONTROL: ActivityControl = ActivityControl {
    stopped: std::sync::atomic::AtomicBool::new(false),
    drain: tokio::sync::Notify::const_new(),
    worker: std::sync::Mutex::new(None),
};

/// voiceActivityBudget.
const ACTIVITY_BUDGET: Duration = Duration::from_secs(5);

fn enqueue_activity(user: &str, channel: &str) {
    if ACTIVITY_CONTROL
        .stopped
        .load(std::sync::atomic::Ordering::SeqCst)
    {
        return;
    }
    if let Some(tx) = ACTIVITY.get() {
        let _ = tx.try_send((user.to_string(), channel.to_string()));
    }
}

/// voiceActivityWriter.stop: admission closes and the queued updates are
/// written within one budget of five seconds; past it the write in flight
/// is cancelled and the rest is discarded. Returns when the worker is gone.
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
        worker.abort();
        let _ = worker.await;
    }
}

/// newVoiceActivityWriter: queue of 256, each write within 5 s.
pub fn start_activity_writer(v: Arc<Voice>) {
    let (tx, mut rx) = mpsc::channel::<(String, String)>(256);
    if ACTIVITY.set(tx).is_err() {
        return;
    }
    let worker = tokio::spawn(async move {
        loop {
            // Queued updates first; once told to drain, the queue is closed
            // and what it still holds is written before the loop ends.
            let next = tokio::select! {
                biased;
                next = rx.recv() => next,
                _ = ACTIVITY_CONTROL.drain.notified() => {
                    rx.close();
                    continue;
                }
            };
            let Some((user, channel)) = next else { break };
            let pool = v.pool.clone();
            let _ = tokio::time::timeout(Duration::from_secs(5), async move {
                if let Err(e) =
                    sqlx::query("UPDATE users SET last_voice_activity = CURRENT_TIMESTAMP WHERE id = $1")
                        .bind(&user)
                        .execute(&pool)
                        .await
                {
                    eprintln!("ERROR ws.hub failed to update user voice activity area=voice user_id={user} err={e}");
                    crate::logx::Rec::error("server", "failed to update user voice activity")
                        .str("area", "voice")
                        .str("user_id", &user)
                        .err("err", &crate::logx::db_err_text(&e))
                        .forward();
                }
                let server = match super::repo::channel(&pool, &channel).await {
                    Ok(Some((server, _, _))) => server,
                    other => {
                        let err = match &other {
                            Err(e) => crate::logx::db_err_text(e),
                            _ => "not found".to_string(),
                        };
                        eprintln!(
                            "ERROR ws.hub channel lookup for activity tracking failed area=voice channel_id={channel} err={:?}",
                            other.err().map(|e| e.to_string()).unwrap_or_else(|| "not found".into())
                        );
                        crate::logx::Rec::error("server", "channel lookup for activity tracking failed")
                            .str("area", "voice")
                            .str("channel_id", &channel)
                            .err("err", &err)
                            .forward();
                        return;
                    }
                };
                if let Err(e) = sqlx::query(
                    "UPDATE servers SET last_voice_activity = CURRENT_TIMESTAMP WHERE id = $1",
                )
                .bind(&server)
                .execute(&pool)
                .await
                {
                    eprintln!("ERROR ws.hub failed to update server voice activity area=voice server_id={server} err={e}");
                    crate::logx::Rec::error("server", "failed to update server voice activity")
                        .str("area", "voice")
                        .str("server_id", &server)
                        .err("err", &crate::logx::db_err_text(&e))
                        .forward();
                }
            })
            .await;
        }
    });
    *ACTIVITY_CONTROL
        .worker
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(worker);
}
