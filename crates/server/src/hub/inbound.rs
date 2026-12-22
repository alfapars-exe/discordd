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

/// The first number in `v` that float64 cannot hold, with the path
/// encoding/json reports for it (object keys and array indexes joined by
/// dots, below `path`).
fn out_of_range(v: &Value, path: &str) -> Option<(String, String)> {
    match v {
        Value::Num(n) => {
            (!n.parse::<f64>().is_ok_and(f64::is_finite)).then(|| (n.clone(), path.to_string()))
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .find_map(|(i, item)| out_of_range(item, &format!("{path}.{i}"))),
        Value::Object(members) => members
            .iter()
            .find_map(|(k, item)| out_of_range(item, &format!("{path}.{k}"))),
        _ => None,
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
                if let Some((literal, path)) = out_of_range(value, "d") {
                    return Err(Some(range_error(&literal, &path)));
                }
                data = Some(String::from_utf8_lossy(&raw[range.clone()]).into_owned());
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

/// Client.handleEvent.
pub(super) fn handle(client: &Arc<Client>, limiter: &mut RateLimiter, raw: &[u8]) -> After {
    let (op, data) = match decode_event_or(raw) {
        Ok(event) => event,
        Err(text) => {
            let text = text.unwrap_or_else(|| decode_error(raw));
            crate::logx::warn(
                "ws.dispatch",
                "invalid message from client",
                &[("user_id", &client.user_id), ("err", &text)],
            );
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
    let job: super::Job = match op {
        "p2p_call_initiate" => {
            let Some((receiver, call_type)) = signal::decode_initiate(&normalized) else {
                return;
            };
            if receiver.is_empty() || call_type.is_empty() {
                return refuse("p2p_call_initiate missing fields");
            }
            Box::pin(crate::p2p::initiate(user.clone(), receiver, call_type))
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
                Box::pin(crate::p2p::accept(user.clone(), call_id))
            } else {
                Box::pin(crate::p2p::decline(user.clone(), call_id))
            }
        }
        "p2p_call_end" => {
            let Some(call_id) = signal::decode_end(&normalized) else {
                return;
            };
            Box::pin(crate::p2p::end(user.clone(), call_id))
        }
        _ => {
            let Some(s) = signal::decode(&normalized) else {
                return;
            };
            if !s.valid() {
                return refuse("p2p_signal invalid payload");
            }
            Box::pin(crate::p2p::relay(user.clone(), s))
        }
    };
    // dispatchOwnedCallback: nothing is admitted once the hub shuts down.
    if super::lock().shutting_down {
        return;
    }
    HUB.serial.submit(&user, job);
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
fn game_join_offer(client: &Arc<Client>, data: Option<String>) {
    let user = client.user_id.clone();
    if !super::game_connection_has(&user, client.id) {
        return;
    }
    let c = client.clone();
    HUB.serial.submit(&user.clone(), async move {
        if !super::game_connection_has(&c.user_id, c.id) {
            return;
        }
        if let Some(state) = crate::game::hub_offer(user, c.id, data).await {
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
