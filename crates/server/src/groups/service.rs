//! services/group_dm_service.go, group_dm_send_operation.go,
//! group_dm_admission.go, group_dm_pins.go, group_dm_settings.go and
//! group_dm_device_roster.go, plus the request models of models/group_dm.go
//! as decodeGroupJSON fills them.

use super::{Group, GroupResult, Groups, Message, Outcome, ReadState, SendOp, bad, bare, db, repo};
use crate::devices::decode::{Slice, opt_bool, opt_int, opt_str, str, string_elem, walk};
use crate::devices::trim_space;
use crate::gojson::{Value, parse_document};
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::messages::PublicUser;
use crate::messages::hubcast;
use sqlx::PgConnection;
use sqlx::pool::PoolConnection;
use sqlx::postgres::Postgres;
use std::collections::HashSet;

/// decodeGroupJSON: at most 2 MiB, one JSON value and nothing but
/// whitespace after it, no unknown field, no type error.
pub const MAX_GROUP_BODY: usize = 2 << 20;

fn strict(body: &[u8], names: &[&str], set: impl FnMut(usize, Value) -> bool) -> bool {
    if body.len() > MAX_GROUP_BODY {
        return false;
    }
    let Some(value) = parse_document(body) else {
        return false;
    };
    let w = walk(value, names, set);
    w.ok && !w.unknown
}

/// models.CreateGroupDMRequest.
#[derive(Default)]
pub struct CreateReq {
    pub name: String,
    pub user_ids: Vec<String>,
}

pub fn decode_create(body: &[u8]) -> Option<CreateReq> {
    let mut req = CreateReq::default();
    let mut ids: Slice<String> = Slice::new();
    let ok = strict(body, &["name", "user_ids"], |i, v| match i {
        0 => str(&mut req.name, v),
        _ => ids.set(v, string_elem),
    });
    req.user_ids = ids.finish();
    ok.then_some(req)
}

/// models.UpdateGroupDMRequest.
#[derive(Default)]
pub struct UpdateReq {
    pub name: String,
    pub icon_url: Option<String>,
}

pub fn decode_update(body: &[u8]) -> Option<UpdateReq> {
    let mut req = UpdateReq::default();
    let ok = strict(body, &["name", "icon_url"], |i, v| match i {
        0 => str(&mut req.name, v),
        _ => opt_str(&mut req.icon_url, v),
    });
    ok.then_some(req)
}

/// `{"user_id": string}` of AddMember.
pub fn decode_user_id(body: &[u8]) -> Option<String> {
    let mut id = String::new();
    strict(body, &["user_id"], |_, v| str(&mut id, v)).then_some(id)
}

/// `{"group_ids": []string}` of Deleted, `{"message_ids": []string}` of
/// DeletedMessages.
pub fn decode_ids(body: &[u8], field: &str) -> Option<Vec<String>> {
    let mut ids: Slice<String> = Slice::new();
    let ok = strict(body, &[field], |_, v| ids.set(v, string_elem));
    let ids = ids.finish();
    ok.then_some(ids)
}

/// MaxDeletedGroupLookup.
const MAX_DELETED_GROUPS: usize = 100;
/// MaxDeletedMessageLookup.
const MAX_DELETED_MESSAGES: usize = 500;

/// missingIDs' checks before the database is asked.
pub(super) fn check_lookup(ids: &[String], field: &str, limit: usize) -> GroupResult<()> {
    if ids.len() > limit {
        return Err(bad(&format!("at most {limit} {field}")));
    }
    if !ids.iter().all(|id| valid_lookup_id(id)) {
        return Err(bad(&format!("invalid {field}")));
    }
    Ok(())
}

/// validLookupID.
pub(super) fn valid_lookup_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// The asked ids that no longer exist, each once and in the order asked.
pub(super) fn missing(ids: &[String], existing: Vec<String>) -> Vec<String> {
    let mut seen: HashSet<String> = existing.into_iter().collect();
    ids.iter()
        .filter(|id| seen.insert((*id).clone()))
        .cloned()
        .collect()
}

/// models.ToggleDMReactionRequest.
pub fn decode_emoji(body: &[u8]) -> Option<String> {
    let mut emoji = String::new();
    strict(body, &["emoji"], |_, v| str(&mut emoji, v)).then_some(emoji)
}

/// MarkRead's `{message_id *string, key_epoch *int64}`.
pub fn decode_mark_read(body: &[u8]) -> Option<(Option<String>, Option<i64>)> {
    let (mut id, mut epoch) = (None, None);
    let ok = strict(body, &["message_id", "key_epoch"], |i, v| match i {
        0 => opt_str(&mut id, v),
        _ => opt_int(&mut epoch, v),
    });
    ok.then_some((id, epoch))
}

/// MarkUnread's `{message_id string, key_epoch *int64}`.
pub fn decode_mark_unread(body: &[u8]) -> Option<(String, Option<i64>)> {
    let (mut id, mut epoch) = (String::new(), None);
    let ok = strict(body, &["message_id", "key_epoch"], |i, v| match i {
        0 => str(&mut id, v),
        _ => opt_int(&mut epoch, v),
    });
    ok.then_some((id, epoch))
}

/// SetMuted's `{is_muted *bool, key_epoch *int64}`.
pub fn decode_muted(body: &[u8]) -> Option<(Option<bool>, Option<i64>)> {
    let (mut muted, mut epoch) = (None, None);
    let ok = strict(body, &["is_muted", "key_epoch"], |i, v| match i {
        0 => opt_bool(&mut muted, v),
        _ => opt_int(&mut epoch, v),
    });
    ok.then_some((muted, epoch))
}

/// models.CreateGroupDMMessageRequest.
#[derive(Default, Debug)]
pub struct SendReq {
    pub client_request_id: String,
    pub request_hash: String,
    pub content: String,
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub key_epoch: i64,
    pub reply_to_id: Option<String>,
}

const SEND_FIELDS: [&str; 7] = [
    "client_request_id",
    "content",
    "ciphertext",
    "sender_device_id",
    "e2ee_metadata",
    "key_epoch",
    "reply_to_id",
];

fn fill_send(req: &mut SendReq, i: usize, v: Value) -> bool {
    match i {
        0 => str(&mut req.client_request_id, v),
        1 => str(&mut req.content, v),
        2 => opt_str(&mut req.ciphertext, v),
        3 => opt_str(&mut req.sender_device_id, v),
        4 => opt_str(&mut req.e2ee_metadata, v),
        5 => crate::devices::decode::int(&mut req.key_epoch, v),
        _ => opt_str(&mut req.reply_to_id, v),
    }
}

pub fn decode_send_strict(body: &[u8]) -> Option<SendReq> {
    let mut req = SendReq::default();
    strict(body, &SEND_FIELDS, |i, v| fill_send(&mut req, i, v)).then_some(req)
}

/// json.Unmarshal into the request (the hash vectors' decoding).
#[cfg(test)]
pub fn decode_send(body: &[u8]) -> Option<SendReq> {
    let mut req = SendReq::default();
    let value = parse_document(body)?;
    walk(value, &SEND_FIELDS, |i, v| fill_send(&mut req, i, v))
        .ok
        .then_some(req)
}

fn blank(v: &Option<String>) -> bool {
    v.as_deref().is_none_or(|s| trim_space(s).is_empty())
}

impl SendReq {
    /// CreateGroupDMMessageRequest.Validate.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !self.client_request_id.is_empty() && !super::valid_request_id(&self.client_request_id) {
            return Err("invalid client_request_id");
        }
        if blank(&self.ciphertext) || blank(&self.sender_device_id) {
            return Err("encrypted group message payload is required");
        }
        if self.key_epoch < 1 {
            return Err("key_epoch is required");
        }
        Ok(())
    }

    /// groupSendRequestHash without files.
    #[cfg(test)]
    pub fn hash(&self) -> String {
        self.hash_with(&[])
    }

    /// groupSendRequestHash: the request and each file's fingerprint
    /// (`{"Filename","Size","ContentType","Digest"}`) marshalled together.
    pub fn hash_with(&self, files: &[String]) -> String {
        use sha2::{Digest, Sha256};
        let opt = |v: &Option<String>| v.as_deref().map_or_else(|| "null".into(), json_string);
        let mut request = String::from("{");
        if !self.client_request_id.is_empty() {
            request.push_str(&format!(
                "\"client_request_id\":{},",
                json_string(&self.client_request_id)
            ));
        }
        request.push_str(&format!(
            "\"content\":{},\"ciphertext\":{},\"sender_device_id\":{},\"e2ee_metadata\":{},\"key_epoch\":{},\"reply_to_id\":{}}}",
            json_string(&self.content),
            opt(&self.ciphertext),
            opt(&self.sender_device_id),
            opt(&self.e2ee_metadata),
            self.key_epoch,
            opt(&self.reply_to_id)
        ));
        let body = format!("{{\"Request\":{request},\"Files\":[{}]}}", files.join(","));
        crate::auth::repo::hex_lower(&Sha256::digest(body.as_bytes()))
    }

    /// The payload bounds SendMessage and PrepareSend check.
    fn payload_ok(&self) -> bool {
        let ct = self.ciphertext.as_deref().unwrap_or("");
        let meta_ok = self
            .e2ee_metadata
            .as_deref()
            .is_none_or(|m| m.len() <= 1_000_000 && parse_document(m.as_bytes()).is_some());
        ct.len() <= 2_000_000 && meta_ok
    }
}

/// models.UpdateGroupDMMessageRequest.
#[derive(Default)]
pub struct EditReq {
    pub ciphertext: Option<String>,
    pub sender_device_id: Option<String>,
    pub e2ee_metadata: Option<String>,
    pub key_epoch: i64,
}

pub fn decode_edit(body: &[u8]) -> Option<EditReq> {
    let mut req = EditReq::default();
    let ok = strict(
        body,
        &[
            "ciphertext",
            "sender_device_id",
            "e2ee_metadata",
            "key_epoch",
        ],
        |i, v| match i {
            0 => opt_str(&mut req.ciphertext, v),
            1 => opt_str(&mut req.sender_device_id, v),
            2 => opt_str(&mut req.e2ee_metadata, v),
            _ => crate::devices::decode::int(&mut req.key_epoch, v),
        },
    );
    ok.then_some(req)
}

/// models.ValidateGroupName after the trim, for create and update.
fn name_ok(name: &str) -> bool {
    (1..=100).contains(&name.chars().count())
}

pub(super) fn now_micros() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64)
}

impl Groups {
    async fn conn(&self) -> GroupResult<PoolConnection<Postgres>> {
        self.pool.acquire().await.map_err(db)
    }

    /// users.GetByID: ErrNotFound for a missing user.
    async fn user(c: &mut PgConnection, id: &str) -> GroupResult<crate::auth::user::User> {
        crate::auth::repo::user_by_id(c, id)
            .await
            .map_err(db)?
            .ok_or_else(|| bare(Sentinel::NotFound))
    }

    async fn public_user(c: &mut PgConnection, id: &str) -> GroupResult<PublicUser> {
        let u = Self::user(c, id).await?;
        if u.is_platform_banned || u.is_bot {
            return Err(bare(Sentinel::Forbidden));
        }
        Ok(PublicUser::from_user(&u))
    }

    async fn hydrate(c: &mut PgConnection, g: &mut Group) -> GroupResult<()> {
        let ids = repo::member_ids(c, &g.id).await?;
        let profiles = repo::public_users(c, &ids).await?;
        let mut members = Vec::with_capacity(ids.len());
        for id in &ids {
            members.push(
                profiles
                    .get(id)
                    .cloned()
                    .ok_or_else(|| bare(Sentinel::NotFound))?,
            );
        }
        g.members = Some(members);
        Ok(())
    }

    async fn require_member(c: &mut PgConnection, group: &str, user: &str) -> GroupResult<Group> {
        let g = repo::group_by_id(c, group).await?;
        if !repo::is_member(c, group, user).await? {
            return Err(bare(Sentinel::NotFound));
        }
        Ok(g)
    }

    /// requireGroupAdmissionFriend.
    async fn require_friend(c: &mut PgConnection, actor: &str, target: &str) -> GroupResult<()> {
        let pair = crate::social::repo::by_pair(c, actor, target)
            .await
            .map_err(db)?;
        let Some(pair) = pair else {
            return Err(bare(Sentinel::Forbidden));
        };
        let matches = (pair.user_id == actor && pair.friend_id == target)
            || (pair.user_id == target && pair.friend_id == actor);
        if pair.status != "accepted" || !matches {
            return Err(bare(Sentinel::Forbidden));
        }
        Ok(())
    }

    async fn blocked(c: &mut PgConnection, a: &str, b: &str) -> GroupResult<bool> {
        crate::social::repo::is_blocked(c, a, b).await.map_err(db)
    }

    /// Create.
    pub async fn create(&self, creator: &str, mut req: CreateReq) -> GroupResult<Group> {
        let c = &mut *self.conn().await?;
        req.name = trim_space(&req.name);
        if !name_ok(&req.name) {
            return Err(bad("group name must be between 1 and 100 characters"));
        }
        if req.user_ids.is_empty() || req.user_ids.len() > 9 {
            return Err(bad("group must contain between 2 and 10 members"));
        }
        if crate::auth::validate::contains_steering_chars(&req.name) {
            return Err(bad(
                "group name contains disallowed control or formatting characters",
            ));
        }
        let mut members = vec![creator.to_string()];
        for raw in &req.user_ids {
            let id = trim_space(raw);
            if id.is_empty() || id == creator || members.contains(&id) {
                return Err(bad("group members must be unique"));
            }
            Self::public_user(c, &id).await?;
            if Self::blocked(c, creator, &id).await? {
                return Err(bare(Sentinel::Forbidden));
            }
            Self::require_friend(c, creator, &id).await?;
            members.push(id);
        }
        let token = |prefix: &str| format!("{prefix}{}", crate::auth::repo::random_hex(16));
        let mut g = Group {
            id: token("gdm_"),
            owner_id: creator.to_string(),
            name: req.name,
            key_epoch: 1,
            call_room_key: token("gdm_room_"),
            ..Default::default()
        };
        repo::create(c, &mut g, &members, creator).await?;
        Self::hydrate(c, &mut g).await?;
        g.read_key_epoch = g.key_epoch;
        hubcast::to_users(&members, "group_dm_create", &g.to_json());
        Ok(g)
    }

    /// BroadcastMessage: the committed message to every member, the
    /// committed inbox rows, the author's inbox refresh and every member's
    /// read state. Only logged failures.
    pub async fn broadcast_message(&self, m: &Message) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        let ids = match repo::member_ids(c, &m.group_id).await {
            Ok(ids) => ids,
            Err(e) => {
                crate::logx::Rec::error("service.group_dm", "committed message broadcast skipped")
                    .str("group_id", &m.group_id)
                    .err("err", &e.message())
                    .log();
                return Ok(());
            }
        };
        hubcast::to_users(&ids, "group_dm_message_create", &m.to_json());
        // The pushes go out inside the delivery transaction, before its
        // commit (broadcastNotificationCreate as the callback).
        let pushed = repo::committed_notifications(c, &m.group_id, &m.id, |user, json| {
            hubcast::to_user(user, "notification_create", json);
        })
        .await;
        match pushed {
            Ok(()) => {}
            Err(e) => {
                crate::logx::Rec::error("service.group_dm", "committed group inbox push skipped")
                    .str("group_id", &m.group_id)
                    .err("err", &e.message())
                    .log();
            }
        }
        hubcast::refresh_inbox(c, &m.user_id).await;
        Self::broadcast_read_states(c, &m.group_id, &ids).await;
        Ok(())
    }

    /// broadcastReadStates: group_dm_read to each member; a missing state is
    /// skipped, another failure only logged.
    async fn broadcast_read_states(c: &mut PgConnection, group: &str, ids: &[String]) {
        for id in ids {
            match repo::read_state(c, group, id).await {
                Ok(state) => hubcast::to_user(id, "group_dm_read", &state.to_json()),
                Err(e) if e.sentinel == Sentinel::NotFound => {}
                Err(e) => {
                    crate::logx::Rec::error(
                        "service.group_dm",
                        "committed read-state broadcast skipped",
                    )
                    .str("group_id", group)
                    .str("user_id", id)
                    .err("err", &e.message())
                    .log();
                }
            }
        }
    }

    /// List.
    pub async fn list(&self, user: &str) -> GroupResult<Vec<Group>> {
        let c = &mut *self.conn().await?;
        repo::list_for_user(c, user).await
    }

    /// Get: the group with the viewer's read state.
    pub async fn get(&self, group: &str, user: &str) -> GroupResult<Group> {
        let c = &mut *self.conn().await?;
        let mut g = Self::require_member(c, group, user).await?;
        Self::hydrate(c, &mut g).await?;
        let state = repo::read_state(c, group, user).await?;
        g.apply(&state);
        Ok(g)
    }

    /// broadcastGroup: every member's view is read (one failure fails the
    /// call); the viewer's comes back, else the bare group.
    async fn broadcast_group(
        c: &mut PgConnection,
        group: &str,
        viewer: Option<&str>,
    ) -> GroupResult<Group> {
        let mut g = repo::group_by_id(c, group).await?;
        Self::hydrate(c, &mut g).await?;
        let mut found = None;
        for member in g.members.clone().unwrap_or_default() {
            let state = repo::read_state(c, group, &member.id).await?;
            let mut copy = g.clone();
            copy.apply(&state);
            hubcast::to_user(&member.id, "group_dm_update", &copy.to_json());
            if viewer == Some(member.id.as_str()) {
                found = Some(copy);
            }
        }
        match viewer {
            Some(_) => found.ok_or_else(|| bare(Sentinel::NotFound)),
            None => Ok(g),
        }
    }

    /// Update.
    pub async fn update(&self, group: &str, actor: &str, mut req: UpdateReq) -> GroupResult<Group> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, actor).await?;
        if g.owner_id != actor {
            return Err(bare(Sentinel::Forbidden));
        }
        req.name = trim_space(&req.name);
        if !name_ok(&req.name) {
            return Err(bad("group name must be between 1 and 100 characters"));
        }
        if crate::auth::validate::contains_steering_chars(&req.name) {
            return Err(bad(
                "group name contains disallowed control or formatting characters",
            ));
        }
        repo::update_profile(c, group, &req.name, req.icon_url.as_deref()).await?;
        Self::broadcast_group(c, group, Some(actor)).await
    }

    /// AddMember.
    pub async fn add_member(&self, group: &str, actor: &str, user: &str) -> GroupResult<Group> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, actor).await?;
        if g.owner_id != actor {
            return Err(bare(Sentinel::Forbidden));
        }
        let ids = repo::member_ids(c, group).await?;
        if ids.len() >= 10 {
            return Err(GoError::new(
                Sentinel::Conflict,
                "group member limit reached",
            ));
        }
        Self::public_user(c, user).await?;
        if Self::blocked(c, actor, user).await? {
            return Err(bare(Sentinel::Forbidden));
        }
        Self::require_friend(c, actor, user).await?;
        let epoch = repo::change_member(c, group, user, Some(actor)).await?;
        let g = Self::broadcast_group(c, group, Some(actor)).await?;
        let mut to = ids;
        to.push(user.to_string());
        rekey(&to, group, epoch);
        Ok(g)
    }

    /// RemoveMember.
    pub async fn remove_member(&self, group: &str, actor: &str, user: &str) -> GroupResult<Group> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, actor).await?;
        if g.owner_id != actor || user == actor {
            return Err(bare(Sentinel::Forbidden));
        }
        let ids = repo::member_ids(c, group).await?;
        let epoch = repo::change_member(c, group, user, None).await?;
        let remaining: Vec<String> = ids.into_iter().filter(|id| id != user).collect();
        group_deleted(user, group);
        hubcast::refresh_inbox(c, user).await;
        let g = Self::broadcast_group(c, group, Some(actor)).await?;
        rekey(&remaining, group, epoch);
        Ok(g)
    }

    /// Leave: the last member deletes the group; an owner hands it to the
    /// next member first.
    pub async fn leave(&self, group: &str, user: &str) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, user).await?;
        let ids = repo::member_ids(c, group).await?;
        if ids.len() == 1 {
            let urls = repo::group_file_urls(c, group).await.unwrap_or_default();
            repo::delete_group(c, group).await?;
            crate::uploads::remove_files_by_url(&self.upload_dir, &urls).await;
            group_deleted(user, group);
            hubcast::refresh_inbox(c, user).await;
            return Ok(());
        }
        if g.owner_id == user
            && let Some(next) = ids.iter().find(|id| id.as_str() != user)
        {
            repo::transfer_owner(c, group, next).await?;
        }
        let epoch = repo::change_member(c, group, user, None).await?;
        let remaining: Vec<String> = ids.into_iter().filter(|id| id != user).collect();
        group_deleted(user, group);
        hubcast::refresh_inbox(c, user).await;
        Self::broadcast_group(c, group, None).await?;
        rekey(&remaining, group, epoch);
        Ok(())
    }

    /// DeletedGroups: a device drops a group's decrypted messages on this
    /// answer, so any doubt is an error and never a deleted id.
    pub async fn deleted_groups(&self, ids: &[String]) -> GroupResult<Vec<String>> {
        check_lookup(ids, "group_ids", MAX_DELETED_GROUPS)?;
        let c = &mut *self.conn().await?;
        Ok(missing(ids, repo::existing_groups(c, ids).await?))
    }

    /// DeletedMessages: channel, 1:1 and group messages alike, whoever may read them.
    pub async fn deleted_messages(&self, ids: &[String]) -> GroupResult<Vec<String>> {
        check_lookup(ids, "message_ids", MAX_DELETED_MESSAGES)?;
        let c = &mut *self.conn().await?;
        Ok(missing(ids, repo::existing_messages(c, ids).await?))
    }

    /// enrichMessageHistory.
    async fn enrich(c: &mut PgConnection, items: &mut [Message]) -> GroupResult<()> {
        let authors: Vec<String> = items.iter().map(|m| m.user_id.clone()).collect();
        let profiles = repo::public_users(c, &authors).await?;
        for m in items.iter_mut() {
            m.user = Some(
                profiles
                    .get(&m.user_id)
                    .cloned()
                    .ok_or_else(|| bare(Sentinel::NotFound))?,
            );
        }
        let ids: Vec<String> = items.iter().map(|m| m.id.clone()).collect();
        let mut reactions = repo::reactions(c, &ids).await?;
        for m in items.iter_mut() {
            m.reactions = reactions.remove(&m.id).unwrap_or_default();
        }
        let mut attachments = repo::attachments(c, &ids).await?;
        for m in items.iter_mut() {
            m.attachments = attachments.remove(&m.id).unwrap_or_default();
        }
        Ok(())
    }

    /// ListMessages: ascending.
    pub async fn list_messages(
        &self,
        group: &str,
        user: &str,
        before: &str,
        mut limit: i64,
    ) -> GroupResult<Vec<Message>> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        if limit <= 0 || limit > 100 {
            limit = 50;
        }
        let mut items = repo::list_messages(c, group, before, limit).await?;
        items.reverse();
        Self::enrich(c, &mut items).await?;
        Ok(items)
    }

    /// GetMessagesAround.
    pub async fn messages_around(
        &self,
        group: &str,
        user: &str,
        anchor: &str,
        mut limit: i64,
    ) -> GroupResult<(Vec<Message>, bool, bool)> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        if limit <= 0 || limit > 100 {
            limit = 50;
        }
        let (mut items, before, after) = repo::messages_around(c, group, anchor, limit).await?;
        Self::enrich(c, &mut items).await?;
        Ok((items, before, after))
    }

    /// PrepareSend.
    pub async fn prepare_send(
        &self,
        group: &str,
        user: &str,
        req: &mut SendReq,
        hash: &str,
        count: i64,
    ) -> GroupResult<SendOp> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        if let Err(text) = req.validate() {
            return Err(bad(text));
        }
        if !req.payload_ok() {
            return Err(bare(Sentinel::BadRequest));
        }
        let op = repo::prepare_send(c, group, user, &req.client_request_id, hash, count).await?;
        req.request_hash = hash.to_string();
        Ok(op)
    }

    /// SendMessage (JSON): the message committed with its inbox rows.
    pub async fn send_message(
        &self,
        group: &str,
        user: &str,
        req: &SendReq,
    ) -> GroupResult<Message> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, user).await?;
        if let Err(text) = req.validate() {
            return Err(bad(text));
        }
        if req.key_epoch != g.key_epoch {
            return Err(GoError::new(
                Sentinel::Conflict,
                "group encryption key changed",
            ));
        }
        if !req.payload_ok() {
            return Err(bad("invalid encrypted group message payload"));
        }
        if let Some(reply) = &req.reply_to_id
            && repo::message(c, group, reply).await.is_err()
        {
            return Err(bad("reply target not found"));
        }
        let u = Self::user(c, user).await?;
        let mut m = Message {
            group_id: group.to_string(),
            user_id: user.to_string(),
            encryption_version: 1,
            ciphertext: req.ciphertext.clone(),
            sender_device_id: req.sender_device_id.clone(),
            e2ee_metadata: req.e2ee_metadata.clone(),
            key_epoch: req.key_epoch,
            reply_to_id: req.reply_to_id.clone(),
            ..Default::default()
        };
        let mut bound = "";
        if !req.client_request_id.is_empty() {
            let op = repo::send_op(c, group, user, &req.client_request_id).await?;
            if req.request_hash.is_empty()
                || op.request_hash != req.request_hash
                || op.phase != "prepared"
            {
                return Err(bare(Sentinel::Conflict));
            }
            bound = &req.client_request_id;
        }
        m.user = Some(PublicUser::from_user(&u));
        repo::create_message(c, &mut m, bound).await?;
        Ok(m)
    }

    /// EditMessage.
    pub async fn edit_message(
        &self,
        group: &str,
        message: &str,
        user: &str,
        req: &EditReq,
    ) -> GroupResult<Message> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, user).await?;
        if blank(&req.ciphertext) || blank(&req.sender_device_id) {
            return Err(bad("encrypted group message payload is required"));
        }
        if req.key_epoch < 1 {
            return Err(bad("key_epoch is required"));
        }
        if req.key_epoch != g.key_epoch {
            return Err(GoError::new(
                Sentinel::Conflict,
                "group encryption key changed",
            ));
        }
        let m = repo::message(c, group, message).await?;
        if m.user_id != user {
            return Err(bare(Sentinel::Forbidden));
        }
        if req.ciphertext.as_deref().unwrap_or("").len() > 2_000_000 {
            return Err(bad("invalid encrypted group message payload"));
        }
        repo::update_message(c, group, message, user, req).await?;
        let mut m = repo::message(c, group, message).await?;
        let u = Self::user(c, user).await?;
        m.user = Some(PublicUser::from_user(&u));
        let ids = [message.to_string()];
        m.reactions = repo::reactions(c, &ids)
            .await?
            .remove(message)
            .unwrap_or_default();
        m.attachments = repo::attachments(c, &ids)
            .await?
            .remove(message)
            .unwrap_or_default();
        let ids = repo::member_ids(c, group).await?;
        hubcast::to_users(&ids, "group_dm_message_update", &m.to_json());
        Ok(m)
    }

    /// DeleteMessage.
    pub async fn delete_message(&self, group: &str, message: &str, user: &str) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        let m = repo::message(c, group, message).await?;
        if m.user_id != user {
            return Err(bare(Sentinel::Forbidden));
        }
        let ids = [message.to_string()];
        let attachments = repo::attachments(c, &ids).await.unwrap_or_default();
        repo::delete_message(c, group, message, user).await?;
        let urls: Vec<String> = attachments
            .get(message)
            .map(|list| list.iter().map(|a| a.file_url.clone()).collect())
            .unwrap_or_default();
        crate::uploads::remove_files_by_url(&self.upload_dir, &urls).await;
        let ids = match repo::member_ids(c, group).await {
            Ok(ids) => ids,
            Err(e) => {
                crate::logx::Rec::error("service.group_dm", "committed deletion broadcast skipped")
                    .str("group_id", group)
                    .err("err", &e.message())
                    .log();
                return Ok(());
            }
        };
        // map[string]string: keys sorted.
        hubcast::to_users(
            &ids,
            "group_dm_message_delete",
            &Obj::new()
                .str("group_id", group)
                .str("id", message)
                .finish(),
        );
        for id in &ids {
            hubcast::refresh_inbox(c, id).await;
        }
        Self::broadcast_read_states(c, group, &ids).await;
        Ok(())
    }

    /// ToggleReaction, with the author's reaction inbox row.
    pub async fn toggle_reaction(
        &self,
        group: &str,
        message: &str,
        user: &str,
        emoji: &str,
    ) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        let m = repo::message(c, group, message).await?;
        match super::parse_reaction_emoji(emoji) {
            Err(text) => return Err(bad(text)),
            Ok(true) => {
                return Err(bad("server custom emoji are unavailable in group DMs"));
            }
            Ok(false) => {}
        }
        let added = repo::toggle_reaction(c, message, user, emoji).await?;
        let r = repo::reactions(c, &[message.to_string()]).await?;
        let ids = repo::member_ids(c, group).await?;
        // A Go map, keys sorted; a message without reactions has no key: null.
        let reactions = r
            .get(message)
            .map_or_else(|| "null".to_string(), |list| super::reactions_json(list));
        hubcast::to_users(
            &ids,
            "group_dm_reaction_update",
            &Obj::new()
                .str("group_id", group)
                .str("message_id", message)
                .raw("reactions", &reactions)
                .finish(),
        );
        if added && m.user_id != user && ids.contains(&m.user_id) {
            match Self::blocked(c, user, &m.user_id).await {
                Ok(false) => {}
                _ => return Ok(()),
            }
            deliver_reaction_notification(c, &m.user_id, user, &m.id, group, emoji).await;
        }
        Ok(())
    }

    /// MarkRead.
    pub async fn mark_read(
        &self,
        group: &str,
        user: &str,
        message: Option<&str>,
        expected: Option<i64>,
    ) -> GroupResult<ReadState> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        if let Some(id) = message {
            repo::message(c, group, id).await?;
        }
        repo::set_read_cursor(c, group, user, message, false, expected).await?;
        let state = repo::read_state(c, group, user).await?;
        hubcast::to_user(user, "group_dm_read", &state.to_json());
        hubcast::refresh_inbox(c, user).await;
        Ok(state)
    }

    /// MarkUnreadFrom.
    pub async fn mark_unread(
        &self,
        group: &str,
        user: &str,
        message: &str,
        expected: Option<i64>,
    ) -> GroupResult<ReadState> {
        if trim_space(message).is_empty() {
            return Err(bad("message_id is required"));
        }
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        let state = repo::set_read_cursor(c, group, user, Some(message), true, expected).await?;
        hubcast::to_user(user, "group_dm_read", &state.to_json());
        Ok(state)
    }

    /// SetMuted.
    pub async fn set_muted(
        &self,
        group: &str,
        user: &str,
        muted: bool,
        expected: Option<i64>,
    ) -> GroupResult<ReadState> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        let state = repo::set_muted(c, group, user, muted, expected).await?;
        hubcast::to_user(user, "group_dm_read", &state.to_json());
        Ok(state)
    }

    /// SetMessagePinned.
    pub async fn set_pinned(
        &self,
        group: &str,
        user: &str,
        message: &str,
        pinned: bool,
    ) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        repo::set_pinned(c, group, message, user, pinned).await?;
        if let Ok(ids) = repo::member_ids(c, group).await {
            hubcast::to_users(
                &ids,
                "group_dm_pins_update",
                &Obj::new()
                    .str("group_id", group)
                    .str("message_id", message)
                    .bool("pinned", pinned)
                    .finish(),
            );
        }
        Ok(())
    }

    /// ListPinnedMessages.
    pub async fn list_pinned(&self, group: &str, user: &str) -> GroupResult<Vec<Message>> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        let mut items = repo::pinned(c, group, user).await?;
        Self::enrich(c, &mut items).await?;
        Ok(items)
    }

    async fn outcome(
        c: &mut PgConnection,
        group: &str,
        user: &str,
        key: &str,
    ) -> GroupResult<Outcome> {
        if !super::valid_request_id(key) {
            return Err(bare(Sentinel::BadRequest));
        }
        Self::require_member(c, group, user).await?;
        let op = repo::send_op(c, group, user, key).await?;
        if matches!(op.phase.as_str(), "prepared" | "deleted" | "cancelled") {
            return Ok(Outcome {
                operation: op,
                message: None,
            });
        }
        let mut m = repo::message(c, group, &op.message_id).await?;
        if m.user_id != user {
            return Err(bare(Sentinel::NotFound));
        }
        let author = Self::user(c, user).await?;
        m.user = Some(PublicUser::from_user(&author));
        let ids = [m.id.clone()];
        m.attachments = repo::attachments(c, &ids)
            .await?
            .remove(&m.id)
            .unwrap_or_default();
        m.reactions = repo::reactions(c, &ids)
            .await?
            .remove(&m.id)
            .unwrap_or_default();
        Self::require_member(c, group, user).await?;
        Ok(Outcome {
            operation: op,
            message: Some(m),
        })
    }

    /// GetSendOutcome.
    pub async fn send_outcome(&self, group: &str, user: &str, key: &str) -> GroupResult<Outcome> {
        let c = &mut *self.conn().await?;
        Self::outcome(c, group, user, key).await
    }

    /// CompleteSend.
    pub async fn complete_send(
        &self,
        group: &str,
        user: &str,
        key: &str,
        failed: &[i64],
    ) -> GroupResult<SendOp> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        repo::complete_send(c, group, user, key, failed).await
    }

    /// CancelSend: then the actual outcome, whichever side won.
    pub async fn cancel_send(&self, group: &str, user: &str, key: &str) -> GroupResult<Outcome> {
        let c = &mut *self.conn().await?;
        Self::require_member(c, group, user).await?;
        repo::cancel_send(c, group, user, key).await?;
        Self::outcome(c, group, user, key).await
    }

    /// ReconcileSend: after two minutes a committed send's missing upload
    /// positions become failures.
    pub async fn reconcile_send(&self, group: &str, user: &str, key: &str) -> GroupResult<Outcome> {
        for _ in 0..3 {
            let out = self.send_outcome(group, user, key).await?;
            let op = &out.operation;
            let age = now_micros() - op.updated_at.unwrap_or(0);
            if op.phase != "committed" || age < 120_000_000 {
                return Ok(out);
            }
            let mut present = std::collections::HashSet::new();
            for a in out.message.as_ref().map_or(&[][..], |m| &m.attachments[..]) {
                match a.file_key_index {
                    Some(i) if i >= 0 && i < op.file_count => {
                        present.insert(i);
                    }
                    _ => return Err(bare(Sentinel::Conflict)),
                }
            }
            let failed: Vec<i64> = (0..op.file_count)
                .filter(|i| !present.contains(i))
                .collect();
            match self.complete_send(group, user, key, &failed).await {
                Err(e) if e.sentinel == Sentinel::Conflict => continue,
                Err(e) => return Err(e),
                Ok(_) => return self.send_outcome(group, user, key).await,
            }
        }
        Err(bare(Sentinel::Conflict))
    }

    /// GetGroupDeviceRosterMembers, then readDeviceRoster: the roster JSON.
    pub async fn roster(&self, user: &str, group: &str) -> GroupResult<String> {
        let c = &mut *self.conn().await?;
        let before = Self::require_member(c, group, user).await?;
        let ids = repo::member_ids(c, group).await?;
        let after = Self::require_member(c, group, user).await?;
        if before.key_epoch != after.key_epoch {
            return Err(GoError::new(
                Sentinel::Conflict,
                "group encryption key changed",
            ));
        }
        if !ids.iter().any(|id| id == user) {
            return Err(bare(Sentinel::NotFound));
        }
        let roster = crate::devices::read_roster(c, &ids).await?;
        Ok(format!(
            "{},\"key_epoch\":{}}}",
            roster.fields_json(),
            after.key_epoch
        ))
    }

    /// GenerateCallToken up to the token itself, which needs LiveKit.
    pub async fn call_token(&self, group: &str, user: &str) -> GroupResult<()> {
        let c = &mut *self.conn().await?;
        let g = Self::require_member(c, group, user).await?;
        if self.livekit_url.is_empty()
            || self.livekit_key.is_empty()
            || self.livekit_secret.is_empty()
        {
            return Err(GoError::new(
                Sentinel::Internal,
                "group calls are not configured",
            ));
        }
        if g.key_epoch < 0 || g.key_epoch > 9_007_199_254_740_991 {
            return Err(GoError::new(
                Sentinel::Internal,
                "invalid group media key epoch",
            ));
        }
        Self::user(c, user).await?;
        Ok(())
    }
}

/// group_dm_delete {group_id} to one user (map[string]string).
fn group_deleted(user: &str, group: &str) {
    hubcast::to_user(
        user,
        "group_dm_delete",
        &Obj::new().str("group_id", group).finish(),
    );
}

/// group_dm_rekey {group_id, key_epoch} (a Go map, keys sorted).
fn rekey(users: &[String], group: &str, epoch: i64) {
    hubcast::to_users(
        users,
        "group_dm_rekey",
        &Obj::new()
            .str("group_id", group)
            .raw("key_epoch", &epoch.to_string())
            .finish(),
    );
}

/// deliverReactionNotification for a group message: the author's reaction
/// mode (unless "none") gets one inbox row per actor, message and emoji.
/// Failures are only logged.
async fn deliver_reaction_notification(
    c: &mut PgConnection,
    recipient: &str,
    actor: &str,
    message: &str,
    group: &str,
    emoji: &str,
) {
    let raw = match crate::social::repo::preferences_raw(c, recipient).await {
        Ok(raw) => raw,
        Err(e) => {
            crate::logx::Rec::warn("service.reaction", "reaction preference lookup failed")
                .err("err", &crate::logx::err_text(&e))
                .log();
            return;
        }
    };
    let Some(data) = crate::users::prefs::filter(raw.as_bytes()) else {
        crate::logx::Rec::warn("service.reaction", "reaction preference lookup failed")
            .err("err", "read preferences")
            .log();
        return;
    };
    if reaction_mode(data.as_bytes()).as_deref() == Some("none") {
        return;
    }
    let payload = format!(
        "{{\"group_id\":{},\"subtype\":\"reaction\",\"emoji\":{},\"title\":\"New reaction\",\"body\":\"Someone reacted to your message\"}}",
        json_string(group),
        json_string(emoji)
    );
    if let Ok(Some(id)) =
        repo::create_reaction_notification(c, recipient, actor, message, emoji, &payload).await
    {
        // The frame is the struct CreateReactionIfAbsent filled: a failed
        // read-back leaves created_at empty and a failed actor lookup
        // leaves the actor null, and it is sent either way.
        use crate::notifications::push;
        let created_at = push::stored_created_at(c, &id).await;
        let who = push::actor_json(c, actor).await;
        let n = push::Built {
            id: &id,
            user_id: recipient,
            kind: "system",
            actor_id: Some(actor),
            actor: who.as_deref(),
            message_id: Some(message),
            payload: &payload,
            created_at: &created_at,
            ..Default::default()
        };
        push::create(recipient, &n.to_json());
    }
}

/// `notifications.reactionMode` as json.Unmarshal into the nested struct
/// reads it: None for an error anywhere on that path or an empty string.
fn reaction_mode(data: &[u8]) -> Option<String> {
    let root = parse_document(data)?;
    let mut mode = String::new();
    let mut ok = true;
    let w = walk(root, &["notifications"], |_, v| {
        let inner = walk(v, &["reactionMode"], |_, m| str(&mut mode, m));
        ok &= inner.ok;
        true
    });
    (w.ok && ok && !mode.is_empty()).then_some(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strict_decoding() {
        assert!(decode_user_id(b"").is_none());
        assert_eq!(decode_user_id(b"null").as_deref(), Some(""));
        assert_eq!(
            decode_user_id(b" {\"USER_ID\":\"a\"} \n").as_deref(),
            Some("a")
        );
        assert!(decode_user_id(b"{\"user_id\":\"a\",\"x\":1}").is_none());
        assert!(decode_user_id(b"{\"user_id\":\"a\"} {}").is_none());
        assert!(decode_user_id(b"{\"user_id\":1}").is_none());
        assert!(decode_user_id(b"[]").is_none());
        let big = format!("{{\"user_id\":\"a\"}}{}", " ".repeat(MAX_GROUP_BODY));
        assert!(decode_user_id(big.as_bytes()).is_none());
        let c = decode_create(br#"{"name":"n","user_ids":["a","b"],"user_ids":[null]}"#).unwrap();
        assert_eq!(c.user_ids, vec!["a".to_string()]);
    }

    #[test]
    fn reaction_mode_like_go() {
        assert_eq!(reaction_mode(b"{}"), None);
        assert_eq!(
            reaction_mode(br#"{"notifications":{"reactionMode":"none"}}"#).as_deref(),
            Some("none")
        );
        assert_eq!(
            reaction_mode(br#"{"NOTIFICATIONS":{"reactionmode":"none"}}"#).as_deref(),
            Some("none")
        );
        assert_eq!(
            reaction_mode(br#"{"notifications":{"reactionMode":"none"},"x":[1]}"#).as_deref(),
            Some("none")
        );
        assert_eq!(
            reaction_mode(br#"{"notifications":{"reactionMode":"none","other":5}}"#).as_deref(),
            Some("none")
        );
        assert_eq!(
            reaction_mode(br#"{"notifications":{"reactionMode":5}}"#),
            None
        );
        assert_eq!(reaction_mode(br#"{"notifications":5}"#), None);
        assert_eq!(reaction_mode(br#"[]"#), None);
    }
}
