//! One-to-one direct messages (services/dm_*.go, server_dm_policy.go,
//! handlers/dm*.go): channels, requests, history, JSON sends with their
//! idempotency receipts, edits, deletes, reactions, pins, search, read
//! state, the per-user conversation settings, the E2EE device roster, the
//! replay of the durable DM outbox, the delivery worker that publishes it
//! and the staged-upload cleanup.
//!
//! PostgreSQL is the only backend, so this is Go's `deliveryDB != nil` path:
//! the migration-052 triggers write the outbox and nothing the outbox
//! carries is broadcast directly. The hub has no clients yet; every place Go
//! broadcasts carries a `// HUB:` note. Multipart sends (attachments) wait
//! for the uploads domain and answer 501.

pub mod cleanup;
pub mod delivery;
pub mod handlers;
mod repo;
mod roster;
mod service;
mod settings;

use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime::rfc3339_nano;
use crate::messages::PublicUser;
use crate::ratelimit::MessageRateLimiter;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

pub type DmsResult<T> = Result<T, GoError>;

pub struct Dms {
    pool: PgPool,
    /// cfg.Upload.Dir; empty turns file removal off.
    upload_dir: String,
    /// cfg.Upload.MaxSize, reported by SendCapabilities.
    max_upload: i64,
    /// RateLimiters.DMMessage: 10 per trailing 5 seconds, no cooldown.
    /// Go shares it with group DM sends (not ported here).
    pub limiter: MessageRateLimiter,
    /// Wakes the delivery worker once a send's outbox rows are ready
    /// (Go's queue waker LISTENs instead; the idle poll covers the rest).
    wake: Arc<Notify>,
}

impl Dms {
    pub fn new(pool: PgPool, upload_dir: String) -> Dms {
        Dms {
            pool,
            upload_dir,
            max_upload: upload_max_size(std::env::var("UPLOAD_MAX_SIZE").ok().as_deref()),
            limiter: MessageRateLimiter::new(10, Duration::from_secs(5), Duration::ZERO),
            wake: Arc::new(Notify::new()),
        }
    }

    /// The pool and wake hint the delivery worker runs on.
    pub fn delivery_handle(&self) -> (PgPool, Arc<Notify>) {
        (self.pool.clone(), self.wake.clone())
    }

    pub fn upload_dir(&self) -> String {
        self.upload_dir.clone()
    }

    pub fn sweep(&self) {
        self.limiter.cleanup();
    }
}

/// UPLOAD_MAX_SIZE as config.Load reads it (strconv.ParseInt, default
/// 25 MiB). Go refuses to start on a bad value; this keeps the default.
fn upload_max_size(raw: Option<&str>) -> i64 {
    const DEFAULT: i64 = 26_214_400;
    match raw {
        None => DEFAULT,
        Some(v) => v.parse::<i64>().unwrap_or(DEFAULT),
    }
}

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.dm {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

/// A failure below the service: a sentinel error the handler maps to its
/// status, or anything else (a 500).
#[derive(Debug)]
pub(crate) enum Fail {
    Go(GoError),
    Db(String),
}

impl From<sqlx::Error> for Fail {
    fn from(e: sqlx::Error) -> Self {
        Fail::Db(e.to_string())
    }
}

impl From<GoError> for Fail {
    fn from(e: GoError) -> Self {
        Fail::Go(e)
    }
}

impl Fail {
    /// The error as Go returns it unwrapped.
    fn bare(self, context: &str) -> GoError {
        match self {
            Fail::Go(g) => g,
            Fail::Db(e) => internal(context, e),
        }
    }

    /// `fmt.Errorf("<prefix>: %w", err)`: a sentinel keeps its status with
    /// the whole text as the message.
    fn wrap(self, prefix: &str) -> GoError {
        match self {
            Fail::Go(g) => GoError::chain(g.sentinel, format!("{prefix}: {}", g.message())),
            Fail::Db(e) => internal(prefix, e),
        }
    }
}

/// Go's zero time.Time as JSON.
const ZERO_TIME: &str = "\"0001-01-01T00:00:00Z\"";

fn time_json(micros: Option<i64>) -> String {
    micros.map_or_else(
        || ZERO_TIME.to_string(),
        |m| format!("\"{}\"", rfc3339_nano(m)),
    )
}

fn opt_time_json(micros: Option<i64>) -> String {
    micros.map_or_else(
        || "null".to_string(),
        |m| format!("\"{}\"", rfc3339_nano(m)),
    )
}

fn strings_json(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_string(s)).collect();
    format!("[{}]", parts.join(","))
}

fn list_json<T>(items: &[T], each: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(each).collect::<Vec<_>>().join(","))
}

/// models.DMChannel.
#[derive(Debug, Clone, Default)]
pub(crate) struct Channel {
    pub id: String,
    pub user1: String,
    pub user2: String,
    pub e2ee: bool,
    pub status: String,
    pub initiated_by: Option<String>,
    /// None is the zero time (a failed read-back).
    pub created_at: Option<i64>,
    pub last_message_at: Option<i64>,
}

impl Channel {
    fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("user1_id", &self.user1)
            .str("user2_id", &self.user2)
            .bool("e2ee_enabled", self.e2ee)
            .str("status", &self.status)
            .opt_str("initiated_by", self.initiated_by.as_deref())
            .raw("created_at", &time_json(self.created_at))
            .raw("last_message_at", &opt_time_json(self.last_message_at))
            .finish()
    }

    fn is_member(&self, user: &str) -> bool {
        self.user1 == user || self.user2 == user
    }

    /// The participant who is not `user` (the caller again in a self-DM).
    fn other(&self, user: &str) -> String {
        if self.user1 == user {
            self.user2.clone()
        } else {
            self.user1.clone()
        }
    }
}

/// models.DMLastMessage.
#[derive(Debug, Clone)]
pub(crate) struct LastMessage {
    pub source_sequence: i64,
    pub id: String,
    pub user_id: String,
    pub content: Option<String>,
    pub encryption_version: i64,
    pub created_at: Option<i64>,
}

/// models.DMChannelWithUser.
#[derive(Debug, Clone)]
pub(crate) struct ChannelView {
    pub id: String,
    pub other_user: PublicUser,
    pub e2ee: bool,
    pub status: String,
    pub initiated_by: Option<String>,
    pub created_at: Option<i64>,
    pub last_message_at: Option<i64>,
    pub is_pinned: bool,
    pub is_muted: bool,
    pub unread_count: i64,
    pub oldest_unread: Option<String>,
    pub last_message: Option<LastMessage>,
}

impl ChannelView {
    /// The view GetOrCreateChannel answers with: the channel and the other
    /// participant, nothing per-user.
    fn of(ch: &Channel, other: PublicUser, e2ee: bool) -> ChannelView {
        ChannelView {
            id: ch.id.clone(),
            other_user: other,
            e2ee,
            status: ch.status.clone(),
            initiated_by: ch.initiated_by.clone(),
            created_at: ch.created_at,
            last_message_at: ch.last_message_at,
            is_pinned: false,
            is_muted: false,
            unread_count: 0,
            oldest_unread: None,
            last_message: None,
        }
    }

    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .raw("other_user", &self.other_user.to_json())
            .bool("e2ee_enabled", self.e2ee)
            .str("status", &self.status)
            .opt_str("initiated_by", self.initiated_by.as_deref())
            .raw("created_at", &time_json(self.created_at))
            .raw("last_message_at", &opt_time_json(self.last_message_at))
            .bool("is_pinned", self.is_pinned)
            .bool("is_muted", self.is_muted)
            .raw("unread_count", &self.unread_count.to_string());
        if let Some(id) = &self.oldest_unread {
            o = o.str("oldest_unread_message_id", id);
        }
        let last = match &self.last_message {
            None => "null".to_string(),
            Some(l) => {
                let mut lo = Obj::new();
                if l.source_sequence != 0 {
                    lo = lo.str("source_sequence", &l.source_sequence.to_string());
                }
                lo.str("id", &l.id)
                    .str("user_id", &l.user_id)
                    .opt_str("content", l.content.as_deref())
                    .raw("encryption_version", &l.encryption_version.to_string())
                    .raw("created_at", &time_json(l.created_at))
                    .finish()
            }
        };
        o.raw("last_message", &last).finish()
    }
}

/// models.DMAttachment.
#[derive(Debug, Clone)]
pub(crate) struct Attachment {
    pub upload_index: Option<i32>,
    pub id: String,
    pub message_id: String,
    pub filename: String,
    pub file_url: String,
    pub file_size: Option<i64>,
    pub mime_type: Option<String>,
    pub created_at: i64,
}

impl Attachment {
    fn to_json(&self) -> String {
        let mut o = Obj::new();
        if let Some(i) = self.upload_index {
            o = o.raw("upload_index", &i.to_string());
        }
        o.str("id", &self.id)
            .str("dm_message_id", &self.message_id)
            .str("filename", &self.filename)
            .str("file_url", &self.file_url)
            .raw(
                "file_size",
                &self.file_size.map_or("null".to_string(), |n| n.to_string()),
            )
            .opt_str("mime_type", self.mime_type.as_deref())
            .raw("created_at", &time_json(Some(self.created_at)))
            .finish()
    }
}

/// models.ReactionGroup.
#[derive(Debug, Clone)]
pub(crate) struct Reaction {
    pub emoji: String,
    pub count: i64,
    pub users: Vec<String>,
}

impl Reaction {
    fn to_json(&self) -> String {
        Obj::new()
            .str("emoji", &self.emoji)
            .raw("count", &self.count.to_string())
            .raw("users", &strings_json(&self.users))
            .finish()
    }
}

fn reactions_json(items: &[Reaction]) -> String {
    list_json(items, Reaction::to_json)
}

/// models.MessageReference.
#[derive(Debug, Clone)]
pub(crate) struct Reference {
    pub id: String,
    pub author: Option<PublicUser>,
    pub content: Option<String>,
}

/// models.DMMessage. `edited_at` holds the time text as Go prints it.
#[derive(Debug, Clone, Default)]
pub(crate) struct DmMessage {
    pub replayed: bool,
    pub source_sequence: i64,
    pub id: String,
    pub dm_channel_id: String,
    pub user_id: String,
    pub content: Option<String>,
    pub edited_at: Option<String>,
    /// None is the zero time.
    pub created_at: Option<i64>,
    pub reply_to_id: Option<String>,
    pub is_pinned: bool,
    pub application_id: Option<String>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub author: Option<PublicUser>,
    /// None marshals as null.
    pub attachments: Option<Vec<Attachment>>,
    pub reactions: Option<Vec<Reaction>>,
    pub referenced_message: Option<Reference>,
}

impl DmMessage {
    fn to_json(&self) -> String {
        let mut o = Obj::new();
        if self.source_sequence != 0 {
            o = o.str("source_sequence", &self.source_sequence.to_string());
        }
        o = o
            .str("id", &self.id)
            .str("dm_channel_id", &self.dm_channel_id)
            .str("user_id", &self.user_id)
            .opt_str("content", self.content.as_deref())
            .raw(
                "edited_at",
                &self
                    .edited_at
                    .as_deref()
                    .map_or("null".to_string(), json_string),
            )
            .raw("created_at", &time_json(self.created_at))
            .opt_str("reply_to_id", self.reply_to_id.as_deref())
            .bool("is_pinned", self.is_pinned);
        if let Some(a) = &self.application_id {
            o = o.str("application_id", a);
        }
        o = o.raw("encryption_version", &self.encryption_version.to_string());
        for (key, value) in [
            ("ciphertext", &self.ciphertext),
            ("sender_device_id", &self.sender_device_id),
            ("e2ee_metadata", &self.e2ee_metadata),
        ] {
            if let Some(v) = value {
                o = o.str(key, v);
            }
        }
        if let Some(a) = &self.author {
            o = o.raw("author", &a.to_json());
        }
        o = o
            .raw(
                "attachments",
                &self
                    .attachments
                    .as_ref()
                    .map_or("null".to_string(), |v| list_json(v, Attachment::to_json)),
            )
            .raw(
                "reactions",
                &self
                    .reactions
                    .as_ref()
                    .map_or("null".to_string(), |v| reactions_json(v)),
            );
        if let Some(r) = &self.referenced_message {
            let mut ro = Obj::new().str("id", &r.id);
            if let Some(a) = &r.author {
                ro = ro.raw("author", &a.to_json());
            }
            ro = ro.opt_str("content", r.content.as_deref());
            o = o.raw("referenced_message", &ro.finish());
        }
        o.finish()
    }
}

fn messages_json(items: &[DmMessage]) -> String {
    list_json(items, DmMessage::to_json)
}

/// models.DMMessagePage.
fn page_json(messages: &[DmMessage], has_more: bool, has_more_after: bool) -> String {
    Obj::new()
        .raw("messages", &messages_json(messages))
        .bool("has_more", has_more)
        .bool("has_more_after", has_more_after)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upload_max_size_reads_like_config() {
        assert_eq!(upload_max_size(None), 26_214_400);
        assert_eq!(upload_max_size(Some("1024")), 1024);
        assert_eq!(upload_max_size(Some("x")), 26_214_400);
    }

    #[test]
    fn message_json_matches_go_field_order() {
        let m = DmMessage {
            source_sequence: 7,
            id: "m".into(),
            dm_channel_id: "c".into(),
            user_id: "u".into(),
            content: Some("<hi>".into()),
            created_at: Some(0),
            reply_to_id: Some(String::new()),
            encryption_version: 1,
            ciphertext: Some(String::new()),
            attachments: Some(Vec::new()),
            ..Default::default()
        };
        assert_eq!(
            m.to_json(),
            r#"{"source_sequence":"7","id":"m","dm_channel_id":"c","user_id":"u","content":"\u003chi\u003e","edited_at":null,"created_at":"1970-01-01T00:00:00Z","reply_to_id":"","is_pinned":false,"encryption_version":1,"ciphertext":"","attachments":[],"reactions":null}"#
        );
    }
}
