//! Group DMs (handlers/group_dm*.go, services/group_dm*.go,
//! group_message_notifications.go and repository/sqlite_group_*.go, whose
//! SQL runs on PostgreSQL through the `?` rewriting): create, list, get,
//! profile update, admission and removal (each rotating the key epoch),
//! leave with the owner transfer and the last member's delete, per-member
//! mute, encrypted messages (history, around, send, edit, delete), the
//! durable send operations, reactions with their inbox row, pins, the read
//! cursor and the device roster.
//!
//! Go has no group background job: delivery is a direct hub broadcast after
//! commit, with the inbox refresh, the read-state fan-out and the committed
//! notification push (their failures are only logged). Multipart sends
//! store their files under the claimed type (uploads.rs); minting a LiveKit
//! call token answers 501 until voice is ported.

pub mod handlers;
mod repo;
mod report;
mod service;
mod uploads;

use crate::goresp::internal;
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime::{ZERO_TIME, rfc3339_nano};
use crate::messages::PublicUser;
use crate::ratelimit::MessageRateLimiter;
use sqlx::PgPool;
use std::time::Duration;

pub type GroupResult<T> = Result<T, GoError>;

pub struct Groups {
    pool: PgPool,
    upload_dir: String,
    /// cfg.Upload.MaxSize, the per-file cap of multipart sends.
    pub max_upload: i64,
    /// limiters.DMMessage: 10 per 5 seconds, shared with 1:1 DM sends.
    pub message_limiter: MessageRateLimiter,
    livekit_url: String,
    livekit_key: String,
    livekit_secret: String,
}

impl Groups {
    pub fn new(
        pool: PgPool,
        upload_dir: String,
        livekit_url: String,
        livekit_key: String,
        livekit_secret: String,
    ) -> Groups {
        Groups {
            pool,
            upload_dir,
            max_upload: crate::media::limits::upload_max_size(),
            message_limiter: MessageRateLimiter::new(10, Duration::from_secs(5), Duration::ZERO),
            livekit_url,
            livekit_key,
            livekit_secret,
        }
    }

    pub fn sweep(&self) {
        self.message_limiter.cleanup();
    }
}

pub(crate) fn db(e: sqlx::Error) -> GoError {
    internal("", e)
}

fn bare(s: Sentinel) -> GoError {
    GoError::bare(s)
}

fn bad(text: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, text)
}

fn time_json(micros: Option<i64>) -> String {
    format!(
        "\"{}\"",
        micros.map_or_else(|| ZERO_TIME.to_string(), rfc3339_nano)
    )
}

fn opt_json(v: Option<&str>) -> String {
    v.map_or_else(|| "null".to_string(), json_string)
}

fn list_json<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(f).collect::<Vec<_>>().join(","))
}

/// models.GroupDM.
#[derive(Debug, Clone, Default)]
pub struct Group {
    pub read_key_epoch: i64,
    pub last_read_source_sequence: i64,
    pub is_muted: bool,
    pub settings_revision: i64,
    pub id: String,
    pub owner_id: String,
    pub name: String,
    pub icon_url: Option<String>,
    pub key_epoch: i64,
    pub call_room_key: String,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub members: Option<Vec<PublicUser>>,
    pub unread_count: i64,
    pub read_revision: i64,
    pub oldest_unread_message_id: Option<String>,
}

impl Group {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .raw("read_key_epoch", &self.read_key_epoch.to_string())
            .raw(
                "last_read_source_sequence",
                &format!("\"{}\"", self.last_read_source_sequence),
            )
            .bool("is_muted", self.is_muted)
            .raw("settings_revision", &self.settings_revision.to_string())
            .str("id", &self.id)
            .str("owner_id", &self.owner_id)
            .str("name", &self.name)
            .raw("icon_url", &opt_json(self.icon_url.as_deref()))
            .raw("key_epoch", &self.key_epoch.to_string())
            .str("call_room_key", &self.call_room_key)
            .raw("created_at", &time_json(self.created_at))
            .raw("updated_at", &time_json(self.updated_at))
            .raw(
                "members",
                &self
                    .members
                    .as_ref()
                    .map_or_else(|| "null".to_string(), |m| list_json(m, PublicUser::to_json)),
            )
            .raw("unread_count", &self.unread_count.to_string())
            .raw("read_revision", &self.read_revision.to_string());
        if let Some(id) = &self.oldest_unread_message_id {
            o = o.str("oldest_unread_message_id", id);
        }
        o.finish()
    }

    /// Copies a member's read state onto the group, as Get and
    /// broadcastGroup do.
    fn apply(&mut self, s: &ReadState) {
        self.unread_count = s.unread_count;
        self.read_revision = s.revision;
        self.oldest_unread_message_id = s.oldest_unread_message_id.clone();
        self.last_read_source_sequence = s.last_read_source_sequence;
        self.read_key_epoch = s.key_epoch;
        self.is_muted = s.is_muted;
        self.settings_revision = s.settings_revision;
    }
}

/// models.GroupDMReadState.
#[derive(Debug, Clone, Default)]
pub struct ReadState {
    pub key_epoch: i64,
    pub last_read_source_sequence: i64,
    pub is_muted: bool,
    pub settings_revision: i64,
    pub group_id: String,
    pub last_read_message_id: Option<String>,
    pub unread_count: i64,
    pub revision: i64,
    pub oldest_unread_message_id: Option<String>,
}

impl ReadState {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .raw("key_epoch", &self.key_epoch.to_string())
            .raw(
                "last_read_source_sequence",
                &format!("\"{}\"", self.last_read_source_sequence),
            )
            .bool("is_muted", self.is_muted)
            .raw("settings_revision", &self.settings_revision.to_string())
            .str("group_id", &self.group_id)
            .raw(
                "last_read_message_id",
                &opt_json(self.last_read_message_id.as_deref()),
            )
            .raw("unread_count", &self.unread_count.to_string())
            .raw("revision", &self.revision.to_string());
        if let Some(id) = &self.oldest_unread_message_id {
            o = o.str("oldest_unread_message_id", id);
        }
        o.finish()
    }
}

/// models.ReactionGroup.
#[derive(Debug, Clone, Default)]
pub struct Reaction {
    pub emoji: String,
    pub count: i64,
    pub users: Vec<String>,
}

fn reactions_json(r: &[Reaction]) -> String {
    list_json(r, |g| {
        Obj::new()
            .str("emoji", &g.emoji)
            .raw("count", &g.count.to_string())
            .raw("users", &list_json(&g.users, |u| json_string(u)))
            .finish()
    })
}

/// models.GroupDMAttachment.
#[derive(Debug, Clone, Default)]
pub struct Attachment {
    pub id: String,
    pub group_message_id: String,
    pub filename: String,
    pub file_url: String,
    pub file_size: Option<i64>,
    pub mime_type: Option<String>,
    pub file_key_index: Option<i64>,
    pub created_at: Option<i64>,
}

impl Attachment {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("group_message_id", &self.group_message_id)
            .str("filename", &self.filename)
            .str("file_url", &self.file_url)
            .raw(
                "file_size",
                &self
                    .file_size
                    .map_or_else(|| "null".to_string(), |n| n.to_string()),
            )
            .raw("mime_type", &opt_json(self.mime_type.as_deref()));
        if let Some(i) = self.file_key_index {
            o = o.raw("file_key_index", &i.to_string());
        }
        o.raw("created_at", &time_json(self.created_at)).finish()
    }
}

/// models.GroupDMMessage.
#[derive(Debug, Clone, Default)]
pub struct Message {
    pub source_sequence: i64,
    pub id: String,
    pub group_id: String,
    pub user_id: String,
    pub content: Option<String>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub key_epoch: i64,
    pub reply_to_id: Option<String>,
    pub edited_at: Option<i64>,
    pub created_at: Option<i64>,
    pub user: Option<PublicUser>,
    pub reactions: Vec<Reaction>,
    pub attachments: Vec<Attachment>,
}

impl Message {
    fn to_json(&self) -> String {
        let mut o = Obj::new();
        if self.source_sequence != 0 {
            o = o.raw("source_sequence", &format!("\"{}\"", self.source_sequence));
        }
        o = o
            .str("id", &self.id)
            .str("group_id", &self.group_id)
            .str("user_id", &self.user_id);
        if let Some(c) = &self.content {
            o = o.str("content", c);
        }
        o = o.raw("encryption_version", &self.encryption_version.to_string());
        for (k, v) in [
            ("ciphertext", &self.ciphertext),
            ("sender_device_id", &self.sender_device_id),
            ("e2ee_metadata", &self.e2ee_metadata),
        ] {
            if let Some(v) = v {
                o = o.str(k, v);
            }
        }
        o = o.raw("key_epoch", &self.key_epoch.to_string());
        if let Some(r) = &self.reply_to_id {
            o = o.str("reply_to_id", r);
        }
        if let Some(e) = self.edited_at {
            o = o.raw("edited_at", &time_json(Some(e)));
        }
        o = o.raw("created_at", &time_json(self.created_at));
        if let Some(u) = &self.user {
            o = o.raw("user", &u.to_json());
        }
        o.raw("reactions", &reactions_json(&self.reactions))
            .raw(
                "attachments",
                &list_json(&self.attachments, Attachment::to_json),
            )
            .finish()
    }
}

fn messages_json(items: &[Message]) -> String {
    list_json(items, Message::to_json)
}

/// models.GroupSendOperation.
#[derive(Debug, Clone, Default)]
pub struct SendOp {
    pub group_id: String,
    pub request_id: String,
    pub request_hash: String,
    pub message_id: String,
    pub file_count: i64,
    pub phase: String,
    /// None is a stored `null`.
    pub failed_indices: Option<Vec<i64>>,
    pub created_at: Option<i64>,
    pub updated_at: Option<i64>,
}

impl SendOp {
    fn to_json(&self) -> String {
        Obj::new()
            .str("group_id", &self.group_id)
            .str("request_id", &self.request_id)
            .str("message_id", &self.message_id)
            .raw("file_count", &self.file_count.to_string())
            .str("phase", &self.phase)
            .raw(
                "failed_indices",
                &self
                    .failed_indices
                    .as_ref()
                    .map_or_else(|| "null".to_string(), |v| list_json(v, |n| n.to_string())),
            )
            .raw("created_at", &time_json(self.created_at))
            .raw("updated_at", &time_json(self.updated_at))
            .finish()
    }
}

/// models.GroupSendOutcome.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    pub operation: SendOp,
    pub message: Option<Message>,
}

impl Outcome {
    fn to_json(&self) -> String {
        let mut o = Obj::new().raw("operation", &self.operation.to_json());
        if let Some(m) = &self.message {
            o = o.raw("message", &m.to_json());
        }
        o.finish()
    }
}

/// models.ValidGroupSendRequestID.
pub fn valid_request_id(key: &str) -> bool {
    (16..=128).contains(&key.len())
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// models.ParseReactionEmoji: Ok(true) for a server custom emoji.
pub fn parse_reaction_emoji(s: &str) -> Result<bool, &'static str> {
    let s = crate::devices::trim_space(s);
    if s.is_empty() {
        return Err("emoji is required");
    }
    let custom = |rest: &str| {
        rest.len() == 17
            && rest.ends_with('>')
            && rest[..16]
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    if let Some(rest) = s.strip_prefix("<a:").or_else(|| s.strip_prefix("<:"))
        && custom(rest)
    {
        return Ok(true);
    }
    if s.starts_with('<') {
        return Err("invalid emoji");
    }
    if s.chars().count() > 32 {
        return Err("emoji too long");
    }
    let bidi =
        |c: char| matches!(c as u32, 0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069);
    if s.chars().any(|c| c.is_control() || bidi(c)) {
        return Err("invalid emoji");
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tools/group-vectors.go: ParseReactionEmoji.
    #[test]
    fn reaction_emoji_like_go() {
        let vectors = include_str!("../../tests/group_emoji_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let s = String::from_utf8(hex::decode(f[0]).unwrap()).unwrap();
            let got = match parse_reaction_emoji(&s) {
                Ok(true) => "custom".to_string(),
                Ok(false) => "unicode".to_string(),
                Err(e) => format!("bad request: {e}"),
            };
            assert_eq!(got, f[1], "{line}");
            n += 1;
        }
        assert!(n > 15, "{n}");
    }

    /// tools/group-vectors.go: the send request hash of JSON sends.
    #[test]
    fn send_hash_like_go() {
        let vectors = include_str!("../../tests/group_hash_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = hex::decode(f[0]).unwrap();
            let req = service::decode_send(&body).expect("decodes");
            assert_eq!(req.hash(), f[1], "{line}");
            n += 1;
        }
        assert!(n > 5, "{n}");
    }

    /// services/group_dm_deleted.go.
    #[test]
    fn deleted_lookup_like_go() {
        let ids = |v: &[&str]| v.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert_eq!(
            service::missing(&ids(&["z", "alive", "a", "z"]), ids(&["alive"])),
            ids(&["z", "a"])
        );
        assert!(service::missing(&[], Vec::new()).is_empty());
        assert!(service::valid_lookup_id("gdm_0aZ-9"));
        assert!(service::valid_lookup_id(&"x".repeat(128)));
        for bad in ["", "a b", "a\0", "\u{131}", &"x".repeat(129)] {
            assert!(!service::valid_lookup_id(bad), "{bad:?}");
        }
        let ids_of = |n: usize| vec!["a".to_string(); n];
        assert!(service::check_lookup(&ids_of(500), "message_ids", 500).is_ok());
        assert!(service::check_lookup(&ids_of(501), "message_ids", 500).is_err());
        assert!(service::check_lookup(&ids(&["a", "a b"]), "message_ids", 500).is_err());
        for (body, want) in [
            (r#"{"group_ids":["a","b"]}"#, Some(ids(&["a", "b"]))),
            (r#"{"group_ids":null}"#, Some(Vec::new())),
            ("{}", Some(Vec::new())),
            ("", None),
            (r#"{"group_ids":"a"}"#, None),
            (r#"{"group_ids":[1]}"#, None),
            (r#"{"group_ids":[],"x":1}"#, None),
            (r#"{"group_ids":[]} {}"#, None),
        ] {
            assert_eq!(
                service::decode_ids(body.as_bytes(), "group_ids"),
                want,
                "{body}"
            );
        }
    }
}
