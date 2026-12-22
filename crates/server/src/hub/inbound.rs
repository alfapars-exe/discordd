//! client_dispatch.go, rate_limit.go and client_presence.go: what a client
//! may send, and the per-connection rate limits.
//!
//! Ported ops: heartbeat, typing, dm_typing_start, presence_update and the
//! voice ops (voice_join, voice_leave, voice_state_update_request,
//! voice_admin_state_update, voice_move_user, voice_disconnect_user,
//! screen_share_watch, voice_activity; see voice/ops.rs) and the game ops
//! (game_activity_update, game_join_offer; see game/) and the P2P call ops
//! (p2p_call_initiate, p2p_call_accept, p2p_call_decline, p2p_call_end,
//! p2p_signal; client_p2p.go, see p2p/).

use super::{Client, Frame, HUB, cached_username, client_presence, pool, publish};
use crate::gojson::{self, Kind, Value};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What the connection loop does after an inbound message.
pub(super) enum After {
    Nothing,
    /// handleHeartbeat: the read deadline moves.
    RefreshDeadline,
}

/// tokenBucket.
struct Bucket {
    tokens: f64,
    capacity: f64,
    refill: Duration,
    last: Instant,
}

impl Bucket {
    fn allow(&mut self) -> bool {
        let now = Instant::now();
        let elapsed = now.saturating_duration_since(self.last);
        if !elapsed.is_zero() {
            self.tokens = (self.tokens + elapsed.as_secs_f64() / self.refill.as_secs_f64())
                .min(self.capacity);
            self.last = now;
        }
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

/// defaultEventLimits / fallbackLimit: (burst, one token per).
fn limit(op: &str) -> (u32, Duration) {
    match op {
        "typing" | "dm_typing_start" => (10, Duration::from_millis(200)),
        "presence_update" => (3, Duration::from_secs(1)),
        "game_activity_update" | "game_join_offer" => (3, Duration::from_secs(10)),
        "voice_activity" => (20, Duration::from_millis(100)),
        _ => (30, Duration::from_millis(50)),
    }
}

/// clientRateLimiter: one bucket per op, made on first use.
#[derive(Default)]
pub(super) struct RateLimiter {
    buckets: HashMap<String, Bucket>,
}

impl RateLimiter {
    fn allow(&mut self, op: &str) -> bool {
        let bucket = self.buckets.entry(op.to_string()).or_insert_with(|| {
            let (burst, refill) = limit(op);
            Bucket {
                tokens: f64::from(burst),
                capacity: f64::from(burst),
                refill,
                last: Instant::now(),
            }
        });
        bucket.allow()
    }
}

/// eventHandlers' keys.
const KNOWN_OPS: [&str; 19] = [
    "heartbeat",
    "typing",
    "presence_update",
    "game_activity_update",
    "game_join_offer",
    "voice_join",
    "voice_leave",
    "voice_state_update_request",
    "voice_admin_state_update",
    "voice_move_user",
    "voice_disconnect_user",
    "screen_share_watch",
    "voice_activity",
    "dm_typing_start",
    "p2p_call_initiate",
    "p2p_call_accept",
    "p2p_call_decline",
    "p2p_call_end",
    "p2p_signal",
];

/// encoding/json's maxNestingDepth: a document that opens more containers
/// than this is refused ("exceeded max depth").
const MAX_NESTING: usize = 10_000;

/// The nesting a frame may have and still be handled on the connection
/// task's own stack. gojson's parser, and every walk over the values it
/// builds, recurses once per level (about 350 bytes a level in the parser,
/// measured): the 10,000 levels Go accepts overflow a 2 MiB worker stack,
/// which ends the process. No client sends more than a few levels.
const INLINE_NESTING: usize = 128;

/// The stack a deeper frame is handled on: MAX_NESTING levels several
/// times over. Unoptimised code (`cargo test` in debug, as CI runs it)
/// spends several times more stack per level, so it gets more; the size
/// is only reserved, and pages are used as the recursion reaches them.
const DEEP_STACK: usize = if cfg!(debug_assertions) {
    256 << 20
} else {
    32 << 20
};

/// How many containers `raw` has open at its deepest point, as the scanner
/// counts them: brackets outside strings. One pass, no allocation.
fn nesting(raw: &[u8]) -> usize {
    let (mut depth, mut deepest, mut i) = (0usize, 0usize, 0usize);
    while i < raw.len() {
        match raw[i] {
            b'"' => {
                i += 1;
                while i < raw.len() && raw[i] != b'"' {
                    i += if raw[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
        i += 1;
    }
    deepest
}

/// Runs `work` on a thread of its own with DEEP_STACK, inside the caller's
/// runtime, and waits for it. A panic is the caller's.
fn on_deep_stack<T: Send>(work: impl FnOnce() -> T + Send) -> std::io::Result<T> {
    let runtime = tokio::runtime::Handle::try_current().ok();
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .name("ws-deep-frame".into())
            .stack_size(DEEP_STACK)
            .spawn_scoped(scope, move || {
                let _entered = runtime.as_ref().map(tokio::runtime::Handle::enter);
                work()
            })?;
        Ok(worker
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic)))
    })
}

/// Whether float64 holds a JSON number literal (strconv.ParseFloat without
/// ErrRange: a literal that rounds to an infinity does not fit, one that
/// rounds to zero does).
fn fits_float64(literal: &[u8]) -> bool {
    std::str::from_utf8(literal)
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .is_some_and(f64::is_finite)
}

/// Whether a well-formed JSON value holds a number float64 cannot.
///
/// This runs on every inbound frame before the rate limiter, so it is one
/// pass over the bytes with no allocation and no recursion, whatever the
/// nesting: strings are skipped and each number token is tried.
fn has_out_of_range(raw: &[u8]) -> bool {
    let mut i = 0;
    while i < raw.len() {
        match raw[i] {
            b'"' => {
                i += 1;
                while i < raw.len() && raw[i] != b'"' {
                    i += if raw[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                while i < raw.len()
                    && matches!(raw[i], b'0'..=b'9' | b'+' | b'-' | b'.' | b'e' | b'E')
                {
                    i += 1;
                }
                if !fits_float64(&raw[start..i]) {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

/// The first number in `root` (document order) that float64 cannot hold,
/// with the path encoding/json reports for it: object keys and array
/// indexes joined by dots, below `d`.
///
/// Only called for a frame `has_out_of_range` refused. The walk keeps its
/// own stack (a frame may nest 10,000 deep) and the path is written once,
/// from that stack, when the number is found: the work is linear in the
/// frame.
fn out_of_range(root: &Value) -> Option<(String, String)> {
    // Each open container with the index of its next child.
    let mut open: Vec<(&Value, usize)> = Vec::new();
    let mut current = root;
    loop {
        match current {
            Value::Num(n) if !fits_float64(n.as_bytes()) => {
                let mut path = String::from("d");
                for (container, next) in &open {
                    path.push('.');
                    match container {
                        Value::Object(members) => path.push_str(&members[next - 1].0),
                        _ => path.push_str(&(next - 1).to_string()),
                    }
                }
                return Some((n.clone(), path));
            }
            Value::Array(_) | Value::Object(_) => open.push((current, 0)),
            _ => {}
        }
        // The next value in document order: the next child of the innermost
        // container that has one.
        loop {
            let (container, next) = open.last_mut()?;
            let container: &Value = container;
            let child = match container {
                Value::Array(items) => items.get(*next),
                Value::Object(members) => members.get(*next).map(|(_, v)| v),
                _ => None,
            };
            match child {
                Some(child) => {
                    *next += 1;
                    current = child;
                    break;
                }
                None => {
                    open.pop();
                }
            }
        }
    }
}

/// UnmarshalTypeError's text for a number that does not fit the float64
/// `d` decodes numbers into (ws.Event.Data is an `any`). A path that ends
/// in an array index is not called a struct field.
fn range_error(literal: &str, path: &str) -> String {
    let last = path.rsplit('.').next().unwrap_or(path);
    let what = if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
        ""
    } else {
        "Go struct field "
    };
    format!("json: cannot unmarshal number {literal} into {what}Event.{path} of type float64")
}

/// json.Unmarshal into ws.Event: the op and the raw `d`, or None when the
/// message does not decode (Go logs it and reads on).
#[cfg(test)]
fn decode_event(raw: &[u8]) -> Option<(String, Option<String>)> {
    decode_event_or(raw).ok()
}

/// decode_event with the refusal: Some(text) is encoding/json's own error
/// where it is reproduced, None leaves the text to `decode_error`.
fn decode_event_or(raw: &[u8]) -> Result<(String, Option<String>), Option<String>> {
    let members = match gojson::parse_document(raw).ok_or(None)? {
        Value::Object(members) => members,
        // json.Unmarshal of null leaves the zero Event.
        Value::Null => return Ok((String::new(), None)),
        _ => return Err(None),
    };
    const FIELDS: [&str; 9] = [
        "dm_sequence",
        "event_id",
        "channel_sequence",
        "op",
        "d",
        "seq",
        "server_id",
        "voice_epoch",
        "voice_revision",
    ];
    let spans = gojson::object_spans(raw).ok_or(None)?;
    let mut op = String::new();
    let mut data = None;
    for ((key, value), (_, range)) in members.iter().zip(spans.iter()) {
        let Some(i) = gojson::field_index(&FIELDS, key) else {
            continue;
        };
        let ok = match (FIELDS[i], value) {
            (_, Value::Null) => {
                if FIELDS[i] == "d" {
                    data = None;
                }
                true
            }
            ("op", Value::Str(s)) => {
                op = s.clone();
                true
            }
            ("event_id" | "server_id" | "voice_epoch", Value::Str(_)) => true,
            ("channel_sequence" | "seq", Value::Num(n)) => gojson::go_int(n).is_some(),
            ("voice_revision", Value::Num(n)) => n.parse::<u64>().is_ok(),
            ("dm_sequence", Value::Str(s)) => gojson::go_int(s).is_some(),
            ("d", _) => {
                // `d` becomes maps, slices, strings and float64 numbers: a
                // number outside float64 fails the whole message.
                let span = &raw[range.clone()];
                if has_out_of_range(span)
                    && let Some((literal, path)) = out_of_range(value)
                {
                    return Err(Some(range_error(&literal, &path)));
                }
                data = Some(String::from_utf8_lossy(span).into_owned());
                true
            }
            _ => false,
        };
        if !ok {
            return Err(None);
        }
    }
    Ok((op, data))
}

/// The error json.Unmarshal gives for a message decode_event refuses, when
/// the document is not an object; other refusals (syntax, field types) get
/// a generic text, not encoding/json's.
fn decode_error(raw: &[u8]) -> String {
    let kind = match gojson::parse_document(raw) {
        Some(Value::Str(_)) => "string",
        Some(Value::Num(_)) => "number",
        Some(Value::Array(_)) => "array",
        Some(Value::Bool(_)) => "bool",
        _ => return "invalid message".into(),
    };
    format!("json: cannot unmarshal {kind} into Go value of type ws.Event")
}

/// json.Unmarshal(json.Marshal(event.Data), &T) for a flat struct of
/// strings and bools: the fields, or None on any error.
fn decode_data(data: &Option<String>, spec: &[(&str, Kind)]) -> Option<Vec<gojson::Field>> {
    let raw = data.as_deref().unwrap_or("null");
    let (fields, result) = gojson::decode(raw.as_bytes(), spec);
    result.ok().map(|_| fields)
}

/// json.Unmarshal's refusal of the message, logged as Client.ReadPump logs
/// it; the connection reads on.
fn invalid_message(client: &Client, text: &str) {
    crate::logx::warn(
        "ws.dispatch",
        "invalid message from client",
        &[("user_id", &client.user_id), ("err", text)],
    );
}

/// One inbound message: ReadPump's json.Unmarshal and Client.handleEvent.
///
/// A message nested deeper than encoding/json allows is refused before
/// anything parses it. One nested deeper than any client sends, but within
/// that limit, is handled like any other, on a stack that has the room.
pub(super) fn handle(client: &Arc<Client>, limiter: &mut RateLimiter, raw: &[u8]) -> After {
    let depth = nesting(raw);
    if depth > MAX_NESTING {
        invalid_message(client, "exceeded max depth");
        return After::Nothing;
    }
    if depth <= INLINE_NESTING {
        return handle_event(client, limiter, raw);
    }
    match on_deep_stack(|| handle_event(client, limiter, raw)) {
        Ok(after) => after,
        Err(e) => {
            // No thread to be had: the message cannot be read safely and is
            // dropped. Go has no such case; the record is this server's own.
            crate::logx::warn(
                "ws.dispatch",
                "deeply nested message dropped",
                &[("user_id", &client.user_id), ("err", &e.to_string())],
            );
            After::Nothing
        }
    }
}

fn handle_event(client: &Arc<Client>, limiter: &mut RateLimiter, raw: &[u8]) -> After {
    let (op, data) = match decode_event_or(raw) {
        Ok(event) => event,
        Err(text) => {
            let text = text.unwrap_or_else(|| decode_error(raw));
            invalid_message(client, &text);
            return After::Nothing;
        }
    };
    if client.is_bot && op != "heartbeat" {
        crate::logx::warn(
            "ws.dispatch",
            "bot inbound op rejected",
            &[("user_id", &client.user_id), ("op", &op)],
        );
        return After::Nothing;
    }
    if !limiter.allow(&op) {
        crate::ops::runtime_stats::count_ws_rate_limit_drop();
        crate::logx::warn(
            "ws.dispatch",
            "rate limit exceeded, event dropped",
            &[("user_id", &client.user_id), ("op", &op)],
        );
        return After::Nothing;
    }
    if !KNOWN_OPS.contains(&op.as_str()) {
        crate::logx::warn(
            "ws.dispatch",
            "unknown op from client",
            &[("user_id", &client.user_id), ("op", &op)],
        );
        return After::Nothing;
    }
    crate::ops::runtime_stats::count_ws_dispatch();
    match op.as_str() {
        "heartbeat" => {
            client.send_event(
                Frame {
                    op: "heartbeat_ack",
                    ..Frame::default()
                }
                .to_json(),
            );
            return After::RefreshDeadline;
        }
        "presence_update" => presence_update(client, &data),
        "typing" => typing(client, &data),
        "dm_typing_start" => dm_typing(client, &data),
        "voice_join"
        | "voice_leave"
        | "voice_activity"
        | "voice_state_update_request"
        | "voice_admin_state_update"
        | "voice_move_user"
        | "voice_disconnect_user"
        | "screen_share_watch" => voice_op(client, &op, &data),
        "game_activity_update" => game_activity_update(client, &data),
        "game_join_offer" => game_join_offer(client, data),
        "p2p_call_initiate" | "p2p_call_accept" | "p2p_call_decline" | "p2p_call_end"
        | "p2p_signal" => p2p_op(client, &op, &data),
        _ => {}
    }
    After::Nothing
}

/// How a callback of the ordered dispatch ended.
#[derive(Debug, PartialEq, Eq)]
enum Outcome {
    Ran,
    /// Still queued when Hub.Shutdown stopped the dispatcher.
    Discarded,
    /// recover() in presenceCallbackDispatcher.worker.
    Panicked,
}

/// One callback as presenceCallbackDispatcher runs it
/// (hub_presence_callbacks.go): `stopping` is asked when its turn comes, and
/// a panic ends the callback, not the user's queue.
async fn run_owned(job: super::Job, stopping: impl FnOnce() -> bool) -> Outcome {
    use futures_util::FutureExt;
    if stopping() {
        return Outcome::Discarded;
    }
    match std::panic::AssertUnwindSafe(job).catch_unwind().await {
        Ok(()) => Outcome::Ran,
        Err(_) => Outcome::Panicked,
    }
}

/// hubLogger.Error("presence callback panic recovered", "user_id", …,
/// "callback", …): the record's message and attributes.
fn callback_panic<'a>(
    user: &'a str,
    name: &'a str,
) -> (&'static str, [(&'static str, &'a str); 2]) {
    (
        "presence callback panic recovered",
        [("user_id", user), ("callback", name)],
    )
}

/// Client.dispatchOwnedCallback (client_callbacks.go): `job` takes its place
/// in the user's ordered callbacks under the name Go gives it, unless the
/// hub is shutting down.
///
/// The check and the place in the queue are one step under the hub lock,
/// which `hub::shutdown` takes to set the flag (Go reserves the ticket under
/// Hub.mu): no callback is admitted after shutdown began. One admitted
/// before it and still waiting for its turn is discarded, as
/// presenceCallbackDispatcher.shutdown drops its pending tickets.
fn dispatch_owned_callback(user: &str, name: &'static str, job: super::Job) {
    let st = super::lock();
    if st.shutting_down {
        return;
    }
    let owner = user.to_string();
    HUB.serial.submit(user, async move {
        if run_owned(job, || super::lock().shutting_down).await == Outcome::Panicked {
            let (message, attrs) = callback_panic(&owner, name);
            crate::logx::error("ws.hub", message, &attrs);
        }
    });
    drop(st);
}

/// The handleP2P* handlers (client_p2p.go): decode, refuse what they
/// refuse, then the callback in the user's ordered dispatch. A payload that
/// does not decode is dropped without a record; one that decodes but lacks
/// a required field, or a signal that fails Validate, is dropped with a
/// warning.
fn p2p_op(client: &Client, op: &str, data: &Option<String>) {
    use crate::p2p::signal;
    // Every handler reads json.Marshal(event.Data).
    let Some(normalized) = signal::normalize(data.as_deref()) else {
        return;
    };
    let user = client.user_id.clone();
    let refuse = |message: &str| {
        crate::logx::warn("ws.dispatch", message, &[("user_id", &client.user_id)]);
    };
    let (name, job): (&'static str, super::Job) = match op {
        "p2p_call_initiate" => {
            let Some((receiver, call_type)) = signal::decode_initiate(&normalized) else {
                return;
            };
            if receiver.is_empty() || call_type.is_empty() {
                return refuse("p2p_call_initiate missing fields");
            }
            (
                "ws.p2p_call_initiate",
                Box::pin(crate::p2p::initiate(user.clone(), receiver, call_type)),
            )
        }
        "p2p_call_accept" | "p2p_call_decline" => {
            let Some(call_id) = signal::decode_call_id(&normalized) else {
                return;
            };
            if call_id.is_empty() {
                return refuse(if op == "p2p_call_accept" {
                    "p2p_call_accept missing call_id"
                } else {
                    "p2p_call_decline missing call_id"
                });
            }
            if op == "p2p_call_accept" {
                (
                    "ws.p2p_call_accept",
                    Box::pin(crate::p2p::accept(user.clone(), call_id)),
                )
            } else {
                (
                    "ws.p2p_call_decline",
                    Box::pin(crate::p2p::decline(user.clone(), call_id)),
                )
            }
        }
        "p2p_call_end" => {
            let Some(call_id) = signal::decode_end(&normalized) else {
                return;
            };
            (
                "ws.p2p_call_end",
                Box::pin(crate::p2p::end(user.clone(), call_id)),
            )
        }
        _ => {
            let Some(s) = signal::decode(&normalized) else {
                return;
            };
            if !s.valid() {
                return refuse("p2p_signal invalid payload");
            }
            (
                "ws.p2p_signal",
                Box::pin(crate::p2p::relay(user.clone(), s)),
            )
        }
    };
    dispatch_owned_callback(&user, name, job);
}

/// The handleVoice* handlers: decode, then the callback in the user's
/// ordered dispatch.
fn voice_op(client: &Client, op: &str, data: &Option<String>) {
    use crate::voice::ops::Op;
    let spec: &[(&str, Kind)] = match op {
        "voice_join" => &[
            ("channel_id", Kind::Str),
            ("is_muted", Kind::Bool),
            ("is_deafened", Kind::Bool),
        ],
        "voice_state_update_request" => &[
            ("is_muted", Kind::OptBool),
            ("is_deafened", Kind::OptBool),
            ("is_streaming", Kind::OptBool),
        ],
        "voice_admin_state_update" => &[
            ("target_user_id", Kind::Str),
            ("is_server_muted", Kind::OptBool),
            ("is_server_deafened", Kind::OptBool),
        ],
        "voice_move_user" => &[
            ("target_user_id", Kind::Str),
            ("target_channel_id", Kind::Str),
        ],
        "voice_disconnect_user" => &[("target_user_id", Kind::Str)],
        "screen_share_watch" => &[("streamer_user_id", Kind::Str), ("watching", Kind::Bool)],
        _ => &[],
    };
    let user = client.user_id.clone();
    let parsed = match op {
        "voice_leave" => Some(Op::Leave),
        "voice_activity" => Some(Op::Activity),
        _ => {
            let Some(f) = decode_data(data, spec) else {
                return;
            };
            Op::from_fields(op, &user, &f)
        }
    };
    let Some(parsed) = parsed else { return };
    let info = super::cached_user_info(&user);
    HUB.serial
        .submit(&user.clone(), crate::voice::ops::run(user, info, parsed));
}

/// handleGameActivityUpdate + QueueGameActivityUpdate: a valid payload
/// takes the connection's next activity sequence and goes to the game
/// service in the user's ordered callbacks.
fn game_activity_update(client: &Client, data: &Option<String>) {
    let Some(game) = crate::game::wire::remarshal(data.as_deref())
        .and_then(|raw| crate::game::wire::decode_update(&raw))
    else {
        return;
    };
    let seq = client
        .activity_seq
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        + 1;
    let user = client.user_id.clone();
    if !super::game_connection_has(&user, client.id) {
        return;
    }
    HUB.serial.submit(
        &user.clone(),
        crate::game::hub_update(user, client.id, seq, game),
    );
}

/// handleGameJoinOffer: the offer goes to the game join service in the
/// user's ordered callbacks; its state answers this connection only.
///
/// Go decodes `d` inside the callback (gameJoinOfferCallback). That decode
/// walks the whole client-supplied value, so here it runs now, on the thread
/// that read the frame (the deep-frame thread for a deeply nested one), and
/// only the decoded input goes into the queue: the callback runs on a tokio
/// worker, whose 2 MiB stack a `d` nested thousands of levels deep would
/// overflow. The decode is pure; one that fails gives no answer, as in Go,
/// whose callback then returns nil.
fn game_join_offer(client: &Arc<Client>, data: Option<String>) {
    let user = client.user_id.clone();
    if !super::game_connection_has(&user, client.id) {
        return;
    }
    let Some(input) = crate::game::decode_offer_data(data.as_deref()) else {
        return;
    };
    let c = client.clone();
    HUB.serial.submit(&user.clone(), async move {
        if !super::game_connection_has(&c.user_id, c.id) {
            return;
        }
        if let Some(state) = crate::game::hub_offer(user, c.id, input).await {
            c.send_event(
                Frame {
                    op: "game_join_offer_state",
                    data: &state,
                    ..Frame::default()
                }
                .to_json(),
            );
        }
    });
}

/// handlePresenceUpdate.
fn presence_update(client: &Client, data: &Option<String>) {
    let Some(f) = decode_data(
        data,
        &[
            ("user_id", Kind::Str),
            ("status", Kind::Str),
            ("is_auto", Kind::Bool),
        ],
    ) else {
        return;
    };
    let status = f[1].string();
    if !matches!(status.as_str(), "online" | "idle" | "dnd" | "offline") {
        crate::logx::warn(
            "ws.dispatch",
            "invalid presence status from client",
            &[("user_id", &client.user_id), ("status", &status)],
        );
        return;
    }
    client_presence(client, &status, f[2].boolean());
}

/// handleTyping and channelTypingCallback: the sender must read the
/// channel; the recipients are the server's other online readers.
fn typing(client: &Client, data: &Option<String>) {
    let Some(f) = decode_data(data, &[("channel_id", Kind::Str)]) else {
        return;
    };
    let channel = f[0].string();
    if channel.is_empty() {
        return;
    }
    let Some(pool) = pool() else { return };
    let sender = client.user_id.clone();
    let username = cached_username(&sender);
    HUB.serial.submit(&sender.clone(), async move {
        let run = async {
            let mut conn = pool.acquire().await.ok()?;
            let ch = crate::servers::repo::channel_by_id(&mut conn, &channel)
                .await
                .ok()??;
            let online = publish::online_user_ids_for_server(&ch.server_id);
            let perms: HashMap<String, i64> =
                match crate::permcache::channel_bulk(&mut conn, &channel, &online)
                    .await
                {
                    Ok(p) => p,
                    Err(e) => {
                        eprintln!(
                            "ERROR server typing bulk permission resolve failed area=typing channel_id={channel} err={e}"
                        );
                        crate::logx::Rec::error("server", "typing bulk permission resolve failed")
                            .str("area", "typing")
                            .str("channel_id", &channel)
                            .err("err", &crate::logx::err_text(&e))
                            .forward();
                        return None;
                    }
                };
            // A sender missing from the bulk answer (not in the server's
            // online set at that instant) is resolved alone.
            let sender_perms = match perms.get(&sender) {
                Some(p) => *p,
                None => match crate::permcache::channel(&mut conn, &sender, &channel).await {
                    Ok(p) => p,
                    Err(e) => {
                        sender_resolve_failed(&channel, &sender, &crate::logx::err_text(&e));
                        return None;
                    }
                },
            };
            if !super::can_read(sender_perms) {
                return None;
            }
            let recipients: Vec<String> = online
                .into_iter()
                .filter(|u| *u != sender && perms.get(u).is_some_and(|p| super::can_read(*p)))
                .collect();
            publish::to_users(
                &recipients,
                Frame {
                    op: "typing_start",
                    data: &crate::goresp::Obj::new()
                        .str("user_id", &sender)
                        .str("username", &username)
                        .str("channel_id", &channel)
                        .finish(),
                    ..Frame::default()
                },
            );
            Some(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
    });
}

/// init_callbacks.go's "typing sender permission resolve failed": the
/// attributes of hubLogger.Error in Go's order (area, channel_id, user_id,
/// err), logged with the background context.
fn sender_resolve_failure(channel: &str, sender: &str, err: &str) -> [(&'static str, String); 4] {
    [
        ("area", "typing".to_string()),
        ("channel_id", channel.to_string()),
        ("user_id", sender.to_string()),
        ("err", crate::redact::redact_secrets(err)),
    ]
}

fn sender_resolve_failed(channel: &str, sender: &str, err: &str) {
    let attrs = sender_resolve_failure(channel, sender, err);
    eprintln!(
        "ERROR server typing sender permission resolve failed area=typing channel_id={channel} user_id={sender} err={err}"
    );
    let attrs: Vec<(&str, &str)> = attrs.iter().map(|(k, v)| (*k, v.as_str())).collect();
    crate::logx::Rec::error("server", "typing sender permission resolve failed")
        .strs(&attrs)
        .forward();
}

/// handleDMTyping and dmTypingCallback: to the conversation's other member.
fn dm_typing(client: &Client, data: &Option<String>) {
    let Some(f) = decode_data(data, &[("dm_channel_id", Kind::Str)]) else {
        return;
    };
    let dm = f[0].string();
    if dm.is_empty() {
        return;
    }
    let Some(pool) = pool() else { return };
    let sender = client.user_id.clone();
    let username = cached_username(&sender);
    HUB.serial.submit(&sender.clone(), async move {
        let run = async {
            let row: Option<(String, String)> =
                sqlx::query_as("SELECT user1_id, user2_id FROM dm_channels WHERE id = $1")
                    .bind(&dm)
                    .fetch_optional(&pool)
                    .await
                    .ok()?;
            let (u1, u2) = row?;
            if u1 != sender && u2 != sender {
                return None;
            }
            let other = if u1 == sender { u2 } else { u1 };
            if other == sender {
                return None;
            }
            publish::to_user(
                &other,
                Frame {
                    op: "dm_typing_start",
                    data: &crate::goresp::Obj::new()
                        .str("user_id", &sender)
                        .str("username", &username)
                        .str("dm_channel_id", &dm)
                        .finish(),
                    ..Frame::default()
                },
            );
            Some(())
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), run).await;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_decode_like_json_unmarshal() {
        assert_eq!(
            decode_event(br#"{"op":"typing","d":{"channel_id":"c"}}"#),
            Some(("typing".into(), Some(r#"{"channel_id":"c"}"#.into())))
        );
        assert_eq!(
            decode_event(br#"{"OP":"heartbeat"}"#),
            Some(("heartbeat".into(), None))
        );
        assert_eq!(decode_event(br#"{"op":5}"#), None);
        assert_eq!(decode_event(br#"{"op":"x","seq":"1"}"#), None);
        assert_eq!(decode_event(b"[1]"), None);
        assert_eq!(decode_event(b"{"), None);
        assert_eq!(decode_event(b" null "), Some((String::new(), None)));
        assert_eq!(
            decode_error(br#""x""#),
            "json: cannot unmarshal string into Go value of type ws.Event"
        );
        // A number float64 cannot hold fails the message, wherever it is in
        // `d` (vectors from encoding/json, go1.27.5).
        let refused = |raw: &str| decode_event_or(raw.as_bytes()).unwrap_err().unwrap();
        assert_eq!(
            refused(r#"{"op":"x","d":{"x":1e999}}"#),
            "json: cannot unmarshal number 1e999 into Go struct field Event.d.x of type float64"
        );
        assert_eq!(
            refused(r#"{"op":"x","d":1e999}"#),
            "json: cannot unmarshal number 1e999 into Go struct field Event.d of type float64"
        );
        assert_eq!(
            refused(r#"{"op":"x","d":[{"a":[1e999]}]}"#),
            "json: cannot unmarshal number 1e999 into Event.d.0.a.0 of type float64"
        );
        assert_eq!(
            refused(r#"{"op":"x","d":{"x":-1e400}}"#),
            "json: cannot unmarshal number -1e400 into Go struct field Event.d.x of type float64"
        );
        assert!(decode_event(br#"{"op":"x","d":{"x":1e-999,"y":1e308}}"#).is_some());
        // The first one in document order is the one reported.
        assert_eq!(
            refused(r#"{"op":"x","d":{"a":[0,{"b":"1e999","c":[]},[-0.0,2E+308]],"z":1e999}}"#),
            "json: cannot unmarshal number 2E+308 into Event.d.a.2.1 of type float64"
        );
        assert_eq!(
            refused(r#"{"op":"x","d":{"a\"1e999":"\\","9":{"0":[],"":1e309}}}"#),
            "json: cannot unmarshal number 1e309 into Go struct field Event.d.9. of type float64"
        );
        // The largest float64 and what rounds to it fit; the next step does not.
        assert!(
            decode_event(br#"{"op":"x","d":[1.7976931348623157e308,-1.7976931348623158e308]}"#)
                .is_some()
        );
        assert_eq!(
            refused(r#"{"op":"x","d":[1.7976931348623159e308]}"#),
            "json: cannot unmarshal number 1.7976931348623159e308 into Event.d.0 of type float64"
        );
        // Number-like text inside strings and keys is not a number.
        assert!(
            decode_event(br#"{"op":"x","d":{"1e999":"-1e999 \" 1e999","k":[true,false,null]}}"#)
                .is_some()
        );
        let f = decode_data(
            &Some(r#"{"status":"idle","is_auto":true}"#.into()),
            &[("status", Kind::Str), ("is_auto", Kind::Bool)],
        )
        .unwrap();
        assert_eq!(f[0].string(), "idle");
        assert!(f[1].boolean());
        assert!(decode_data(&Some(r#"{"status":1}"#.into()), &[("status", Kind::Str)]).is_none());
        assert!(decode_data(&Some(r#""x""#.into()), &[("status", Kind::Str)]).is_none());
    }

    /// `d` nested `depth` arrays deep around `inner`.
    fn nested(depth: usize, inner: &str) -> Vec<u8> {
        format!(
            r#"{{"op":"heartbeat","d":{}{inner}{}}}"#,
            "[".repeat(depth),
            "]".repeat(depth)
        )
        .into_bytes()
    }

    /// The shortest of `runs` timings of `f`: what the work costs when
    /// nothing else has the processor.
    fn fastest(runs: usize, mut f: impl FnMut()) -> Duration {
        (0..runs)
            .map(|_| {
                let start = Instant::now();
                f();
                start.elapsed()
            })
            .min()
            .unwrap_or_default()
    }

    #[test]
    fn nesting_counts_open_containers_outside_strings() {
        assert_eq!(nesting(b""), 0);
        assert_eq!(nesting(br#"{"op":"heartbeat"}"#), 1);
        assert_eq!(
            nesting(br#"{"op":"x","d":{"a":[1,[2,{"b":[]}]],"c":{}}}"#),
            6
        );
        // Brackets and quotes inside strings and keys do not count.
        assert_eq!(nesting(br#"{"[[[{":"]]\"[[[\\","d":["{\\\\"]}"#), 2);
        assert_eq!(nesting(br#"[[[]]] [[[[[]]]]]"#), 5);
        assert_eq!(nesting(b"]]]}[[\"[[["), 2);
        assert_eq!(nesting(&nested(9_999, "0")), 10_000);
    }

    #[test]
    fn the_range_check_is_linear_in_a_deeply_nested_frame() {
        // The deepest `d` encoding/json takes (the frame's own object is
        // one of its 10,000 levels), in a frame under the socket's 32 KiB.
        // gojson recurses per level, so this runs where `handle` runs such
        // a frame.
        const DEPTH: usize = MAX_NESTING - 1;
        on_deep_stack(|| {
            let fine = nested(DEPTH, "1e308");
            assert!(fine.len() < 32_768);
            let span = &fine[r#"{"op":"heartbeat","d":"#.len()..fine.len() - 1];
            assert!(!has_out_of_range(span));
            assert_eq!(
                decode_event(&fine),
                Some((
                    "heartbeat".into(),
                    Some(String::from_utf8(span.to_vec()).unwrap())
                ))
            );

            // A number that does not fit, at the bottom: the path names
            // every level once.
            let bad = nested(DEPTH, "1e999");
            assert!(has_out_of_range(
                &bad[r#"{"op":"heartbeat","d":"#.len()..bad.len() - 1]
            ));
            assert_eq!(
                decode_event_or(&bad).unwrap_err().unwrap(),
                format!(
                    "json: cannot unmarshal number 1e999 into Event.d{} of type float64",
                    ".0".repeat(DEPTH)
                )
            );
            // A wide one: the last of many siblings, a thousand levels down.
            let wide = format!(
                r#"{{"op":"x","d":{}{{"k":[{}1e999]}}{}}}"#,
                r#"{"k":[0,"#.repeat(1_000),
                "0,".repeat(8_000),
                "]}".repeat(1_000)
            );
            assert!(wide.len() < 32_768);
            assert_eq!(
                decode_event_or(wide.as_bytes()).unwrap_err().unwrap(),
                format!(
                    "json: cannot unmarshal number 1e999 into Event.d{}.k.8000 of type float64",
                    ".k.1".repeat(1_000)
                )
            );

            // The work is bounded by the frame's size, not by size times
            // depth. The check itself is a pass over the bytes.
            let scan = fastest(30, || {
                assert!(!has_out_of_range(std::hint::black_box(span)))
            });
            // Unoptimised builds (CI's debug `cargo test`) get more room.
            let slack = Duration::from_millis(if cfg!(debug_assertions) { 25 } else { 2 });
            assert!(scan < slack, "range scan took {scan:?}");
            // A whole decode of the deep frame costs what a flat frame of
            // the same size costs, within a small factor (the parser
            // allocates a level at a time), whether or not it is refused.
            // Measured: about twice. A path built per node cost this frame
            // 77 ms on top, some forty times the flat frame.
            let flat =
                format!(r#"{{"op":"heartbeat","d":[{}0]}}"#, "0,".repeat(DEPTH + 8)).into_bytes();
            assert!(flat.len() >= fine.len());
            let flat_cost = fastest(30, || assert!(decode_event_or(&flat).is_ok()));
            let fine_cost = fastest(30, || assert!(decode_event_or(&fine).is_ok()));
            let bad_cost = fastest(30, || assert!(decode_event_or(&bad).is_err()));
            let bound = flat_cost * 8 + slack;
            assert!(
                fine_cost < bound && bad_cost < bound,
                "flat {flat_cost:?}, deep {fine_cost:?}, deep refused {bad_cost:?}"
            );
        })
        .unwrap();
    }

    #[test]
    fn a_frame_nested_to_gos_limit_is_handled_and_one_past_it_refused() {
        // This thread has the stack of a runtime worker (2 MiB): parsing
        // the frame on it would end the process.
        let (client, mut rx) = Client::new("deep-frames".into(), String::new(), false);
        let mut limiter = RateLimiter::default();
        let acked = |rx: &mut tokio::sync::mpsc::Receiver<Arc<str>>| {
            let got = rx.try_recv().ok().map(|f| f.to_string());
            assert!(rx.try_recv().is_err());
            got
        };
        let ack = Some(r#"{"op":"heartbeat_ack"}"#.to_string());
        for (frame, handled) in [
            (nested(3, "0"), true),
            (nested(INLINE_NESTING - 1, "0"), true),
            (nested(INLINE_NESTING, "0"), true),
            (nested(MAX_NESTING - 1, "0"), true),
            (nested(MAX_NESTING - 1, ""), true),
            // 10,001 containers, with or without a value inside.
            (nested(MAX_NESTING, ""), false),
            (nested(MAX_NESTING, "0"), false),
            (nested(16_000, ""), false),
            // Refused for its number, not for its depth.
            (nested(MAX_NESTING - 1, "1e999"), false),
        ] {
            let after = handle(&client, &mut limiter, &frame);
            assert_eq!(
                matches!(after, After::RefreshDeadline),
                handled,
                "{} bytes",
                frame.len()
            );
            assert_eq!(acked(&mut rx), ack.clone().filter(|_| handled));
        }
    }

    #[test]
    fn a_deep_game_join_offer_decodes_to_no_answer_on_the_deep_frame_thread() {
        // What game_join_offer now runs where the frame was read (here, as
        // in handle(), the deep-frame thread). This checks the decode's
        // result only; that the queued job holds just the decoded input is
        // hub_offer's signature (an OfferInput). Go answers a `d` whose
        // json.Marshal is over 2048 bytes with nothing
        // (server/game_join_offer_adapter.go:19-21).
        for depth in [MAX_NESTING - 2, 1_000, INLINE_NESTING + 1] {
            let d = format!("{}0{}", "[".repeat(depth), "]".repeat(depth));
            let input = on_deep_stack(|| crate::game::decode_offer_data(Some(&d))).unwrap();
            assert!(input.is_none(), "{depth}");
        }
        let offer = r#"{"request_id":"33333333-3333-4333-8333-333333333333","activity_epoch":"e","source_game_id":"g","canonical_game_id":"steam:730","offer_revision":2,"recipe":null}"#;
        let input = crate::game::decode_offer_data(Some(offer)).expect("a valid offer");
        assert_eq!(input.offer_revision, 2);
        assert!(input.recipe.is_none());
    }

    /// The handler, not just the decode: a deep `d` from a game connection
    /// is decoded where the frame is read and nothing is queued, so no job
    /// walks it on a 2 MiB runtime worker. Before the fix the raw `d` was
    /// queued here and the job decoded it later. A valid offer is queued
    /// (the control). On a current-thread runtime a queued job cannot have
    /// run before `busy` is read.
    #[tokio::test]
    async fn a_deep_game_join_offer_from_a_game_connection_queues_nothing() {
        const USER: &str = "deep-offer-queue";
        let (client, _rx) = Client::new(USER.into(), String::new(), false);
        assert!(super::super::add_client(&client, vec![], "", None));
        let drained = || async {
            for _ in 0..200 {
                if !HUB.serial.busy(USER) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("the connect callbacks did not finish");
        };
        drained().await;
        let mut limiter = RateLimiter::default();
        let depth = MAX_NESTING - 2;
        let deep = format!(
            r#"{{"op":"game_join_offer","d":{}0{}}}"#,
            "[".repeat(depth),
            "]".repeat(depth)
        );
        assert!(nesting(deep.as_bytes()) > INLINE_NESTING);
        handle(&client, &mut limiter, deep.as_bytes());
        assert!(!HUB.serial.busy(USER), "the deep offer was queued");
        let offer = r#"{"op":"game_join_offer","d":{"request_id":"33333333-3333-4333-8333-333333333333","activity_epoch":"e","source_game_id":"g","canonical_game_id":"steam:730","offer_revision":2,"recipe":null}}"#;
        handle(&client, &mut limiter, offer.as_bytes());
        assert!(HUB.serial.busy(USER), "a valid offer is queued");
        drained().await;
        super::super::remove_client(&client);
        drained().await;
    }

    #[tokio::test]
    async fn owned_callbacks_run_are_discarded_or_recover_like_gos_dispatcher() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static RAN: AtomicBool = AtomicBool::new(false);
        let job = || -> super::super::Job { Box::pin(async { RAN.store(true, Ordering::SeqCst) }) };
        // Shutdown began while the callback waited for its turn.
        assert_eq!(run_owned(job(), || true).await, Outcome::Discarded);
        assert!(!RAN.load(Ordering::SeqCst));
        assert_eq!(run_owned(job(), || false).await, Outcome::Ran);
        assert!(RAN.load(Ordering::SeqCst));
        // A panic ends the callback and is reported; the caller goes on.
        let panicking: super::super::Job = Box::pin(async {
            tokio::task::yield_now().await;
            if RAN.load(Ordering::SeqCst) {
                std::panic::resume_unwind(Box::new("boom"));
            }
        });
        assert_eq!(run_owned(panicking, || false).await, Outcome::Panicked);
        let (message, attrs) = callback_panic("u1", "ws.p2p_call_initiate");
        assert_eq!(message, "presence callback panic recovered");
        assert_eq!(
            attrs,
            [("user_id", "u1"), ("callback", "ws.p2p_call_initiate")]
        );
    }

    #[test]
    fn typing_sender_failure_record_has_gos_attributes() {
        let attrs = sender_resolve_failure("c1", "u1", "pq: boom password=hunter2");
        let keys: Vec<&str> = attrs.iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, ["area", "channel_id", "user_id", "err"]);
        assert_eq!(attrs[0].1, "typing");
        assert_eq!(attrs[1].1, "c1");
        assert_eq!(attrs[2].1, "u1");
        // pkg.ErrText: the redacted text.
        assert_eq!(attrs[3].1, "pq: boom password=***");
    }

    #[test]
    fn buckets_follow_the_per_op_limits() {
        let mut l = RateLimiter::default();
        for _ in 0..3 {
            assert!(l.allow("presence_update"));
        }
        assert!(!l.allow("presence_update"));
        for _ in 0..30 {
            assert!(l.allow("anything"));
        }
        assert!(!l.allow("anything"));
    }
}
