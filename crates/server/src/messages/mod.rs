//! Channel messages (services/message_service.go, message_history.go,
//! message_mentions.go, channel_delivery.go and handlers/message.go): the
//! history reads, JSON sends, edits, deletes, the replay of the durable
//! channel outbox and the delivery worker that publishes it.
//!
//! PostgreSQL is the only backend, so this is Go's `deliveryDB != nil` path:
//! the migration-049 triggers number messages and write the outbox, unread
//! counts are not bumped here, and nothing is broadcast directly. Multipart
//! sends store their files through `uploads::storage` and track each slot
//! in channel_attachment_jobs.

pub mod delivery;
pub mod handlers;
pub(crate) mod hubcast;
pub mod notify_worker;
pub mod pins;
mod prefs_decode;
pub mod reactions;
pub mod reads;
pub(crate) mod repo;
pub(crate) mod service;
mod shared;
pub mod threads;

use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime::rfc3339_nano;
use crate::ratelimit::MessageRateLimiter;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Notify;

pub type MessagesResult<T> = Result<T, GoError>;

pub struct Messages {
    pool: PgPool,
    audit: crate::audit::Audit,
    /// cfg.Upload.Dir; empty turns the upload cleanup off.
    upload_dir: String,
    /// cfg.Upload.MaxSize, the per-file cap of multipart sends.
    pub max_upload: i64,
    /// The channel-message budget: 10 per trailing 5 seconds, no cooldown.
    pub limiter: MessageRateLimiter,
    /// Multipart sends only: 20 per minute, then a 30-second cooldown.
    pub upload_limiter: MessageRateLimiter,
    /// deliveryWake: a coalesced hint; the outbox and the poll own delivery.
    wake: Arc<Notify>,
}

impl Messages {
    pub fn new(pool: PgPool, audit: crate::audit::Audit, upload_dir: String) -> Messages {
        Messages {
            pool,
            audit,
            upload_dir,
            max_upload: crate::uploads::storage::max_size_from_env().unwrap_or(26_214_400),
            limiter: MessageRateLimiter::new(10, Duration::from_secs(5), Duration::ZERO),
            upload_limiter: MessageRateLimiter::new(
                20,
                Duration::from_secs(60),
                Duration::from_secs(30),
            ),
            wake: Arc::new(Notify::new()),
        }
    }

    /// wakeChannelDelivery.
    fn wake_delivery(&self) {
        self.wake.notify_one();
    }

    pub fn sweep(&self) {
        self.limiter.cleanup();
        self.upload_limiter.cleanup();
    }
}

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.message {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

/// Go's zero time.Time as JSON.
const ZERO_TIME: &str = "\"0001-01-01T00:00:00Z\"";

fn time_json(micros: Option<i64>) -> String {
    micros.map_or_else(
        || ZERO_TIME.to_string(),
        |m| format!("\"{}\"", rfc3339_nano(m)),
    )
}

/// models.PublicUser.
#[derive(Debug, Clone, Default)]
pub struct PublicUser {
    pub id: String,
    pub username: String,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub status: String,
    pub custom_status: Option<String>,
    /// None is the zero time.
    pub created_at: Option<i64>,
}

impl PublicUser {
    /// models.ToPublicUser.
    pub fn from_user(u: &crate::auth::user::User) -> PublicUser {
        PublicUser {
            id: u.id.clone(),
            username: u.username.clone(),
            display_name: u.display_name.clone(),
            avatar_url: u.avatar_url.clone(),
            status: u.status.clone(),
            custom_status: u.custom_status.clone(),
            created_at: u.created_at,
        }
    }

    pub fn to_json(&self) -> String {
        Obj::new()
            .str("id", &self.id)
            .str("username", &self.username)
            .opt_str("display_name", self.display_name.as_deref())
            .opt_str("avatar_url", self.avatar_url.as_deref())
            .str("status", &self.status)
            .opt_str("custom_status", self.custom_status.as_deref())
            .raw("created_at", &time_json(self.created_at))
            .finish()
    }
}

/// models.Attachment.
#[derive(Debug, Clone)]
pub struct Attachment {
    pub preparation_index: Option<i32>,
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
        if let Some(i) = self.preparation_index {
            o = o.raw("file_key_index", &i.to_string());
        }
        o.str("id", &self.id)
            .str("message_id", &self.message_id)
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

/// models.AttachmentPreparation.
#[derive(Debug, Clone)]
pub struct AttachmentState {
    pub index: i32,
    pub filename: String,
    pub status: String,
    pub error: Option<String>,
}

impl AttachmentState {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .raw("index", &self.index.to_string())
            .str("filename", &self.filename)
            .str("status", &self.status);
        if let Some(e) = &self.error {
            o = o.str("error", e);
        }
        o.finish()
    }
}

/// models.ReactionGroup.
#[derive(Debug, Clone)]
pub struct ReactionGroup {
    pub emoji: String,
    pub count: i64,
    pub users: Vec<String>,
}

impl ReactionGroup {
    fn to_json(&self) -> String {
        Obj::new()
            .str("emoji", &self.emoji)
            .raw("count", &self.count.to_string())
            .raw("users", &strings_json(&self.users))
            .finish()
    }
}

/// models.MessageReference.
#[derive(Debug, Clone)]
pub struct Reference {
    pub id: String,
    pub author: Option<PublicUser>,
    pub content: Option<String>,
}

/// models.Message. `edited_at` holds the JSON value as Go prints it: a time
/// read back from the database, or the in-memory time.Now() of an edit.
#[derive(Debug, Clone, Default)]
pub struct Message {
    pub client_message_id: String,
    pub source_sequence: i64,
    pub attachment_states: Vec<AttachmentState>,
    pub id: String,
    pub channel_id: String,
    pub user_id: String,
    pub server_id: String,
    pub content: Option<String>,
    pub edited_at: Option<String>,
    /// None is the zero time (a read-back that failed).
    pub created_at: Option<i64>,
    pub reply_to_id: Option<String>,
    pub author: Option<PublicUser>,
    pub attachments: Vec<Attachment>,
    /// None marshals as null.
    pub mentions: Option<Vec<String>>,
    pub role_mentions: Option<Vec<String>>,
    pub reactions: Option<Vec<ReactionGroup>>,
    pub referenced_message: Option<Reference>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
}

fn strings_json(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_string(s)).collect();
    format!("[{}]", parts.join(","))
}

fn opt_list<T>(items: &Option<Vec<T>>, each: impl Fn(&T) -> String) -> String {
    match items {
        None => "null".to_string(),
        Some(v) => format!("[{}]", v.iter().map(each).collect::<Vec<_>>().join(",")),
    }
}

impl Message {
    pub fn to_json(&self) -> String {
        let mut o = Obj::new();
        if !self.client_message_id.is_empty() {
            o = o.str("client_message_id", &self.client_message_id);
        }
        if self.source_sequence != 0 {
            o = o.raw("source_sequence", &self.source_sequence.to_string());
        }
        if !self.attachment_states.is_empty() {
            let states: Vec<String> = self.attachment_states.iter().map(|s| s.to_json()).collect();
            o = o.raw("attachment_states", &format!("[{}]", states.join(",")));
        }
        o = o
            .str("id", &self.id)
            .str("channel_id", &self.channel_id)
            .str("user_id", &self.user_id);
        if !self.server_id.is_empty() {
            o = o.str("server_id", &self.server_id);
        }
        o = o
            .opt_str("content", self.content.as_deref())
            .raw("edited_at", self.edited_at.as_deref().unwrap_or("null"))
            .raw("created_at", &time_json(self.created_at))
            .opt_str("reply_to_id", self.reply_to_id.as_deref());
        if let Some(a) = &self.author {
            o = o.raw("author", &a.to_json());
        }
        if !self.attachments.is_empty() {
            let items: Vec<String> = self.attachments.iter().map(|a| a.to_json()).collect();
            o = o.raw("attachments", &format!("[{}]", items.join(",")));
        }
        o = o
            .raw("mentions", &opt_list(&self.mentions, |s| json_string(s)))
            .raw(
                "role_mentions",
                &opt_list(&self.role_mentions, |s| json_string(s)),
            )
            .raw("reactions", &opt_list(&self.reactions, |r| r.to_json()));
        if let Some(r) = &self.referenced_message {
            let mut ro = Obj::new().str("id", &r.id);
            if let Some(a) = &r.author {
                ro = ro.raw("author", &a.to_json());
            }
            ro = ro.opt_str("content", r.content.as_deref());
            o = o.raw("referenced_message", &ro.finish());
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
        o.finish()
    }
}

/// models.MessagePage.
fn page_json(messages: &[Message], has_more: bool, has_more_after: bool) -> String {
    let items: Vec<String> = messages.iter().map(Message::to_json).collect();
    Obj::new()
        .raw("messages", &format!("[{}]", items.join(",")))
        .bool("has_more", has_more)
        .bool("has_more_after", has_more_after)
        .finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_json_follows_go_struct_order_and_omitempty() {
        let m = Message {
            id: "m".into(),
            channel_id: "c".into(),
            user_id: "u".into(),
            content: Some("<a & b>".into()),
            created_at: Some(0),
            mentions: Some(vec![]),
            role_mentions: None,
            reactions: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            m.to_json(),
            r#"{"id":"m","channel_id":"c","user_id":"u","content":"\u003ca \u0026 b\u003e","edited_at":null,"created_at":"1970-01-01T00:00:00Z","reply_to_id":null,"mentions":[],"role_mentions":null,"reactions":[],"encryption_version":0}"#
        );
    }
}
