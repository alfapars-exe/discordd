//! services/dm_service.go, dm_channel.go, dm_self.go, dm_message.go,
//! dm_history.go, dm_request.go, dm_extras.go and server_dm_policy.go.
use crate::logx::err_text;

use super::repo::{self, Flag};
use super::{
    Channel, ChannelView, DmMessage, Dms, DmsResult, Fail, Reaction, Reference, internal,
    messages_json, page_json,
};
use crate::auth::repo::{random_hex, user_by_id};
use crate::auth::user::User;
use crate::gojson::{Value, field_index, parse_document};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::{now_nanos, rfc3339_nano};
use crate::messages::PublicUser;
use crate::messages::hubcast;
use crate::social;
use sha2::{Digest, Sha256};
use sqlx::pool::PoolConnection;
use sqlx::{Connection, PgConnection, PgPool, Postgres};
use std::collections::HashMap;

const MAX_MESSAGE_LENGTH: usize = 999;

fn forbidden(detail: &str) -> GoError {
    GoError::new(Sentinel::Forbidden, detail)
}

fn bad_request(detail: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, detail)
}

fn not_found(detail: &str) -> GoError {
    GoError::new(Sentinel::NotFound, detail)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// models.ValidGroupSendRequestID.
pub(crate) fn valid_send_key(key: &str) -> bool {
    (16..=128).contains(&key.len())
        && key
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// models.CreateDMMessageRequest.
#[derive(Debug, Clone, Default)]
pub struct SendRequest {
    /// len(UploadManifest) as a JSON body decoded it.
    pub manifest_len: usize,
    /// The digests of the staged files (idempotent multipart sends).
    pub manifest: Vec<super::uploads::Digest>,
    /// StagedAttachments: their rows are written with the message.
    pub staged: Vec<super::Attachment>,
    /// HasFiles: the multipart form carried files.
    pub has_files: bool,
    pub client_message_id: String,
    pub content: String,
    pub reply_to_id: Option<String>,
    pub encryption_version: i64,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
}

impl SendRequest {
    /// json.Marshal(req) once Validate passed: only a staged send carries
    /// a manifest then.
    fn marshal(&self) -> String {
        let mut o = Obj::new();
        if !self.manifest.is_empty() {
            o = o.raw(
                "upload_manifest",
                &super::uploads::manifest_json(&self.manifest),
            );
        }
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

    fn hash(&self) -> String {
        hex(&Sha256::digest(self.marshal().as_bytes()))
    }

    /// CreateDMMessageRequest.Validate.
    fn validate(&mut self) -> Result<(), String> {
        let manifest = self.manifest_len + self.manifest.len();
        if !self.client_message_id.is_empty()
            && (!valid_send_key(&self.client_message_id)
                || self.has_files != (manifest > 0)
                || manifest != self.staged.len())
        {
            return Err("client_message_id requires a valid send key and prepared uploads".into());
        }
        self.content = self.content.trim().to_string();
        if self.encryption_version == 1 {
            if self.ciphertext.as_deref().unwrap_or("").is_empty() {
                return Err("ciphertext is required for encrypted messages".into());
            }
            if self.sender_device_id.as_deref().unwrap_or("").is_empty() {
                return Err("sender_device_id is required for encrypted messages".into());
            }
            return Ok(());
        }
        let len = self.content.chars().count();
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

/// models.UpdateDMMessageRequest.Validate.
fn validate_update(req: &mut repo::Update) -> Result<(), String> {
    if req.encryption_version == 1 {
        if req.ciphertext.as_deref().unwrap_or("").is_empty() {
            return Err("ciphertext is required for encrypted messages".into());
        }
        return Ok(());
    }
    req.content = req.content.trim().to_string();
    content_length(req.content.chars().count())
}

/// models.ParseReactionEmoji: Some((id, animated)) for a custom emoji.
pub(crate) fn parse_reaction_emoji(s: &str) -> Result<Option<(String, bool)>, GoError> {
    let s = s.trim();
    if s.is_empty() {
        return Err(bad_request("emoji is required"));
    }
    if let Some(inner) = s.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
        let (animated, rest) = match inner.strip_prefix("a:") {
            Some(r) => (true, r),
            None => (false, inner.strip_prefix(':').unwrap_or("")),
        };
        if inner.starts_with(':') || inner.starts_with("a:") {
            let id_ok = rest.len() == 16
                && rest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
            if id_ok {
                return Ok(Some((rest.to_string(), animated)));
            }
        }
    }
    if s.starts_with('<') {
        return Err(bad_request("invalid emoji"));
    }
    if s.chars().count() > 32 {
        return Err(bad_request("emoji too long"));
    }
    let bidi =
        |c: char| matches!(c as u32, 0x200E | 0x200F | 0x061C | 0x202A..=0x202E | 0x2066..=0x2069);
    if s.chars().any(|c| c.is_control() || bidi(c)) {
        return Err(bad_request("invalid emoji"));
    }
    Ok(None)
}

/// emailCategoryAllowed(raw, "communication").
fn communication_email_allowed(raw: Option<&str>) -> bool {
    let Some(raw) = raw else { return true };
    let Some(Value::Object(root)) = parse_document(raw.as_bytes()) else {
        return false;
    };
    let root: HashMap<String, Value> = root.into_iter().collect();
    let values: HashMap<String, Value> = match root.get("email_preferences") {
        None => HashMap::new(),
        Some(Value::Object(m)) => m.iter().cloned().collect(),
        Some(_) => return false,
    };
    if let Some(v) = values.get("marketingUnsubscribed")
        && !matches!(v, Value::Bool(false))
    {
        return false;
    }
    matches!(values.get("communication"), None | Some(Value::Bool(true)))
}

/// The notifications.reactionMode preference ("direct" unless set).
/// broadcastToBothUsers: user1, then user2 when it is another user.
fn both_users(ch: &Channel, op: &str, data: &str) {
    hubcast::to_user(&ch.user1, op, data);
    if ch.user1 != ch.user2 {
        hubcast::to_user(&ch.user2, op, data);
    }
}

/// map[string]string{"dm_channel_id": id}.
fn request_data(channel: &str) -> String {
    Obj::new().str("dm_channel_id", channel).finish()
}

fn reaction_mode(raw: &str) -> String {
    let Some(Value::Object(root)) = parse_document(raw.as_bytes()) else {
        return "direct".into();
    };
    let mut mode = String::new();
    for (k, v) in &root {
        if field_index(&["notifications"], k).is_none() {
            continue;
        }
        match v {
            Value::Null => {}
            Value::Object(members) => {
                for (mk, mv) in members {
                    if field_index(&["reactionMode"], mk).is_none() {
                        continue;
                    }
                    match mv {
                        Value::Null => {}
                        Value::Str(s) => mode = s.clone(),
                        _ => return "direct".into(),
                    }
                }
            }
            _ => return "direct".into(),
        }
    }
    if mode.is_empty() {
        "direct".into()
    } else {
        mode
    }
}

/// The current time as Go's time.Now().UTC() reaches PostgreSQL.
fn now_text() -> String {
    rfc3339_nano((now_nanos() / 1000) as i64)
}

type Conn = PoolConnection<Postgres>;

impl Dms {
    pub(crate) async fn conn(&self) -> DmsResult<Conn> {
        self.pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))
    }

    // ------------------------------------------------------------- checks

    /// verifyChannelMembership.
    pub(crate) async fn membership(
        db: &mut PgConnection,
        user: &str,
        channel: &str,
    ) -> DmsResult<Channel> {
        let ch = repo::channel_by_id(db, channel)
            .await
            .map_err(|e| internal("get DM channel", e))?
            .ok_or_else(|| not_found("DM channel not found"))?;
        if !ch.is_member(user) {
            return Err(forbidden("not a member of this DM channel"));
        }
        Ok(ch)
    }

    /// verifyMessageAccess.
    async fn message_access(
        db: &mut PgConnection,
        user: &str,
        id: &str,
    ) -> DmsResult<(DmMessage, Channel)> {
        let msg = repo::message_by_id(db, id)
            .await
            .map_err(|e| internal("get DM message", e))?
            .ok_or_else(|| not_found("DM message not found"))?;
        let ch = Self::membership(db, user, &msg.dm_channel_id).await?;
        Ok((msg, ch))
    }

    /// enrichMessages: attachments and reactions, `[]` when none.
    pub(crate) async fn enrich(db: &mut PgConnection, messages: &mut [DmMessage]) -> DmsResult<()> {
        if messages.is_empty() {
            return Ok(());
        }
        let ids: Vec<String> = messages.iter().map(|m| m.id.clone()).collect();
        let mut atts = repo::attachments_by_messages(db, &ids)
            .await
            .map_err(|e| internal("failed to batch load DM attachments", e))?;
        let mut reactions = repo::reactions_by_messages(db, &ids)
            .await
            .map_err(|e| internal("failed to batch load DM reactions", e))?;
        for m in messages.iter_mut() {
            m.attachments = Some(atts.remove(&m.id).unwrap_or_default());
            m.reactions = Some(reactions.remove(&m.id).unwrap_or_default());
        }
        Ok(())
    }

    /// friendChecker.AreFriends.
    pub(crate) async fn are_friends(
        db: &mut PgConnection,
        a: &str,
        b: &str,
    ) -> Result<bool, sqlx::Error> {
        Ok(social::repo::by_pair(db, a, b)
            .await?
            .is_some_and(|f| f.status == "accepted"))
    }

    /// RepositoryServerDMPolicy.CanCreate: no shared server, or one the
    /// target allows DMs from.
    pub(crate) async fn can_create(
        db: &mut PgConnection,
        sender: &str,
        target: &str,
    ) -> Result<bool, String> {
        let raw = social::repo::preferences_raw(db, target)
            .await
            .map_err(|e| err_text(&e))?;
        let prefs = social::policy::server_dm_prefs(&raw)
            .map_err(|_| "internal error: invalid stored server-DM preferences".to_string())?;
        let sender_servers = social::repo::member_server_ids(db, sender)
            .await
            .map_err(|e| err_text(&e))?;
        let target_servers = social::repo::member_server_ids(db, target)
            .await
            .map_err(|e| err_text(&e))?;
        let shared = target_servers.iter().any(|id| sender_servers.contains(id));
        let allowed =
            social::policy::shared_allowed_server(&sender_servers, &target_servers, &prefs);
        Ok(!shared || allowed)
    }

    async fn user(db: &mut PgConnection, id: &str) -> Result<Option<User>, GoError> {
        user_by_id(db, id)
            .await
            .map_err(|e| internal("get user", e))
    }

    // ----------------------------------------------------------- channels

    /// GetOrCreateChannel.
    pub async fn get_or_create(&self, user: &str, other: &str) -> DmsResult<String> {
        if user == other {
            return Err(bad_request("cannot create DM with yourself"));
        }
        let mut c = self.conn().await?;
        let other_user = match user_by_id(&mut c, other).await {
            Ok(Some(u)) => u,
            _ => return Err(not_found("user not found")),
        };
        let (u1, u2) = if user < other {
            (user, other)
        } else {
            (other, user)
        };
        if let Some(existing) = repo::channel_by_users(&mut c, u1, u2)
            .await
            .map_err(|e| internal("failed to check existing DM channel", e))?
        {
            let v = ChannelView::of(&existing, PublicUser::from_user(&other_user), existing.e2ee);
            return Ok(v.to_json());
        }
        let sender = user_by_id(&mut c, user).await.ok().flatten();
        let admin = sender.as_ref().is_some_and(|s| s.is_platform_admin);
        if !admin
            && social::repo::is_blocked(&mut c, user, other)
                .await
                .map_err(|e| internal("failed to check block status", e))?
        {
            return Err(forbidden("cannot create DM with blocked user"));
        }
        let mut friend = false;
        if !admin {
            friend = Self::are_friends(&mut c, user, other)
                .await
                .map_err(|e| internal("failed to check friendship", e))?;
        }
        if !admin && !friend {
            let allowed = Self::can_create(&mut c, user, other)
                .await
                .map_err(|e| internal("failed to check server DM policy", e))?;
            if !allowed {
                return Err(forbidden(
                    "this user disabled direct messages from shared servers",
                ));
            }
        }
        if !admin && other_user.dm_privacy == "friends_only" && !friend {
            return Err(forbidden("this user only accepts messages from friends"));
        }
        let mut ch = Channel {
            user1: u1.to_string(),
            user2: u2.to_string(),
            status: "accepted".into(),
            ..Default::default()
        };
        let created = if admin {
            repo::create_channel(&mut c, &mut ch)
                .await
                .map_err(|e| internal("failed to create DM channel", e))?;
            true
        } else {
            repo::create_channel_unblocked(&mut c, &mut ch)
                .await
                .map_err(|f| f.wrap("failed to create DM channel"))?
        };
        if !created {
            let e2ee = ch.e2ee;
            return Ok(ChannelView::of(&ch, PublicUser::from_user(&other_user), e2ee).to_json());
        }
        // Both users, each seeing the other: the other user's view carries
        // only id, other_user, created_at and last_message_at, and is sent
        // only when the caller's row reads.
        if let Ok(Some(me)) = user_by_id(&mut c, user).await {
            let mut theirs = ChannelView::of(&ch, PublicUser::from_user(&me), false);
            theirs.status = String::new();
            theirs.initiated_by = None;
            hubcast::to_user(other, "dm_channel_create", &theirs.to_json());
        }
        let json = ChannelView::of(&ch, PublicUser::from_user(&other_user), false).to_json();
        hubcast::to_user(user, "dm_channel_create", &json);
        Ok(json)
    }

    /// GetOrCreateSelfChannel.
    pub async fn self_channel(&self, user: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let me = match user_by_id(&mut c, user).await {
            Ok(Some(u)) => u,
            _ => return Err(not_found("user not found")),
        };
        let view = |ch: &Channel, e2ee: bool| {
            ChannelView::of(ch, PublicUser::from_user(&me), e2ee).to_json()
        };
        if let Some(existing) = repo::channel_by_users(&mut c, user, user)
            .await
            .map_err(|e| internal("failed to check existing self DM channel", e))?
        {
            return Ok(view(&existing, existing.e2ee));
        }
        let mut ch = Channel {
            user1: user.to_string(),
            user2: user.to_string(),
            status: "accepted".into(),
            ..Default::default()
        };
        if let Err(e) = repo::create_channel(&mut c, &mut ch).await {
            if let Ok(Some(winner)) = repo::channel_by_users(&mut c, user, user).await {
                return Ok(view(&winner, winner.e2ee));
            }
            return Err(internal("failed to create self DM channel", e));
        }
        let json = view(&ch, false);
        hubcast::to_user(user, "dm_channel_create", &json);
        Ok(json)
    }

    /// ListChannels.
    pub async fn list(&self, user: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let views = repo::list_channels(&mut c, user)
            .await
            .map_err(|e| internal("list DM channels", e))?;
        Ok(super::list_json(&views, ChannelView::to_json))
    }

    // ------------------------------------------------------------ history

    /// GetMessages / GetMessagesAround / GetMessagesAfter.
    pub async fn history(
        &self,
        user: &str,
        channel: &str,
        cursor: Cursor,
        limit: i64,
    ) -> DmsResult<String> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let db = |e: sqlx::Error| internal("failed to get DM messages", e);
        let anchor = |found: Result<bool, sqlx::Error>| -> DmsResult<()> {
            match found {
                Ok(true) => Ok(()),
                Ok(false) => Err(not_found("anchor message not found")),
                Err(e) => Err(internal("failed to resolve anchor DM message", e)),
            }
        };
        let (mut messages, has_more, has_more_after) = match cursor {
            Cursor::Before(before) => {
                let mut rows = repo::history_before(&mut c, channel, &before, limit + 1)
                    .await
                    .map_err(db)?;
                let more = rows.len() as i64 > limit;
                rows.truncate(limit as usize);
                rows.reverse();
                (rows, more, false)
            }
            Cursor::Around(id) => {
                anchor(repo::anchor_exists(&mut c, channel, &id).await)?;
                let half = limit / 2;
                let (mut older, mut newer) = repo::history_around(&mut c, channel, &id, half)
                    .await
                    .map_err(db)?;
                let before = older.len() as i64 > half;
                older.truncate(half as usize);
                let after = newer.len() as i64 > half + 1;
                newer.truncate((half + 1) as usize);
                older.reverse();
                older.extend(newer);
                (older, before, after)
            }
            Cursor::After(id) => {
                anchor(repo::anchor_exists(&mut c, channel, &id).await)?;
                let mut rows = repo::history_after(&mut c, channel, &id, limit + 1)
                    .await
                    .map_err(db)?;
                let more = rows.len() as i64 > limit;
                rows.truncate(limit as usize);
                (rows, false, more)
            }
        };
        Self::enrich(&mut c, &mut messages).await?;
        Ok(page_json(&messages, has_more, has_more_after))
    }

    // -------------------------------------------------------------- sends

    /// SendMessage: the stored message, or the original one of a replayed
    /// idempotent send.
    pub async fn send(
        &self,
        user: &str,
        channel_id: &str,
        mut req: SendRequest,
    ) -> DmsResult<DmMessage> {
        req.validate().map_err(|e| bad_request(&e))?;
        let mut c = self.conn().await?;
        let mut channel = Self::membership(&mut c, user, channel_id).await?;
        let other = channel.other(user);
        let is_self = other == user;
        let sender = user_by_id(&mut c, user).await.ok().flatten();
        let admin = sender.as_ref().is_some_and(|s| s.is_platform_admin);
        let mut became_pending = false;
        let mut server_non_friend = false;

        if !is_self
            && !admin
            && social::repo::is_blocked(&mut c, user, &other)
                .await
                .map_err(|e| internal("failed to check block status", e))?
        {
            return Err(forbidden("cannot send message to blocked user"));
        }

        let mut hash = String::new();
        if !req.client_message_id.is_empty() {
            hash = req.hash();
            if let Some(previous) =
                repo::find_send(&mut c, channel_id, user, &req.client_message_id, &hash)
                    .await
                    .map_err(|f| f.bare("find DM send"))?
            {
                return Ok(previous);
            }
        }

        if !admin && !is_self {
            if channel.status == "pending" {
                return Err(match &channel.initiated_by {
                    Some(i) if i == user => forbidden("dm_request_pending"),
                    _ => forbidden("dm_request_not_accepted"),
                });
            }
            let friends = Self::are_friends(&mut c, user, &other)
                .await
                .map_err(|e| internal("failed to check friendship", e))?;
            if !friends {
                server_non_friend = true;
                let history = repo::has_messages(&mut c, channel_id)
                    .await
                    .map_err(|e| internal("failed to check DM history", e))?;
                if !history
                    && !Self::can_create(&mut c, user, &other)
                        .await
                        .map_err(|e| internal("failed to check server DM policy", e))?
                {
                    return Err(forbidden(
                        "this user disabled direct messages from shared servers",
                    ));
                }
            }
            if channel.status == "accepted" {
                let recipient = match user_by_id(&mut c, &other).await {
                    Ok(Some(u)) => u,
                    Ok(None) => {
                        return Err(GoError::chain(
                            Sentinel::NotFound,
                            "failed to get DM recipient privacy: not found",
                        ));
                    }
                    Err(e) => return Err(internal("failed to get DM recipient privacy", e)),
                };
                let accepted_before = channel
                    .initiated_by
                    .as_ref()
                    .is_some_and(|i| *i == channel.user1 || *i == channel.user2);
                if recipient.dm_privacy == "message_request" && !accepted_before && !friends {
                    let count = |e| internal("failed to count messages", e);
                    let theirs = repo::count_by_sender(&mut c, channel_id, &other)
                        .await
                        .map_err(count)?;
                    if theirs == 0 {
                        let mine = repo::count_by_sender(&mut c, channel_id, user)
                            .await
                            .map_err(count)?;
                        if mine != 0 {
                            return Err(forbidden("dm_request_pending"));
                        }
                        channel.status = "pending".into();
                        channel.initiated_by = Some(user.to_string());
                        became_pending = true;
                    }
                }
                if recipient.dm_privacy == "friends_only" && !friends {
                    return Err(forbidden("this user only accepts messages from friends"));
                }
            }
        }

        if let Some(reply) = req.reply_to_id.as_deref().filter(|r| !r.is_empty()) {
            match repo::message_by_id(&mut c, reply).await {
                Ok(Some(r)) if r.dm_channel_id == channel_id => {}
                Ok(Some(_)) => {
                    return Err(bad_request("referenced message is not in this DM channel"));
                }
                _ => return Err(bad_request("referenced message not found")),
            }
        }

        let mut msg = DmMessage {
            dm_channel_id: channel_id.to_string(),
            user_id: user.to_string(),
            content: Some(req.content.clone()).filter(|c| !c.is_empty()),
            reply_to_id: req.reply_to_id.clone(),
            encryption_version: req.encryption_version,
            ciphertext: req.ciphertext.clone(),
            sender_device_id: req.sender_device_id.clone(),
            e2ee_metadata: req.e2ee_metadata.clone(),
            ..Default::default()
        };

        let outcome: Result<Option<DmMessage>, Fail> = async {
            let mut tx = c.begin().await?;
            repo::lock_channel(&mut tx, channel_id).await?;
            if !req.client_message_id.is_empty()
                && let Some(previous) =
                    repo::find_send(&mut tx, channel_id, user, &req.client_message_id, &hash)
                        .await?
            {
                tx.commit().await?;
                return Ok(Some(previous));
            }
            if !admin && !is_self {
                let current = repo::channel_by_id(&mut tx, channel_id)
                    .await?
                    .ok_or_else(|| Fail::Go(not_found("DM channel not found")))?;
                if current.status == "pending" {
                    return Err(Fail::Go(match current.initiated_by.as_deref() {
                        Some(i) if i == user => forbidden("dm_request_pending"),
                        _ => forbidden("dm_request_not_accepted"),
                    }));
                }
            }
            if server_non_friend && !repo::has_messages(&mut tx, channel_id).await? {
                repo::lock_preferences(&mut tx, &other).await?;
                let allowed = Self::can_create(&mut tx, user, &other).await.map_err(|e| {
                    Fail::Db(format!(
                        "failed to check server DM policy: {e}",
                        e = err_text(&e)
                    ))
                })?;
                if !allowed {
                    return Err(Fail::Go(forbidden(
                        "this user disabled direct messages from shared servers",
                    )));
                }
            }
            if became_pending {
                became_pending = !repo::has_messages(&mut tx, channel_id).await?;
            }
            if became_pending {
                repo::transition_to_pending(&mut tx, channel_id, user)
                    .await
                    .map_err(|e| {
                        Fail::Db(format!(
                            "failed to transition DM channel to pending: {e}",
                            e = err_text(&e)
                        ))
                    })?;
            }
            repo::insert_message(&mut tx, &mut msg)
                .await
                .map_err(|f| Fail::Go(f.wrap("failed to create DM message")))?;
            for staged in &req.staged {
                let mut attachment = staged.clone();
                attachment.message_id = msg.id.clone();
                super::uploads::create_attachment(&mut tx, &mut attachment).await?;
                msg.attachments
                    .get_or_insert_with(Vec::new)
                    .push(attachment);
            }
            if !is_self {
                repo::increment_unread(&mut tx, &other, channel_id).await?;
            }
            if !req.client_message_id.is_empty() {
                repo::record_send(
                    &mut tx,
                    channel_id,
                    user,
                    &req.client_message_id,
                    &hash,
                    &msg.id,
                )
                .await?;
            }
            if became_pending {
                repo::create_request_notification(&mut tx, &other, user, channel_id).await?;
            }
            if !is_self && !became_pending && channel.status == "accepted" {
                repo::create_dm_message_notification(&mut tx, &other, user, &msg.id, channel_id)
                    .await?;
            }
            tx.commit().await?;
            Ok(None)
        }
        .await;
        match outcome {
            Err(f) => return Err(f.bare("send DM message")),
            Ok(Some(previous)) => return Ok(previous),
            Ok(None) => {}
        }

        let author = match user_by_id(&mut c, user).await {
            Ok(Some(u)) => u,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get message author: not found",
                ));
            }
            Err(e) => return Err(internal("failed to get message author", e)),
        };
        msg.author = Some(PublicUser::from_user(&author));

        drop(c);
        let mail = !is_self && !became_pending && channel.status == "accepted";
        let other = (!is_self).then_some(other.as_str());
        self.sent(&mut msg, user, other, mail).await;
        Ok(msg)
    }

    /// What follows a stored message whose author was read
    /// (dm_message.go:394-442): nothing in it can fail the send any more, a
    /// missing connection neither. `other` is None for a DM with oneself.
    async fn sent(&self, msg: &mut DmMessage, user: &str, other: Option<&str>, mail: bool) {
        if let Some(other) = other.filter(|_| mail) {
            // On a connection of its own: a statement it gives up on holds
            // nobody else up.
            enqueue_unread_dm_email(&self.pool, other, &msg.id).await;
        }
        // The dm_request / incoming-message notification_create events go
        // through the outbox (deliveryDB is set), as do message events.
        msg.attachments.get_or_insert_with(Vec::new);
        msg.reactions = Some(Vec::new());
        let Ok(mut c) = self.pool.acquire().await else {
            return;
        };
        if let Some(reply) = msg.reply_to_id.as_deref().filter(|r| !r.is_empty())
            && let Ok(Some(r)) = repo::message_by_id(&mut c, reply).await
        {
            msg.referenced_message = Some(Reference {
                id: r.id,
                author: r.author,
                content: r.content,
            });
        }
        if let Some(other) = other {
            Self::unhide_for_new_message(&mut c, other, &msg.dm_channel_id).await;
        }
        Self::unhide_for_new_message(&mut c, user, &msg.dm_channel_id).await;
    }

    /// UnhideForNewMessage (best-effort).
    async fn unhide_for_new_message(db: &mut PgConnection, user: &str, channel: &str) {
        if !repo::is_hidden(db, user, channel).await {
            return;
        }
        if repo::set_flag(db, user, channel, Flag::Hidden, false)
            .await
            .is_ok()
        {
            super::settings::broadcast_update(user, channel, "unhidden");
        }
    }

    /// FinalizeDMCreate: the outbox rows of a send become publishable. No
    /// limit of its own: both sends call it with the request's context
    /// (dm_send_files.go:22), and the 5 s one of BroadcastCreate that
    /// follows finds DeliveryReady set and does nothing.
    pub async fn finalize(&self, message: &str) -> DmsResult<()> {
        sqlx::query("UPDATE dm_delivery_outbox SET ready=TRUE WHERE message_id=$1 AND NOT ready")
            .bind(message)
            .execute(&self.pool)
            .await
            .map_err(|_| GoError::new(Sentinel::Internal, "DM outbox completion failed"))?;
        self.wake.notify_one();
        Ok(())
    }

    /// EditMessage.
    pub async fn edit(&self, user: &str, id: &str, mut req: repo::Update) -> DmsResult<String> {
        validate_update(&mut req).map_err(|e| bad_request(&e))?;
        let mut c = self.conn().await?;
        let (msg, _channel) = Self::message_access(&mut c, user, id).await?;
        if msg.user_id != user {
            return Err(forbidden("you can only edit your own messages"));
        }
        repo::update_message(&mut c, id, &req, &now_text())
            .await
            .map_err(|f| f.bare("failed to update DM message"))?;
        let updated = repo::message_by_id(&mut c, id)
            .await
            .map_err(|e| internal("failed to get DM message", e))?
            .ok_or_else(|| not_found("DM message not found"))?;
        let mut list = [updated];
        Self::enrich(&mut c, &mut list).await?;
        // dm_message_update is durable: the delivery worker publishes it.
        Ok(list[0].to_json())
    }

    /// DeleteMessageWithReceipt.
    pub async fn delete(&self, user: &str, id: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let (msg, _channel) = Self::message_access(&mut c, user, id).await?;
        if msg.user_id != user {
            return Err(forbidden("you can only delete your own messages"));
        }
        let atts = match repo::attachments_by_messages(&mut c, std::slice::from_ref(&msg.id)).await
        {
            Ok(m) => m,
            Err(e) => {
                eprintln!(
                    "ERROR service.dm failed to fetch DM attachments before message delete: {e}"
                );
                crate::logx::Rec::error(
                    "service.dm",
                    "failed to fetch DM attachments before message delete",
                )
                .str("message_id", id)
                .err("err", &crate::logx::err_text(&e))
                .forward();
                HashMap::new()
            }
        };
        repo::delete_message(&mut c, id)
            .await
            .map_err(|f| f.bare("delete DM message"))?;
        if let Some(list) = atts.get(id).filter(|l| !l.is_empty()) {
            let urls: Vec<String> = list.iter().map(|a| a.file_url.clone()).collect();
            crate::uploads::remove_files_by_url(&self.upload_dir, &urls).await;
        }
        if let Err(e) = repo::delete_notifications_by_message(&mut c, id).await {
            eprintln!("ERROR service.dm failed to delete notifications for DM message: {e}");
            crate::logx::Rec::error(
                "service.dm",
                "failed to delete notifications for DM message",
            )
            .str("message_id", id)
            .err("err", &crate::logx::err_text(&e))
            .forward();
        }
        // dm_message_delete is durable: the delivery worker publishes it.
        Ok(Obj::new()
            .str("id", id)
            .str("dm_channel_id", &msg.dm_channel_id)
            .str("message", "message deleted")
            .finish())
    }

    // ---------------------------------------------------------- read state

    /// MarkRead.
    pub async fn mark_read(
        &self,
        user: &str,
        channel: &str,
        message: Option<&str>,
    ) -> DmsResult<()> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let result: Result<Vec<String>, Fail> = async {
            let mut tx = c.begin().await?;
            repo::lock_channel(&mut tx, channel).await?;
            repo::mark_read(&mut tx, user, channel, message).await?;
            let ids = repo::mark_dm_messages_read(&mut tx, user, channel, message).await?;
            repo::read_state(&mut tx, user, channel).await?;
            tx.commit().await?;
            Ok(ids)
        }
        .await;
        let ids = result.map_err(|f| f.bare("mark DM read"))?;
        hubcast::settle_read(&mut c, user, &ids).await;
        // dm_read is durable: the outbox delivers it.
        Ok(())
    }

    /// MarkUnreadFrom.
    pub async fn mark_unread(&self, user: &str, channel: &str, message: &str) -> DmsResult<i64> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let result: Result<i64, Fail> = async {
            let mut tx = c.begin().await?;
            repo::lock_channel(&mut tx, channel).await?;
            repo::mark_unread_from(&mut tx, user, channel, message).await?;
            let (_, count) = repo::read_state(&mut tx, user, channel).await?;
            tx.commit().await?;
            Ok(count)
        }
        .await;
        // dm_read is durable: the outbox delivers it.
        result.map_err(|f| f.bare("mark DM unread"))
    }

    // ------------------------------------------------------------ requests

    fn request_recipient(ch: &Channel, user: &str, action: &str) -> DmsResult<()> {
        let valid = ch
            .initiated_by
            .as_deref()
            .is_some_and(|i| !i.is_empty() && (i == ch.user1 || i == ch.user2));
        if !valid {
            return Err(forbidden(&format!(
                "cannot {action} DM request with unknown initiator"
            )));
        }
        if ch.initiated_by.as_deref() == Some(user) {
            return Err(forbidden(&format!(
                "only the recipient can {action} a DM request"
            )));
        }
        Ok(())
    }

    /// AcceptRequest.
    pub async fn accept(&self, user: &str, channel: &str) -> DmsResult<()> {
        let mut c = self.conn().await?;
        let ch = Self::membership(&mut c, user, channel).await?;
        if ch.status != "pending" {
            return Err(bad_request("channel is not pending"));
        }
        Self::request_recipient(&ch, user, "accept")?;
        if social::repo::is_blocked(&mut c, &ch.user1, &ch.user2)
            .await
            .map_err(|e| internal("is blocked", e))?
        {
            return Err(forbidden("cannot accept a blocked DM request"));
        }
        let accepted = repo::accept_pending_unblocked(&mut c, channel)
            .await
            .map_err(|e| internal("failed to accept DM request", e))?;
        if !accepted {
            return Err(GoError::chain(
                Sentinel::Conflict,
                "failed to accept DM request: conflict: DM request changed or blocked",
            ));
        }
        both_users(&ch, "dm_request_accept", &request_data(channel));
        let marked =
            social::repo::mark_request_read(&mut c, user, "dm_request", "dm_channel_id", channel)
                .await;
        match marked {
            Ok(ids) => hubcast::settle_read(&mut c, user, &ids).await,
            Err(e) => {
                eprintln!("ERROR service.dm mark DM request read: {e}");
                crate::logx::Rec::error(
                    "service.notification",
                    "failed to mark request notifications as read",
                )
                .str("user_id", user)
                .err("err", &crate::logx::err_text(&e))
                .forward();
            }
        }
        Ok(())
    }

    /// DeclineRequest.
    pub async fn decline(&self, user: &str, channel: &str) -> DmsResult<()> {
        let mut c = self.conn().await?;
        let ch = Self::membership(&mut c, user, channel).await?;
        if ch.status != "pending" {
            return Err(bad_request("channel is not pending"));
        }
        Self::request_recipient(&ch, user, "decline")?;
        let outcome = repo::decline_pending(&mut c, channel, user)
            .await
            .map_err(|e| internal("failed to decline DM request", e))?;
        let Some((urls, ids)) = outcome else {
            return Err(GoError::new(
                Sentinel::Conflict,
                "DM request changed before decline",
            ));
        };
        both_users(&ch, "dm_request_decline", &request_data(channel));
        hubcast::settle_read(&mut c, user, &ids).await;
        crate::uploads::remove_files_by_url(&self.upload_dir, &urls).await;
        Ok(())
    }

    // ----------------------------------------------------------- reactions

    /// validateReactionEmoji with the emoji service's resolver: the key and
    /// whether the reaction may only be taken back.
    async fn reaction_key(
        db: &mut PgConnection,
        user: &str,
        emoji: &str,
    ) -> DmsResult<(String, bool)> {
        let Some((id, animated)) = parse_reaction_emoji(emoji)? else {
            return Ok((emoji.trim().to_string(), false));
        };
        let key = if animated {
            format!("<a:{id}>")
        } else {
            format!("<:{id}>")
        };
        let row: Option<(String, i64)> =
            sqlx::query_as("SELECT server_id, animated FROM server_emojis WHERE id = $1")
                .bind(&id)
                .fetch_optional(&mut *db)
                .await
                .map_err(|e| internal("get emoji", e))?;
        let Some((server, stored_animated)) = row else {
            return Ok((key, true));
        };
        if (stored_animated == 1) != animated {
            return Ok((key, true));
        }
        let member: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2)",
        )
        .bind(&server)
        .bind(user)
        .fetch_one(db)
        .await
        .map_err(|e| internal("failed to check emoji server membership", e))?;
        Ok((key, !member))
    }

    /// ToggleReaction.
    pub async fn toggle_reaction(&self, user: &str, id: &str, emoji: &str) -> DmsResult<()> {
        let mut c = self.conn().await?;
        let (msg, channel) = Self::message_access(&mut c, user, id).await?;
        let (key, remove_only) = Self::reaction_key(&mut c, user, emoji).await?;
        let mut added = false;
        if remove_only {
            let removed = repo::remove_reaction(&mut c, id, user, &key)
                .await
                .map_err(|e| internal("failed to remove DM reaction", e))?;
            if !removed {
                return Err(bad_request("unknown emoji"));
            }
        } else {
            added = repo::toggle_reaction(&mut c, id, user, &key)
                .await
                .map_err(|f| f.wrap("failed to toggle DM reaction"))?;
        }
        let _reactions: Vec<Reaction> = repo::reactions_by_message(&mut c, id)
            .await
            .map_err(|e| internal("failed to get updated reactions", e))?;
        // dm_reaction_update is durable: the delivery worker publishes it.
        if added && msg.user_id != user && channel.status == "accepted" {
            let blocked = match social::repo::is_blocked(&mut c, user, &msg.user_id).await {
                Ok(b) => b,
                Err(_) => return Ok(()),
            };
            if !blocked {
                Self::reaction_notification(&mut c, &msg, user, &key).await;
            }
        }
        Ok(())
    }

    /// deliverReactionNotification for a DM (direct) reaction.
    async fn reaction_notification(
        db: &mut PgConnection,
        msg: &DmMessage,
        actor: &str,
        emoji: &str,
    ) {
        let raw = match social::repo::preferences_raw(db, &msg.user_id).await {
            Ok(r) => r,
            Err(e) => {
                eprintln!("WARN service.reaction reaction preference lookup failed: {e}");
                crate::logx::Rec::warn("service.reaction", "reaction preference lookup failed")
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
                return;
            }
        };
        if reaction_mode(&raw) == "none" {
            return;
        }
        let payload = Obj::new()
            .str("subtype", "reaction")
            .str("emoji", emoji)
            .str("title", "New reaction")
            .str("body", "Someone reacted to your message")
            .finish();
        match repo::create_reaction_notification(
            db,
            &msg.user_id,
            actor,
            &msg.id,
            &msg.dm_channel_id,
            emoji,
            &payload,
        )
        .await
        {
            // The row's notification_create goes out through the DM outbox.
            Ok(_) => {}
            Err(e) => {
                eprintln!("WARN service.reaction reaction notification create failed: {e}");
                crate::logx::Rec::warn("service.reaction", "reaction notification create failed")
                    .err("err", &crate::logx::err_text(&e))
                    .forward();
            }
        }
    }

    // ---------------------------------------------------------------- pins

    /// PinMessage.
    pub async fn pin(&self, user: &str, id: &str) -> DmsResult<()> {
        let mut c = self.conn().await?;
        Self::message_access(&mut c, user, id).await?;
        repo::pin_as(&mut c, user, id)
            .await
            .map_err(|f| f.wrap("failed to pin DM message"))?;
        let updated = match repo::message_by_id(&mut c, id).await {
            Ok(Some(m)) => m,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get updated message: not found: DM message not found",
                ));
            }
            Err(e) => return Err(internal("failed to get updated message", e)),
        };
        let mut list = [updated];
        Self::enrich(&mut c, &mut list).await?;
        // dm_message_pin is durable: the delivery worker publishes it.
        Ok(())
    }

    /// UnpinMessage.
    pub async fn unpin(&self, user: &str, id: &str) -> DmsResult<()> {
        let mut c = self.conn().await?;
        Self::message_access(&mut c, user, id).await?;
        repo::unpin(&mut c, id)
            .await
            .map_err(|f| f.wrap("failed to unpin DM message"))?;
        // dm_message_unpin is durable: the delivery worker publishes it.
        Ok(())
    }

    /// GetPinnedMessages.
    pub async fn pinned(&self, user: &str, channel: &str) -> DmsResult<String> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let mut list = repo::pinned(&mut c, channel)
            .await
            .map_err(|e| internal("failed to get pinned DM messages", e))?;
        Self::enrich(&mut c, &mut list).await?;
        Ok(messages_json(&list))
    }

    /// SearchMessages.
    pub async fn search(
        &self,
        user: &str,
        channel: &str,
        query: &str,
        limit: i64,
        offset: i64,
    ) -> DmsResult<String> {
        let mut c = self.conn().await?;
        Self::membership(&mut c, user, channel).await?;
        let (mut list, total) = repo::search(&mut c, channel, query, limit, offset)
            .await
            .map_err(|e| internal("failed to search DM messages", e))?;
        Self::enrich(&mut c, &mut list).await?;
        Ok(search_json(&list, total))
    }

    /// ToggleE2EE.
    pub async fn toggle_e2ee(&self, user: &str, channel: &str, enabled: bool) -> DmsResult<String> {
        let mut c = self.conn().await?;
        let actor = match Self::user(&mut c, user).await? {
            Some(u) => u,
            None => return Err(GoError::bare(Sentinel::NotFound)),
        };
        if actor.is_bot {
            return Err(forbidden(
                "only human users may change conversation encryption",
            ));
        }
        let mut ch = Self::membership(&mut c, user, channel).await?;
        let changed = repo::set_e2ee(&mut c, channel, enabled)
            .await
            .map_err(|e| internal("failed to toggle DM E2EE", e))?;
        if !changed {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to toggle DM E2EE: not found",
            ));
        }
        ch.e2ee = enabled;
        // dm_channel_update is durable: the delivery worker publishes it.
        Ok(ch.to_json())
    }
}

/// models.DMSearchResult.
pub(crate) fn search_json(messages: &[DmMessage], total: i64) -> String {
    Obj::new()
        .raw("messages", &messages_json(messages))
        .raw("total_count", &total.to_string())
        .finish()
}

/// The page cursors of GetMessages.
pub enum Cursor {
    Before(String),
    Around(String),
    After(String),
}

const UNREAD_EMAIL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// EmailDeliveryService.EnqueueWithOptions for the unread-DM notice;
/// failures are logged only. Go gives it 3 s (dm_message.go:394).
async fn enqueue_unread_dm_email(pool: &PgPool, user: &str, message: &str) {
    let work = async {
        let row: Option<(Option<String>, bool, Option<String>)> = sqlx::query_as(
            "SELECT u.email,u.email_verified_at IS NOT NULL,p.data FROM users u LEFT JOIN user_preferences p ON p.user_id=u.id \
             WHERE u.id=$1 AND u.deleted_at IS NULL AND u.is_bot=0 \
             AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL)",
        )
        .bind(user)
        .fetch_optional(pool)
        .await?;
        let Some((address, verified, raw)) = row else {
            return Ok(());
        };
        if address.is_none_or(|a| a.is_empty()) || !verified {
            return Ok(());
        }
        if !communication_email_allowed(raw.as_deref()) {
            return Ok(());
        }
        let now = now_nanos();
        let at =
            |offset_secs: i128| crate::gotime::rfc3339_nanos(now + offset_secs * 1_000_000_000);
        sqlx::query(
            "INSERT INTO email_delivery_jobs(id,user_id,category,dedupe_key,subject,body_html,server_event_id,server_event_starts_at,expires_at,dm_message_id,friendship_id,friendship_event,next_attempt_at) \
             VALUES($1,$2,'communication',$3,$4,$5,NULL,NULL,$6::timestamptz,$7,NULL,NULL,COALESCE($8::timestamptz,CURRENT_TIMESTAMP)) \
             ON CONFLICT(user_id,category,dedupe_key) DO NOTHING",
        )
        .bind(random_hex(8))
        .bind(user)
        .bind(format!("unread-dm:{message}"))
        .bind("You have an unread direct message")
        .bind("<p>You have an unread direct message waiting in HiChat. Open HiChat to read it.</p>")
        .bind(at(24 * 3600))
        .bind(message)
        .bind(at(600))
        .execute(pool)
        .await?;
        Ok(())
    };
    let result = crate::db::within(UNREAD_EMAIL_TIMEOUT, sqlx::Error::PoolTimedOut, work).await;
    if result.is_err() {
        eprintln!("ERROR service.dm unread DM email enqueue failed category=communication");
        crate::logx::Rec::error("service.dm", "unread DM email enqueue failed")
            .str("category", "communication")
            .forward();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The notice of a committed message ends with its own limit.
    #[tokio::test]
    async fn the_unread_email_has_its_own_time_limit() {
        let pool = crate::db::tests::silent_postgres(false).await;
        drop(pool.acquire().await.unwrap());
        tokio::time::pause();
        let work = enqueue_unread_dm_email(&pool, "u", "m");
        let guard = std::time::Duration::from_secs(20);
        tokio::time::timeout(guard, work).await.expect("bounded");
    }

    /// A stored message is answered also when the pool has no connection
    /// left for what follows it.
    #[tokio::test]
    async fn a_stored_message_needs_no_further_connection() {
        let (pool, _held) = crate::db::tests::exhausted().await;
        let mut msg = DmMessage {
            reply_to_id: Some("r".into()),
            ..Default::default()
        };
        Dms::new(pool, String::new())
            .sent(&mut msg, "u", Some("v"), true)
            .await;
        assert!(msg.attachments.is_some_and(|a| a.is_empty()));
        assert!(msg.reactions.is_some_and(|r| r.is_empty()));
        assert!(msg.referenced_message.is_none());
    }

    #[test]
    fn send_keys_follow_valid_group_send_request_id() {
        assert!(valid_send_key("abcdefghijklmnop"));
        assert!(!valid_send_key("abcdefghijklmno"));
        assert!(!valid_send_key("abcdefghijklmno!"));
        assert!(valid_send_key(&"a".repeat(128)));
        assert!(!valid_send_key(&"a".repeat(129)));
    }

    #[test]
    fn reaction_emoji_grammar() {
        assert_eq!(parse_reaction_emoji(" 👍 ").unwrap(), None);
        assert_eq!(
            parse_reaction_emoji("<:0123456789abcdef>").unwrap(),
            Some(("0123456789abcdef".into(), false))
        );
        assert_eq!(
            parse_reaction_emoji("<a:0123456789abcdef>").unwrap(),
            Some(("0123456789abcdef".into(), true))
        );
        let msg = |s: &str| parse_reaction_emoji(s).unwrap_err().message();
        assert_eq!(msg("  "), "bad request: emoji is required");
        assert_eq!(msg("<:0123456789ABCDEF>"), "bad request: invalid emoji");
        assert_eq!(msg("<b:0123456789abcdef>"), "bad request: invalid emoji");
        assert_eq!(msg(&"x".repeat(33)), "bad request: emoji too long");
        assert_eq!(msg("a\u{202E}b"), "bad request: invalid emoji");
        assert_eq!(msg("a\u{85}b"), "bad request: invalid emoji");
    }

    #[test]
    fn request_hash_marshals_like_go() {
        let r = SendRequest {
            client_message_id: "k".into(),
            content: "<x>".into(),
            reply_to_id: Some(String::new()),
            encryption_version: 0,
            ..Default::default()
        };
        assert_eq!(
            r.marshal(),
            r#"{"client_message_id":"k","content":"\u003cx\u003e","reply_to_id":"","encryption_version":0}"#
        );
    }

    #[test]
    fn reaction_mode_reads_notifications() {
        assert_eq!(reaction_mode("{}"), "direct");
        assert_eq!(
            reaction_mode(r#"{"Notifications":{"REACTIONMODE":"none"}}"#),
            "none"
        );
        assert_eq!(
            reaction_mode(r#"{"notifications":{"reactionMode":5}}"#),
            "direct"
        );
        assert_eq!(reaction_mode(r#"{"notifications":[]}"#), "direct");
        assert_eq!(reaction_mode("x"), "direct");
    }

    #[test]
    fn communication_category() {
        assert!(communication_email_allowed(None));
        assert!(communication_email_allowed(Some("{}")));
        assert!(!communication_email_allowed(Some(
            r#"{"email_preferences":{"communication":false}}"#
        )));
        assert!(!communication_email_allowed(Some(
            r#"{"email_preferences":{"marketingUnsubscribed":true}}"#
        )));
        assert!(!communication_email_allowed(Some(
            r#"{"email_preferences":null}"#
        )));
        assert!(!communication_email_allowed(Some("[]")));
    }
}
