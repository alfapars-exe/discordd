//! messageService: the history reads, Create, Update and Delete, with the
//! mention, role-mention and inbox rules of message_mentions.go.
use crate::logx::err_text;

use super::repo::{self, NewNotification};
use super::{Message, Messages, MessagesResult, internal, page_json};
use crate::gojson::{self, Value};
use crate::goresp::{GoError, Sentinel};
use crate::gotime;
use crate::servers::perm;
use crate::servers::repo::{Channel, channel_by_id, roles_by_server};
use regex::Regex;
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use std::collections::HashSet;
use std::sync::LazyLock;

/// models.MaxMessageLength.
const MAX_MESSAGE_LENGTH: usize = 999;
const MAX_E2EE_MENTIONS: usize = 50;
/// The context of CompleteChannelSend and AttachmentOutcome
/// (server/handlers/message.go:330,352).
const PERSIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const NOTIFICATION_PREVIEW_MAX_RUNES: usize = 120;

static USER_MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<@([a-z0-9]+)>").unwrap());
static ROLE_MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<@&([a-z0-9]+)>").unwrap());
static E2EE_MENTION_ID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z0-9]{1,32}$").unwrap());

/// models.PermCanReadChannel.
pub fn can_read(p: i64) -> bool {
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

fn has(p: i64, name: &str) -> bool {
    perm::has(p, perm::bit(name).unwrap_or(0))
}

fn bad_request(detail: impl Into<String>) -> GoError {
    GoError::new(Sentinel::BadRequest, detail)
}

fn forbidden(detail: &str) -> GoError {
    GoError::new(Sentinel::Forbidden, detail)
}

/// resolveChannelInServer.
pub async fn channel_in_server(
    conn: &mut PgConnection,
    server: &str,
    channel: &str,
) -> MessagesResult<Channel> {
    let c = channel_by_id(conn, channel)
        .await
        .map_err(|e| internal("failed to get channel", e))?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
    if c.server_id != server {
        return Err(GoError::new(Sentinel::NotFound, "channel not found"));
    }
    Ok(c)
}

/// ResolveChannelPermissions wrapped as the service wraps it.
async fn channel_perms(conn: &mut PgConnection, user: &str, channel: &str) -> MessagesResult<i64> {
    crate::permcache::channel(conn, user, channel)
        .await
        .map_err(|e| internal("failed to resolve channel permissions", e))
}

/// strings.TrimSpace.
fn trim_space(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

/// json.Encoder with SetEscapeHTML(false): only U+2028 and U+2029 escaped.
fn json_string_no_html(s: &str) -> String {
    serde_json::to_string(s)
        .expect("string")
        .replace('\u{2028}', "\\u2028")
        .replace('\u{2029}', "\\u2029")
}

/// models.CreateMessageRequest.
#[derive(Debug, Clone, Default)]
pub struct CreateRequest {
    pub client_message_id: String,
    pub content: String,
    pub reply_to_id: Option<String>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub request_hash: String,
    pub has_files: bool,
    /// The raw names of the multipart files, one attachment slot each.
    pub file_names: Vec<String>,
}

impl CreateRequest {
    /// json.Marshal(req): struct order, omitempty, HTML escaping.
    pub fn marshal(&self) -> String {
        let mut o = crate::goresp::Obj::new();
        if !self.client_message_id.is_empty() {
            o = o.str("client_message_id", &self.client_message_id);
        }
        o = o.str("content", &self.content);
        if let Some(r) = &self.reply_to_id {
            o = o.str("reply_to_id", r);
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

    /// The handler's request hash: sha256 of the marshalled request.
    pub fn hash(&self) -> String {
        hex(&Sha256::digest(self.marshal().as_bytes()))
    }

    /// CreateMessageRequest.Validate.
    fn validate(&mut self) -> Result<(), String> {
        if self.client_message_id.len() > 128 || self.client_message_id.contains(['\r', '\n', '\0'])
        {
            return Err("invalid client_message_id".into());
        }
        self.content = trim_space(&self.content);
        let len = self.content.chars().count();
        if self.encryption_version == 1 {
            if self.ciphertext.as_deref().unwrap_or("").is_empty() {
                return Err("ciphertext is required for encrypted messages".into());
            }
            if self.sender_device_id.as_deref().unwrap_or("").is_empty() {
                return Err("sender_device_id is required for encrypted messages".into());
            }
            return Ok(());
        }
        if self.has_files && len == 0 {
            return Ok(());
        }
        content_length(len)
    }
}

fn content_length(len: usize) -> Result<(), String> {
    if len < 1 {
        return Err("message content is required".into());
    }
    if len > MAX_MESSAGE_LENGTH {
        return Err(format!(
            "message content must be at most {MAX_MESSAGE_LENGTH} characters"
        ));
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// models.UpdateMessageRequest.
#[derive(Debug, Clone, Default)]
pub struct UpdateRequest {
    pub content: String,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
}

impl UpdateRequest {
    fn validate(&mut self) -> Result<(), String> {
        if self.encryption_version == 1 {
            if self.ciphertext.as_deref().unwrap_or("").is_empty() {
                return Err("ciphertext is required for encrypted messages".into());
            }
            return Ok(());
        }
        self.content = trim_space(&self.content);
        content_length(self.content.chars().count())
    }
}

/// The ?before= | ?around= | ?after= selector.
pub enum Cursor {
    Before(String),
    Around(String),
    After(String),
}

/// notificationPreview: at most 120 runes with the ellipsis, None if empty.
fn notification_preview(content: &str) -> Option<String> {
    let cleaned = trim_space(&content.replace(['\r', '\n'], " "));
    if cleaned.is_empty() {
        return None;
    }
    let runes: Vec<char> = cleaned.chars().collect();
    if runes.len() > NOTIFICATION_PREVIEW_MAX_RUNES {
        let mut s: String = runes[..NOTIFICATION_PREVIEW_MAX_RUNES - 1].iter().collect();
        s.push('…');
        return Some(s);
    }
    Some(cleaned)
}

/// messagePreview: newlines to spaces, 80 runes then an ellipsis.
fn message_preview(content: &str) -> String {
    let cleaned = content.replace(['\r', '\n'], " ");
    let runes: Vec<char> = cleaned.chars().collect();
    if runes.len() > 80 {
        let mut s: String = runes[..80].iter().collect();
        s.push('…');
        return s;
    }
    cleaned
}

/// The mention_user_ids of an E2EE message's metadata as json.Unmarshal
/// reads them; any decode or type error means none.
fn metadata_mention_ids(metadata: &str) -> Vec<String> {
    let Some(doc) = gojson::parse_document(metadata.as_bytes()) else {
        return Vec::new();
    };
    let members = match doc {
        Value::Null => return Vec::new(),
        Value::Object(m) => m,
        _ => return Vec::new(),
    };
    let mut ids: Vec<String> = Vec::new();
    let mut failed = false;
    for (key, value) in members {
        if gojson::field_index(&["mention_user_ids"], &key).is_none() {
            continue;
        }
        match value {
            Value::Null => ids = Vec::new(),
            Value::Array(items) => {
                ids = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Str(s) => ids.push(s),
                        Value::Null => ids.push(String::new()),
                        _ => failed = true,
                    }
                }
            }
            _ => failed = true,
        }
    }
    if failed { Vec::new() } else { ids }
}

async fn user_exists(conn: &mut PgConnection, id: &str) -> bool {
    matches!(crate::auth::repo::user_by_id(conn, id).await, Ok(Some(_)))
}

/// extractMentions.
async fn extract_mentions(conn: &mut PgConnection, content: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for cap in USER_MENTION.captures_iter(content) {
        let id = cap[1].to_string();
        if !seen.insert(id.clone()) {
            continue;
        }
        if user_exists(conn, &id).await {
            out.push(id);
        }
    }
    out
}

/// extractMentionsFromMetadata.
async fn extract_metadata_mentions(conn: &mut PgConnection, metadata: Option<&str>) -> Vec<String> {
    let Some(metadata) = metadata.filter(|m| !m.is_empty()) else {
        return Vec::new();
    };
    let mut ids = metadata_mention_ids(metadata);
    ids.truncate(MAX_E2EE_MENTIONS);
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.contains(&id) || !E2EE_MENTION_ID.is_match(&id) {
            continue;
        }
        seen.insert(id.clone());
        if user_exists(conn, &id).await {
            out.push(id);
        }
    }
    out
}

/// extractRoleMentions: the server's mentionable roles named in content.
async fn extract_role_mentions(
    conn: &mut PgConnection,
    content: &str,
    server: &str,
) -> Vec<String> {
    if server.is_empty() {
        return Vec::new();
    }
    let caps: Vec<String> = ROLE_MENTION
        .captures_iter(content)
        .map(|c| c[1].to_string())
        .collect();
    if caps.is_empty() {
        return Vec::new();
    }
    let Ok(roles) = roles_by_server(conn, server).await else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in caps {
        if !seen.insert(id.clone()) {
            continue;
        }
        if roles.iter().any(|r| r.id == id && r.mentionable) {
            out.push(id);
        }
    }
    out
}

impl Messages {
    /// checkHistoryRead.
    async fn check_read(
        &self,
        conn: &mut PgConnection,
        server: &str,
        channel: &str,
        user: &str,
    ) -> MessagesResult<()> {
        channel_in_server(conn, server, channel).await?;
        if !can_read(channel_perms(conn, user, channel).await?) {
            return Err(forbidden(
                "missing read messages permission for this channel",
            ));
        }
        Ok(())
    }

    /// GetByChannelID, GetAround and GetAfter.
    pub async fn list(
        &self,
        server: &str,
        channel: &str,
        user: &str,
        cursor: Cursor,
        limit: i64,
    ) -> MessagesResult<String> {
        self.list_on(None, server, channel, user, cursor, limit)
            .await
    }

    /// `list` on the gates' connection when the request brought one. Every
    /// read below runs on `conn`; nothing here may check out a second
    /// connection while it is held.
    pub async fn list_on(
        &self,
        held: Option<crate::db::Conn>,
        server: &str,
        channel: &str,
        user: &str,
        cursor: Cursor,
        limit: i64,
    ) -> MessagesResult<String> {
        let mut conn = crate::db::held_or_acquire(&self.pool, held)
            .await
            .map_err(|e| internal("acquire", e))?;
        self.check_read(&mut conn, server, channel, user).await?;
        let limit = if limit <= 0 || limit > 100 { 50 } else { limit };
        let db = |e: sqlx::Error| internal("failed to get messages", e);
        let (messages, has_more, has_more_after) = match cursor {
            Cursor::Before(before) => {
                let mut rows = repo::history_before(&mut conn, channel, &before, limit + 1)
                    .await
                    .map_err(db)?;
                let more = rows.len() as i64 > limit;
                rows.truncate(limit as usize);
                rows.reverse();
                (rows, more, false)
            }
            Cursor::After(after) => {
                self.anchor(&mut conn, channel, &after).await?;
                let mut rows = repo::history_after(&mut conn, channel, &after, limit + 1)
                    .await
                    .map_err(db)?;
                let more = rows.len() as i64 > limit;
                rows.truncate(limit as usize);
                (rows, false, more)
            }
            Cursor::Around(anchor) => {
                self.anchor(&mut conn, channel, &anchor).await?;
                let half = limit / 2;
                let mut older = repo::history_upto(&mut conn, channel, &anchor, half + 2)
                    .await
                    .map_err(db)?;
                let before = older.len() as i64 > half + 1;
                older.truncate((half + 1) as usize);
                // GetByChannelIDAfter, anchor check included.
                self.anchor(&mut conn, channel, &anchor).await?;
                let mut newer = repo::history_after(&mut conn, channel, &anchor, half + 1)
                    .await
                    .map_err(db)?;
                let after = newer.len() as i64 > half;
                newer.truncate(half as usize);
                older.reverse();
                older.extend(newer);
                (older, before, after)
            }
        };
        let messages = hydrate(&mut conn, messages).await?;
        Ok(page_json(&messages, has_more, has_more_after))
    }

    async fn anchor(&self, conn: &mut PgConnection, channel: &str, id: &str) -> MessagesResult<()> {
        match repo::anchor_exists(conn, channel, id).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(GoError::new(Sentinel::NotFound, "anchor message not found")),
            Err(e) => Err(internal("failed to resolve anchor message", e)),
        }
    }

    /// buildMessageNotifications.
    async fn build_notifications(
        &self,
        conn: &mut PgConnection,
        channel: &Channel,
        author: &str,
        req: &CreateRequest,
        mentioned: &[String],
        reply_target: &str,
    ) -> Vec<NewNotification> {
        let mut targets: Vec<(String, &'static str)> = Vec::new();
        let mut set = HashSet::new();
        for id in mentioned {
            if id == author {
                continue;
            }
            set.insert(id.as_str());
            targets.push((id.clone(), "mention"));
        }
        if !reply_target.is_empty() && reply_target != author && !set.contains(reply_target) {
            targets.push((reply_target.to_string(), "reply"));
        }
        if targets.is_empty() {
            return Vec::new();
        }
        let preview = if req.encryption_version == 0 {
            notification_preview(&req.content)
        } else {
            None
        };
        let payload = format!(
            "{{\"preview\":{},\"channel_name\":{}}}",
            preview
                .as_deref()
                .map_or("null".to_string(), json_string_no_html),
            json_string_no_html(&channel.name)
        );
        let server_id = (!channel.server_id.is_empty()).then(|| channel.server_id.clone());
        let mut out = Vec::new();
        for (user, kind) in targets {
            match crate::permcache::channel(conn, &user, &channel.id).await {
                Err(e) => {
                    eprintln!(
                        "WARN service.message notification target permission resolve failed, skipping user_id={user} channel_id={} err={e}",
                        channel.id
                    );
                    crate::logx::Rec::warn(
                        "service.message",
                        "notification target permission resolve failed, skipping",
                    )
                    .str("user_id", &user)
                    .str("channel_id", &channel.id)
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                    continue;
                }
                Ok(p) if !can_read(p) => continue,
                Ok(_) => {}
            }
            out.push(NewNotification {
                user_id: user,
                kind,
                actor_id: author.to_string(),
                server_id: server_id.clone(),
                channel_id: channel.id.clone(),
                payload: payload.clone(),
            });
        }
        out
    }

    /// The timeout gate of Create and Update.
    async fn check_timeout(
        &self,
        conn: &mut PgConnection,
        channel: &Channel,
        user: &str,
    ) -> MessagesResult<()> {
        if channel.server_id.is_empty() {
            return Ok(());
        }
        let active = repo::timeout_active(conn, &channel.server_id, user)
            .await
            .map_err(|e| internal("check timeout: check member_timeout active", e))?;
        if active {
            return Err(forbidden("you are timed out on this server"));
        }
        Ok(())
    }

    /// messageService.Create. The bool is Replayed: an earlier send with
    /// the same client_message_id and request.
    ///
    /// One checkout serves the whole send: the checks, the transaction and
    /// the reads after the commit run on `conn`, in Go's statement order.
    /// Go checks out per statement at no cost on release; sqlx pings on
    /// every release, so three checkouts here were two more round trips and
    /// two more waits for a pool slot. Nothing below waits on anything but
    /// the database while `conn` is held, and nothing checks out a second
    /// connection.
    pub async fn create(
        &self,
        server: &str,
        channel_id: &str,
        user: &str,
        mut req: CreateRequest,
    ) -> MessagesResult<(Message, bool)> {
        req.validate().map_err(bad_request)?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        let channel = channel_in_server(&mut conn, server, channel_id).await?;
        if channel.kind == "thread" && channel.archived_at.is_some() {
            return Err(forbidden("archived threads are read-only"));
        }
        self.check_timeout(&mut conn, &channel, user).await?;
        let p = channel_perms(&mut conn, user, channel_id).await?;
        if !has(p, "PermViewChannel") || !has(p, "PermSendMessages") {
            return Err(forbidden(
                "missing send messages permission for this channel",
            ));
        }
        let mut message = Message {
            id: crate::auth::repo::random_hex(8),
            channel_id: channel_id.to_string(),
            user_id: user.to_string(),
            encryption_version: req.encryption_version,
            ciphertext: req.ciphertext.clone(),
            sender_device_id: req.sender_device_id.clone(),
            e2ee_metadata: req.e2ee_metadata.clone(),
            ..Default::default()
        };
        if req.encryption_version == 0 {
            message.content = Some(req.content.clone());
        }
        let mut reply_target = String::new();
        if let Some(reply) = req.reply_to_id.clone().filter(|r| !r.is_empty()) {
            let target = match repo::message_by_id(&mut conn, &reply).await {
                Ok(Some(m)) => m,
                _ => return Err(bad_request("referenced message not found")),
            };
            if target.channel_id != channel_id {
                return Err(bad_request(
                    "cannot reply to a message in a different channel",
                ));
            }
            message.reply_to_id = Some(reply);
            reply_target = target.user_id;
        }
        let (mentioned, role_mentions) = if req.encryption_version == 0 {
            (
                extract_mentions(&mut conn, &req.content).await,
                extract_role_mentions(&mut conn, &req.content, &channel.server_id).await,
            )
        } else {
            (
                extract_metadata_mentions(&mut conn, req.e2ee_metadata.as_deref()).await,
                Vec::new(),
            )
        };
        let notifications = self
            .build_notifications(&mut conn, &channel, user, &req, &mentioned, &reply_target)
            .await;
        let author = match crate::auth::repo::user_by_id(&mut conn, user).await {
            Ok(Some(u)) => u,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get message author: not found",
                ));
            }
            Err(e) => return Err(internal("failed to get message author", e)),
        };
        message.author = Some(super::PublicUser::from_user(&author));
        if req.request_hash.is_empty() {
            req.request_hash = req.hash();
        }

        let mut tx = sqlx::Connection::begin(&mut *conn)
            .await
            .map_err(|e| internal("failed to begin transaction", e))?;
        let replay = match claim_send(&mut tx, channel_id, user, &req).await? {
            Some(id) => Some(id),
            None => {
                self.write_create(
                    &mut tx,
                    &mut message,
                    &channel,
                    &req,
                    &mentioned,
                    &role_mentions,
                    &notifications,
                )
                .await?;
                None
            }
        };
        tx.commit()
            .await
            .map_err(|e| internal("failed to commit transaction", e))?;
        if !req.has_files {
            self.wake_delivery();
        }
        if let Some(id) = replay {
            let existing = match repo::message_by_id(&mut conn, &id).await {
                Ok(Some(m)) => m,
                Ok(None) => return Err(GoError::bare(Sentinel::NotFound)),
                Err(e) => return Err(internal("failed to get message by id", e)),
            };
            let mut hydrated = hydrate(&mut conn, vec![existing]).await?;
            let mut existing = hydrated.remove(0);
            existing.client_message_id = req.client_message_id.clone();
            return Ok((existing, true));
        }
        message.client_message_id = req.client_message_id.clone();
        message.mentions = Some(mentioned);
        message.role_mentions = Some(role_mentions);
        message.reactions = Some(Vec::new());
        if let Some(reply) = message.reply_to_id.clone()
            && let Ok(Some(r)) = repo::message_by_id(&mut conn, &reply).await
        {
            message.referenced_message = Some(super::Reference {
                id: r.id,
                author: r.author,
                content: r.content,
            });
        }
        Ok((message, false))
    }

    /// The write set of Create inside its transaction.
    #[allow(clippy::too_many_arguments)]
    async fn write_create(
        &self,
        tx: &mut PgConnection,
        message: &mut Message,
        channel: &Channel,
        req: &CreateRequest,
        mentioned: &[String],
        role_mentions: &[String],
        notifications: &[NewNotification],
    ) -> MessagesResult<()> {
        repo::insert_message(tx, message)
            .await
            .map_err(|e| internal("failed to create message", e))?;
        repo::save_pairs(tx, repo::SAVE_MENTIONS, &message.id, mentioned)
            .await
            .map_err(|e| internal("failed to save mentions", e))?;
        repo::save_pairs(tx, repo::SAVE_ROLE_MENTIONS, &message.id, role_mentions)
            .await
            .map_err(|e| internal("failed to save role mentions", e))?;
        for n in notifications {
            repo::insert_notification(tx, n, &message.id)
                .await
                .map_err(|e| internal(&format!("failed to create {} notification", n.kind), e))?;
        }
        if !channel.server_id.is_empty() {
            repo::enqueue_notification_job(
                tx,
                &message.id,
                &channel.server_id,
                &channel.id,
                &message.user_id,
            )
            .await
            .map_err(|e| internal("failed to enqueue channel message notifications", e))?;
        }
        if !req.client_message_id.is_empty() {
            sqlx::query("UPDATE channel_send_operations SET message_id=$1 WHERE user_id=$2 AND channel_id=$3 AND client_message_id=$4")
                .bind(&message.id)
                .bind(&message.user_id)
                .bind(&message.channel_id)
                .bind(&req.client_message_id)
                .execute(&mut *tx)
                .await
                .map_err(|e| internal("record send operation", e))?;
        }
        for (index, name) in req.file_names.iter().enumerate() {
            sqlx::query(
                "INSERT INTO channel_attachment_jobs(message_id,file_index,filename) VALUES($1,$2,$3)",
            )
            .bind(&message.id)
            .bind(index as i32)
            .bind(name)
            .execute(&mut *tx)
            .await
            .map_err(|e| internal("insert attachment job", e))?;
        }
        let seq: Option<i64> =
            sqlx::query_scalar("SELECT source_sequence FROM messages WHERE id=$1")
                .bind(&message.id)
                .fetch_one(&mut *tx)
                .await
                .map_err(|e| internal("read source sequence", e))?;
        message.source_sequence = seq.ok_or_else(|| internal("read source sequence", "NULL"))?;
        if !req.has_files {
            // No index has message_id, and the table keeps seven days of
            // events. This transaction's rows cannot be published yet, so
            // `published_at IS NULL` finds the same ones through the partial
            // index of pending events; Go reads the whole table.
            sqlx::query("UPDATE channel_delivery_outbox SET ready=TRUE WHERE message_id=$1 AND published_at IS NULL")
                .bind(&message.id)
                .execute(&mut *tx)
                .await
                .map_err(|e| internal("ready outbox", e))?;
        }
        Ok(())
    }

    /// CompleteChannelSend: unfinished attachment slots fail, the outbox row
    /// becomes ready, then the slots are read onto the message. Errors are
    /// only logged ("deferred to recovery").
    pub async fn complete_send(&self, m: &mut Message) {
        let work = async {
            let mut tx = self.pool.begin().await?;
            sqlx::query("UPDATE channel_attachment_jobs SET status='failed',error='attachment preparation interrupted',updated_at=CURRENT_TIMESTAMP WHERE message_id=$1 AND status='preparing'")
                .bind(&m.id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE channel_delivery_outbox SET ready=TRUE WHERE message_id=$1 AND NOT ready AND published_at IS NULL",
            )
            .bind(&m.id)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            self.wake_delivery();
            let mut conn = self.pool.acquire().await?;
            load_attachment_states(&mut conn, m).await
        };
        let result = crate::db::within(PERSIST_TIMEOUT, sqlx::Error::PoolTimedOut, work).await;
        if result.is_err() {
            eprintln!("ERROR channel send completion deferred to recovery");
            crate::logx::Rec::bare(
                crate::admin::applog::Level::Error,
                "channel send completion deferred to recovery",
            )
            .forward();
        }
    }

    /// UploadService.Upload for a channel send: the file through
    /// uploads::storage, then its attachments row with the slot index.
    /// Err is the failure text the response and the slot carry.
    pub async fn store_attachment(
        &self,
        message_id: &str,
        index: usize,
        part: &crate::uploads::multipart::FilePart,
        encrypted: bool,
    ) -> Result<super::Attachment, String> {
        let stored = match crate::uploads::storage::store(
            &self.upload_dir,
            part,
            self.max_upload,
            encrypted,
        )
        .await
        {
            Ok(s) => s,
            Err(e) if e.sentinel == Sentinel::BadRequest => return Err(e.message()),
            Err(e) => {
                eprintln!("WARN message attachment upload failed err={}", e.message());
                crate::logx::Rec::bare(
                    crate::admin::applog::Level::Warn,
                    "message attachment upload failed",
                )
                .err("err", &e.message())
                .ctx()
                .forward();
                return Err("upload failed".into());
            }
        };
        let id = crate::auth::repo::random_hex(8);
        let row: Result<i64, sqlx::Error> = async {
            let mut conn = self.pool.acquire().await?;
            sqlx::query(
                "INSERT INTO attachments(id,message_id,filename,file_url,file_size,mime_type,channel_file_index) VALUES($1,$2,$3,$4,$5,$6,$7)",
            )
            .bind(&id)
            .bind(message_id)
            .bind(&stored.filename)
            .bind(&stored.file_url)
            .bind(stored.file_size)
            .bind(&stored.mime_type)
            .bind(index as i32)
            .execute(&mut *conn)
            .await?;
            // Go ignores this read's error and keeps the zero time.
            Ok(sqlx::query_scalar::<_, i64>(concat!(
                "SELECT ",
                crate::epoch_micros!("created_at"),
                " FROM attachments WHERE id=$1"
            ))
            .bind(&id)
            .fetch_one(&mut *conn)
            .await
            .unwrap_or(GO_ZERO_MICROS))
        }
        .await;
        match row {
            Ok(created_at) => Ok(super::Attachment {
                preparation_index: Some(index as i32),
                id,
                message_id: message_id.to_string(),
                filename: stored.filename,
                file_url: stored.file_url,
                file_size: Some(stored.file_size),
                mime_type: Some(stored.mime_type),
                created_at,
            }),
            Err(e) => {
                crate::uploads::storage::discard(&self.upload_dir, &stored).await;
                eprintln!(
                    "WARN message attachment upload failed err=failed to create attachment record: {e}"
                );
                crate::logx::Rec::bare(
                    crate::admin::applog::Level::Warn,
                    "message attachment upload failed",
                )
                .err(
                    "err",
                    &format!(
                        "failed to create attachment record: {}",
                        crate::logx::err_text(&e)
                    ),
                )
                .ctx()
                .forward();
                Err("upload failed".into())
            }
        }
    }

    /// AttachmentOutcome: the slot becomes ready (with its row) or failed.
    /// Errors are only logged.
    pub async fn attachment_outcome(
        &self,
        id: &str,
        index: usize,
        attachment: Option<&super::Attachment>,
        failure: &str,
    ) {
        let status = if attachment.is_some() {
            "ready"
        } else {
            "failed"
        };
        let work = sqlx::query("UPDATE channel_attachment_jobs SET status=$1,attachment_id=$2,error=$3,updated_at=CURRENT_TIMESTAMP WHERE message_id=$4 AND file_index=$5 AND status='preparing'")
            .bind(status)
            .bind(attachment.map(|a| a.id.as_str()))
            .bind(failure)
            .bind(id)
            .bind(index as i32)
            .execute(&self.pool);
        let result = crate::db::within(PERSIST_TIMEOUT, sqlx::Error::PoolTimedOut, work).await;
        if result.is_err() {
            eprintln!("ERROR channel attachment state persistence failed");
            crate::logx::Rec::bare(
                crate::admin::applog::Level::Error,
                "channel attachment state persistence failed",
            )
            .forward();
        }
    }

    /// KeepChannelSendAlive: refreshes the preparing slots every 10 seconds
    /// until the returned guard drops.
    pub fn keep_send_alive(&self, id: &str) -> SendAlive {
        let pool = self.pool.clone();
        let id = id.to_string();
        SendAlive(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(10));
            ticker.tick().await;
            loop {
                ticker.tick().await;
                let refresh = tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    sqlx::query("UPDATE channel_attachment_jobs SET updated_at=CURRENT_TIMESTAMP WHERE message_id=$1 AND status='preparing'")
                        .bind(&id)
                        .execute(&pool),
                )
                .await;
                if !matches!(refresh, Ok(Ok(_))) {
                    eprintln!("WARN channel preparation heartbeat failed");
                    crate::logx::Rec::warn(
                        "service.message",
                        "channel preparation heartbeat failed",
                    )
                    .forward();
                }
            }
        }))
    }

    /// messageService.Update.
    pub async fn update(
        &self,
        server: &str,
        id: &str,
        user: &str,
        mut req: UpdateRequest,
    ) -> MessagesResult<String> {
        req.validate().map_err(bad_request)?;
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        let mut message = match repo::message_by_id(&mut conn, id).await {
            Ok(Some(m)) => m,
            Ok(None) => return Err(GoError::bare(Sentinel::NotFound)),
            Err(e) => return Err(internal("failed to get message by id", e)),
        };
        if message.user_id != user {
            return Err(forbidden("you can only edit your own messages"));
        }
        let channel = channel_in_server(&mut conn, server, &message.channel_id).await?;
        self.check_timeout(&mut conn, &channel, user).await?;
        if !can_read(channel_perms(&mut conn, user, &message.channel_id).await?) {
            return Err(forbidden(
                "missing read messages permission for this channel",
            ));
        }
        if req.encryption_version != message.encryption_version {
            return Err(bad_request(format!(
                "cannot change encryption_version on edit (stored={}, requested={})",
                message.encryption_version, req.encryption_version
            )));
        }
        if req.encryption_version == 1 {
            message.ciphertext = req.ciphertext.clone();
            message.sender_device_id = req.sender_device_id.clone();
            message.e2ee_metadata = req.e2ee_metadata.clone();
            message.content = None;
        } else {
            message.content = Some(req.content.clone());
        }
        message.attachments = repo::attachments_by_message(&mut conn, id)
            .await
            .map_err(|e| internal("failed to get attachments", e))?;
        let (mentions, roles) = if req.encryption_version == 0 {
            (
                extract_mentions(&mut conn, &req.content).await,
                Some(extract_role_mentions(&mut conn, &req.content, &channel.server_id).await),
            )
        } else {
            (
                extract_metadata_mentions(&mut conn, req.e2ee_metadata.as_deref()).await,
                None,
            )
        };
        drop(conn);
        // time.Now(): stored to the microsecond, answered to the nanosecond.
        let now = gotime::now_nanos();
        let stored = gotime::rfc3339_nano(now.div_euclid(1000) as i64);
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| internal("failed to begin transaction", e))?;
        let found = repo::update_message(&mut tx, &message, &stored)
            .await
            .map_err(|e| internal("failed to update message", e))?;
        if !found {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let fail = |e: sqlx::Error| internal("update mentions", e);
        repo::delete_mentions(&mut tx, id).await.map_err(fail)?;
        repo::delete_role_mentions(&mut tx, id)
            .await
            .map_err(fail)?;
        repo::save_pairs(&mut tx, repo::SAVE_MENTIONS, id, &mentions)
            .await
            .map_err(fail)?;
        repo::save_pairs(
            &mut tx,
            repo::SAVE_ROLE_MENTIONS,
            id,
            roles.as_deref().unwrap_or(&[]),
        )
        .await
        .map_err(fail)?;
        tx.commit()
            .await
            .map_err(|e| internal("failed to commit transaction", e))?;
        // The in-memory time.Now(): Go prints it in the process's zone.
        message.edited_at = Some(format!("\"{}\"", crate::localtime::rfc3339_nano(now)));
        message.mentions = Some(mentions);
        self.wake_delivery();
        message.role_mentions = roles;
        Ok(message.to_json())
    }

    /// messageService.Delete.
    pub async fn delete(&self, server: &str, id: &str, user: &str) -> MessagesResult<()> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))?;
        let message = match repo::message_by_id(&mut conn, id).await {
            Ok(Some(m)) => m,
            Ok(None) => return Err(GoError::bare(Sentinel::NotFound)),
            Err(e) => return Err(internal("failed to get message by id", e)),
        };
        let channel = channel_in_server(&mut conn, server, &message.channel_id).await?;
        let moderator = message.user_id != user;
        if moderator {
            let p = crate::permcache::channel(&mut conn, user, &message.channel_id)
                .await
                .map_err(|e| internal("resolve channel permissions", e))?;
            if !can_read(p) || !has(p, "PermManageMessages") {
                return Err(forbidden("you can only delete your own messages"));
            }
        }
        let attachments = match repo::attachments_by_message(&mut conn, id).await {
            Ok(a) => a,
            Err(e) => {
                eprintln!(
                    "ERROR service.message failed to fetch attachments before message delete message_id={id} err={e}"
                );
                crate::logx::Rec::error(
                    "service.message",
                    "failed to fetch attachments before message delete",
                )
                .str("message_id", id)
                .err("err", &crate::logx::err_text(&e))
                .forward();
                Vec::new()
            }
        };
        drop(conn);
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| internal("failed to begin transaction", e))?;
        let fail = |e: sqlx::Error| internal("delete message", e);
        repo::delete_mentions(&mut tx, id).await.map_err(fail)?;
        repo::delete_role_mentions(&mut tx, id)
            .await
            .map_err(fail)?;
        repo::delete_notifications(&mut tx, id)
            .await
            .map_err(|e| internal("delete message", e))?;
        let found = repo::delete_message(&mut tx, id)
            .await
            .map_err(|e| internal("delete message", e))?;
        if !found {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        tx.commit()
            .await
            .map_err(|e| internal("failed to commit transaction", e))?;
        self.wake_delivery();
        if !attachments.is_empty() {
            let urls: Vec<String> = attachments.into_iter().map(|a| a.file_url).collect();
            crate::uploads::remove_files_by_url(&self.upload_dir, &urls).await;
        }
        if moderator && !server.is_empty() {
            let preview = message_preview(message.content.as_deref().unwrap_or(""));
            eprintln!(
                "INFO service.message audit event emitted event_type=message_delete server_id={server}"
            );
            self.audit.write(crate::audit::Entry {
                server_id: server.to_string(),
                actor_user_id: Some(user.to_string()),
                target_user_id: Some(message.user_id.clone()),
                event_type: "message_delete",
                metadata: format!(
                    "{{\"channel_name\":{},\"content_preview\":{}}}",
                    crate::social::go_quote(&channel.name),
                    crate::social::go_quote(&preview)
                ),
                ..Default::default()
            });
        }
        Ok(())
    }
}

/// claimChannelSend: None to send, Some(id) to replay an earlier send.
async fn claim_send(
    tx: &mut PgConnection,
    channel: &str,
    user: &str,
    req: &CreateRequest,
) -> MessagesResult<Option<String>> {
    if req.client_message_id.is_empty() {
        return Ok(None);
    }
    let fail = |e: sqlx::Error| internal("claim channel send", e);
    let done = sqlx::query("INSERT INTO channel_send_operations(user_id,channel_id,client_message_id,request_hash) VALUES($1,$2,$3,$4) ON CONFLICT DO NOTHING")
        .bind(user)
        .bind(channel)
        .bind(&req.client_message_id)
        .bind(&req.request_hash)
        .execute(&mut *tx)
        .await
        .map_err(fail)?;
    if done.rows_affected() == 1 {
        return Ok(None);
    }
    let row: (String, Option<String>) = sqlx::query_as("SELECT request_hash,message_id FROM channel_send_operations WHERE user_id=$1 AND channel_id=$2 AND client_message_id=$3")
        .bind(user)
        .bind(channel)
        .bind(&req.client_message_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(fail)?;
    if row.0 != req.request_hash {
        return Err(GoError::new(
            Sentinel::Conflict,
            "client_message_id already used for another request",
        ));
    }
    match row.1 {
        None => Err(GoError::bare(Sentinel::Conflict)),
        Some(id) => Ok(Some(id)),
    }
}

/// hydrateMessages: attachments, mentions, role mentions and reactions in
/// batches, every list non-nil, then the delivery metadata.
pub async fn hydrate(
    conn: &mut PgConnection,
    mut messages: Vec<Message>,
) -> MessagesResult<Vec<Message>> {
    if messages.is_empty() {
        return Ok(messages);
    }
    let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
    let attachments = repo::attachments_by_messages(conn, &ids)
        .await
        .map_err(|e| internal("failed to get attachments", e))?;
    let mut mentions = repo::mentions_by_messages(conn, &ids)
        .await
        .map_err(|e| internal("failed to get mentions", e))?;
    let mut reactions = repo::reactions_by_messages(conn, &ids)
        .await
        .map_err(|e| internal("failed to get reactions", e))?;
    let mut roles = repo::role_mentions_by_messages(conn, &ids)
        .await
        .map_err(|e| internal("failed to get role mentions", e))?;
    for m in &mut messages {
        m.attachments = attachments
            .iter()
            .filter(|a| a.message_id == m.id)
            .cloned()
            .collect();
        m.mentions = Some(mentions.remove(&m.id).unwrap_or_default());
        m.role_mentions = Some(roles.remove(&m.id).unwrap_or_default());
        m.reactions = Some(reactions.remove(&m.id).unwrap_or_default());
    }
    let meta = repo::delivery_metadata(conn, &ids)
        .await
        .map_err(|e| internal("delivery metadata", e))?;
    for (id, seq, server) in meta {
        // A missing id lands on position 0, as Go's map lookup does.
        let i = messages.iter().position(|m| m.id == id).unwrap_or(0);
        messages[i].source_sequence = seq;
        messages[i].server_id = server;
    }
    let states = repo::attachment_states_by_messages(conn, &ids)
        .await
        .map_err(|e| internal("attachment states", e))?;
    for (id, state, attachment) in states {
        let i = messages.iter().position(|m| m.id == id).unwrap_or(0);
        apply_preparation_index(&mut messages[i], state.index, attachment.as_deref());
        messages[i].attachment_states.push(state);
    }
    Ok(messages)
}

/// applyAttachmentPreparationIndex.
fn apply_preparation_index(m: &mut Message, index: i32, attachment: Option<&str>) {
    let Some(attachment) = attachment else {
        return;
    };
    for a in &mut m.attachments {
        if a.id == attachment {
            a.preparation_index = Some(index);
        }
    }
}

/// loadAttachmentStates.
pub async fn load_attachment_states(
    conn: &mut PgConnection,
    m: &mut Message,
) -> Result<(), sqlx::Error> {
    let states = repo::attachment_states(conn, &m.id).await?;
    m.attachment_states = Vec::new();
    for (state, attachment) in states {
        apply_preparation_index(m, state.index, attachment.as_deref());
        m.attachment_states.push(state);
    }
    Ok(())
}

/// A time.Time decoded from JSON and encoded again (RFC3339Nano): the
/// fraction loses its trailing zeros and a zero offset prints as Z.
pub(crate) fn reformat_time(s: &str) -> Option<String> {
    gotime::parse_rfc3339(s)?;
    let (main, zone) = if let Some(m) = s.strip_suffix('Z') {
        (m, "Z")
    } else {
        let at = s.len().checked_sub(6)?;
        let zone = &s[at..];
        (&s[..at], if &zone[1..] == "00:00" { "Z" } else { zone })
    };
    let main = match main.split_once('.') {
        Some((whole, frac)) => {
            let frac = frac.trim_end_matches('0');
            if frac.is_empty() {
                whole.to_string()
            } else {
                format!("{whole}.{frac}")
            }
        }
        None => main.to_string(),
    };
    Some(format!("{main}{zone}"))
}

/// deliveryPayload for message_create and message_update: the current row,
/// with the edited columns taken from the event's own snapshot so a replay
/// never shows a newer edit. None when the message is gone.
pub async fn hydrate_one_payload(
    conn: &mut PgConnection,
    id: &str,
    snapshot: &str,
) -> Result<Option<String>, String> {
    let mut m = match repo::message_by_id(conn, id).await {
        Ok(Some(m)) => m,
        Ok(None) => return Ok(None),
        Err(e) => return Err(err_text(&e)),
    };
    let members = match gojson::parse_document(snapshot.as_bytes()) {
        Some(Value::Object(members)) => members,
        Some(Value::Null) => Default::default(),
        _ => return Err("message snapshot".into()),
    };
    let field = |key: &str| -> Result<Option<String>, String> {
        let mut out = None;
        for (k, v) in &members {
            if gojson::field_index(&[key], k).is_some() {
                out = match v {
                    Value::Null => None,
                    Value::Str(s) => Some(s.clone()),
                    _ => return Err(format!("message snapshot {key}")),
                };
            }
        }
        Ok(out)
    };
    m.content = field("content")?;
    m.ciphertext = field("ciphertext")?;
    m.e2ee_metadata = field("e2ee_metadata")?;
    m.sender_device_id = field("sender_device_id")?;
    m.edited_at = match field("edited_at")? {
        None => None,
        Some(t) => Some(format!(
            "\"{}\"",
            reformat_time(&t).ok_or("message snapshot edited_at")?
        )),
    };
    let db = |e: sqlx::Error| err_text(&e);
    m.attachments = repo::attachments_by_message(conn, id).await.map_err(db)?;
    m.mentions = Some(repo::mentioned_user_ids(conn, id).await.map_err(db)?);
    let mut roles = repo::role_mentions_by_messages(conn, &[id.to_string()])
        .await
        .map_err(db)?;
    m.role_mentions = roles.remove(id);
    m.reactions = Some(Vec::new());
    load_attachment_states(conn, &mut m).await.map_err(db)?;
    let (seq, server) = repo::sequence_and_server(conn, id).await.map_err(db)?;
    m.source_sequence = seq;
    m.server_id = server;
    Ok(Some(m.to_json()))
}

/// The heartbeat of KeepChannelSendAlive; dropping it stops the worker.
pub struct SendAlive(tokio::task::JoinHandle<()>);

impl Drop for SendAlive {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// time.Time{} in microseconds since the Unix epoch (0001-01-01T00:00:00Z).
const GO_ZERO_MICROS: i64 = -62_135_596_800_000_000;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::goresp::json_string;

    #[test]
    fn snapshot_times_reencode_like_go() {
        assert_eq!(
            reformat_time("2026-12-19T23:54:20.270050+00:00").as_deref(),
            Some("2026-12-19T23:54:20.27005Z")
        );
        assert_eq!(
            reformat_time("2026-12-19T23:54:20+03:00").as_deref(),
            Some("2026-12-19T23:54:20+03:00")
        );
        assert_eq!(reformat_time("nope"), None);
    }

    #[test]
    fn request_hash_marshals_like_go() {
        let req = CreateRequest {
            client_message_id: "c1".into(),
            content: " hi <@a> & é ".into(),
            ..Default::default()
        };
        assert_eq!(
            req.marshal(),
            r#"{"client_message_id":"c1","content":" hi \u003c@a\u003e \u0026 é ","encryption_version":0}"#
        );
    }

    #[test]
    fn previews_cut_like_go() {
        assert_eq!(notification_preview("  \n "), None);
        assert_eq!(notification_preview("a\r\nb").as_deref(), Some("a  b"));
        let long = "é".repeat(130);
        let p = notification_preview(&long).unwrap();
        assert_eq!(p.chars().count(), 120);
        assert!(p.ends_with('…'));
        assert_eq!(message_preview(&"x".repeat(81)).chars().count(), 81);
        assert_eq!(message_preview("a\nb"), "a b");
    }

    #[test]
    fn metadata_mentions_follow_unmarshal() {
        assert_eq!(
            metadata_mention_ids(r#"{"mention_user_ids":["a","b"]}"#),
            ["a", "b"]
        );
        assert_eq!(metadata_mention_ids(r#"{"MENTION_USER_IDS":["a"]}"#), ["a"]);
        assert_eq!(
            metadata_mention_ids(r#"{"mention_user_ids":["a",null]}"#),
            ["a", ""]
        );
        assert!(metadata_mention_ids(r#"{"mention_user_ids":["a",1]}"#).is_empty());
        assert!(metadata_mention_ids(r#"{"mention_user_ids":"a"}"#).is_empty());
        assert!(metadata_mention_ids(r#"[1]"#).is_empty());
        assert!(metadata_mention_ids(r#"{"x":1} junk"#).is_empty());
        assert!(metadata_mention_ids("null").is_empty());
    }

    #[test]
    fn notification_payload_does_not_escape_html() {
        assert_eq!(
            json_string_no_html("<@a> & b\u{2028}"),
            "\"<@a> & b\\u2028\""
        );
        assert_eq!(json_string("<"), "\"\\u003c\"");
    }
}
