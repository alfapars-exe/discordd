//! services/game_join_service.go and game_join_policy.go: host offers bound
//! to one physical connection and its selected source, the joinable-target
//! view, one-use tickets (30 s) and the policy each step rechecks.

use super::activity::{self, Source};
use super::recipe::{CS2_CANONICAL_GAME_ID, CS2_STEAM_ADAPTER, Recipe};
use super::wire::{OfferInput, uuid_parse};
use super::{Cx, lock_target, now, privacy};
use crate::gojson::{self, Value};
use crate::goresp::{GoError, Obj, Sentinel};
use sha2::Digest;
use sqlx::PgPool;
use std::collections::{BTreeMap, HashMap};
use std::sync::{LazyLock, Mutex, MutexGuard};

const OFFER_TTL: i128 = 90_000_000_000;
const TICKET_TTL: i128 = 30_000_000_000;
const MAX_REVISION: u64 = (1 << 53) - 1;

/// A join failure: a pkg sentinel, or ErrGameJoinExpired.
#[derive(Debug)]
pub enum JoinError {
    Go(GoError),
    Expired,
}

impl From<GoError> for JoinError {
    fn from(e: GoError) -> Self {
        JoinError::Go(e)
    }
}

fn sentinel(s: Sentinel) -> JoinError {
    JoinError::Go(GoError::bare(s))
}

/// services.GameJoinContext.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinContext {
    pub target_user_id: String,
    pub context: String,
    pub server_id: String,
    pub channel_id: String,
}

impl JoinContext {
    /// GameJoinContext.Valid.
    pub fn valid(&self) -> bool {
        !self.target_user_id.is_empty()
            && self.target_user_id.len() <= 256
            && ((self.context == "friend"
                && self.server_id.is_empty()
                && self.channel_id.is_empty())
                || (self.context == "voice"
                    && !self.server_id.is_empty()
                    && !self.channel_id.is_empty()
                    && self.server_id.len() <= 256
                    && self.channel_id.len() <= 256))
    }

    fn fields(&self, o: Obj) -> Obj {
        let mut o = o
            .str("target_user_id", &self.target_user_id)
            .str("context", &self.context);
        if !self.server_id.is_empty() {
            o = o.str("server_id", &self.server_id);
        }
        if !self.channel_id.is_empty() {
            o = o.str("channel_id", &self.channel_id);
        }
        o
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Offer {
    connection: u64,
    incarnation: String,
    source_id: String,
    revision: u64,
    until: i128,
    recipe: Recipe,
}

#[derive(Clone, Debug, PartialEq)]
struct Pending {
    public_id: String,
    viewer: String,
    session: String,
    target: String,
    context: JoinContext,
    offer: Offer,
    until: i128,
}

#[derive(Default)]
struct State {
    offers: HashMap<String, Offer>,
    revisions: HashMap<String, HashMap<u64, u64>>,
    tickets: HashMap<[u8; 32], Pending>,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

/// GameJoinService.mu.
fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    /// pruneLocked.
    fn prune(&mut self) {
        let now = now();
        self.tickets.retain(|_, p| now < p.until);
        self.offers.retain(|_, o| now < o.until);
    }
}

fn time_json(nanos: i128) -> String {
    crate::goresp::json_string(&crate::gotime::rfc3339_nanos(nanos))
}

/// disconnectLocked: the connection's revisions, offer and tickets go.
pub(super) fn disconnect_locked(user: &str, connection: u64) {
    let mut st = state();
    if let Some(m) = st.revisions.get_mut(user) {
        m.remove(&connection);
        if m.is_empty() {
            st.revisions.remove(user);
        }
    }
    if st
        .offers
        .get(user)
        .is_some_and(|o| o.connection == connection)
    {
        st.offers.remove(user);
    }
    st.tickets
        .retain(|_, p| !(p.target == user && p.offer.connection == connection));
}

/// retireObsoleteOfferLocked: an offer whose source is no longer the one
/// selected (or that expired) is retired with its tickets, for good.
pub(super) fn retire_obsolete_offer_locked(user: &str) {
    let Some(o) = state().offers.get(user).cloned() else {
        return;
    };
    if source_locked(user, o.connection, &o.source_id, &o.incarnation).is_some() && now() < o.until
    {
        return;
    }
    let mut st = state();
    if st.offers.get(user) != Some(&o) {
        return;
    }
    st.offers.remove(user);
    st.tickets
        .retain(|_, p| !(p.target == user && p.offer == o));
}

/// sourceLocked: the offering connection's own source, selected, live, of
/// CS2, and the connection still in the hub.
fn source_locked(
    user: &str,
    connection: u64,
    source_id: &str,
    incarnation: &str,
) -> Option<Source> {
    let a = activity::state();
    let now = now();
    let source = a.sources.get(user)?.get(&connection)?;
    if !a
        .connections
        .get(user)
        .is_some_and(|c| c.contains(&connection))
        || now >= source.lease_until
        || source.game.id != source_id
        || source.game.canonical_game_id != CS2_CANONICAL_GAME_ID
        || (!incarnation.is_empty() && source.incarnation != incarnation)
    {
        return None;
    }
    for (id, other) in a.sources.get(user)? {
        if *id != connection && now < other.lease_until && other.changed_at >= source.changed_at {
            return None;
        }
    }
    let source = source.clone();
    if !crate::hub::game_connection_has(user, connection) {
        return None;
    }
    drop(a);
    Some(source)
}

/// validateHost: the connection is a live human session.
async fn validate_host(user: &str, connection: u64) -> Result<(), GoError> {
    let Some(session) = crate::hub::game_connection_session(user, connection) else {
        return Err(GoError::bare(Sentinel::Forbidden));
    };
    let Some(app) = super::app() else {
        return Err(GoError::bare(Sentinel::Forbidden));
    };
    app.auth
        .validate_session(user, &session)
        .await
        .map_err(|e| match e {
            crate::auth::AuthError::Go(e) => e,
            _ => GoError::bare(Sentinel::Internal),
        })
}

/// withHostLive: commit while the host connection is registered.
fn with_host_live<T>(
    user: &str,
    connection: u64,
    commit: impl FnOnce() -> Result<T, JoinError>,
) -> Result<T, JoinError> {
    match crate::hub::game_connection_with(user, connection, commit) {
        Some(r) => r,
        None => Err(sentinel(Sentinel::Forbidden)),
    }
}

/// SetOffer: the `game_join_offer_state` answer to a host's offer.
pub async fn set_offer(cx: Cx, user: &str, connection: u64, input: OfferInput) -> String {
    let answer = |accepted: bool, revision: u64, until: Option<i128>, reason: &str| {
        let mut o = Obj::new()
            .str("request_id", &input.request_id)
            .bool("accepted", accepted)
            .raw("offer_revision", &revision.to_string());
        if let Some(u) = until {
            o = o.raw("expires_at", &time_json(u));
        }
        if !reason.is_empty() {
            o = o.str("reason", reason);
        }
        o.finish()
    };
    let invalid = || answer(false, input.offer_revision, None, "invalid");
    let Some(pool) = super::pool() else {
        return invalid();
    };
    if cx.err()
        || user.is_empty()
        || connection == 0
        || input.activity_epoch != super::epoch()
        || input.canonical_game_id != CS2_CANONICAL_GAME_ID
        || input.offer_revision == 0
        || input.offer_revision > MAX_REVISION
        || !uuid_parse(&input.request_id)
        || !uuid_parse(&input.source_game_id)
        || input.recipe.as_ref().is_some_and(|r| !r.valid())
    {
        return invalid();
    }
    let _guard = lock_target(user).await;
    let Some(source) = source_locked(user, connection, &input.source_game_id, "") else {
        return answer(false, input.offer_revision, None, "stale");
    };
    if !matches!(cx.read(privacy::can_publish(&pool, user)).await, Ok(true)) {
        return answer(false, input.offer_revision, None, "denied");
    }
    if cx.read(validate_host(user, connection)).await.is_err() {
        return answer(false, input.offer_revision, None, "denied");
    }
    if source_locked(user, connection, &input.source_game_id, &source.incarnation).is_none() {
        return answer(false, input.offer_revision, None, "stale");
    }
    let server_revision = {
        let mut a = activity::state();
        let r = a.revisions.entry(user.to_string()).or_insert(0);
        *r += 1;
        *r
    };
    let mut st = state();
    st.prune();
    if input.recipe.is_some() && !st.offers.contains_key(user) && st.offers.len() >= 4096 {
        return answer(false, input.offer_revision, None, "busy");
    }
    let last = st
        .revisions
        .get(user)
        .and_then(|m| m.get(&connection))
        .copied()
        .unwrap_or(0);
    if input.offer_revision <= last {
        st.revisions.entry(user.to_string()).or_default();
        return answer(false, input.offer_revision, None, "stale");
    }
    st.revisions
        .entry(user.to_string())
        .or_default()
        .insert(connection, input.offer_revision);
    st.offers.remove(user);
    let mut until = None;
    if let Some(recipe) = &input.recipe {
        let u = now() + OFFER_TTL;
        st.offers.insert(
            user.to_string(),
            Offer {
                connection,
                incarnation: source.incarnation.clone(),
                source_id: source.game.id.clone(),
                revision: server_revision,
                until: u,
                recipe: recipe.clone(),
            },
        );
        until = Some(u);
    }
    answer(true, server_revision, until, "")
}

/// currentOfferLocked.
fn current_offer_locked(target: &str) -> Result<Offer, JoinError> {
    let Some(o) = state().offers.get(target).cloned() else {
        return Err(sentinel(Sentinel::NotFound));
    };
    if now() >= o.until {
        return Err(JoinError::Expired);
    }
    if source_locked(target, o.connection, &o.source_id, &o.incarnation).is_none() {
        return Err(sentinel(Sentinel::Conflict));
    }
    Ok(o)
}

/// Target: the joinable view of one context, JSON.
pub async fn target(viewer: &str, c: &JoinContext) -> String {
    let not_joinable = || c.fields(Obj::new()).bool("joinable", false).finish();
    if super::pool().is_none() || !c.valid() || viewer == c.target_user_id {
        return not_joinable();
    }
    let _guard = lock_target(&c.target_user_id).await;
    let Ok(o) = current_offer_locked(&c.target_user_id) else {
        return not_joinable();
    };
    let Ok(admit) = authorize(viewer, c).await else {
        return not_joinable();
    };
    if validate_host(&c.target_user_id, o.connection)
        .await
        .is_err()
    {
        return not_joinable();
    }
    if current_offer_locked(&c.target_user_id).ok().as_ref() != Some(&o) {
        return not_joinable();
    }
    let joinable = admit
        .run(|| with_host_live(&c.target_user_id, o.connection, || Ok(())))
        .is_ok();
    if !joinable {
        return not_joinable();
    }
    c.fields(Obj::new())
        .bool("joinable", true)
        .raw("offer_revision", &o.revision.to_string())
        .raw("expires_at", &time_json(o.until))
        .str("adapter", CS2_STEAM_ADAPTER)
        .finish()
}

/// Mint: a one-use ticket for the target's current offer, JSON.
pub async fn mint(
    viewer: &str,
    session: &str,
    c: &JoinContext,
    revision: u64,
) -> Result<String, JoinError> {
    if super::pool().is_none()
        || viewer.is_empty()
        || session.is_empty()
        || viewer == c.target_user_id
        || !c.valid()
    {
        return Err(sentinel(Sentinel::Forbidden));
    }
    let _guard = lock_target(&c.target_user_id).await;
    let o = current_offer_locked(&c.target_user_id)?;
    if revision != o.revision {
        return Err(sentinel(Sentinel::Conflict));
    }
    let admit = authorize(viewer, c).await?;
    validate_host(&c.target_user_id, o.connection).await?;
    if current_offer_locked(&c.target_user_id)? != o {
        return Err(sentinel(Sentinel::Conflict));
    }
    let mut secret = [0u8; 32];
    getrandom::fill(&mut secret).map_err(|_| sentinel(Sentinel::Internal))?;
    use base64::Engine;
    let ticket = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(secret);
    let until = (now() + TICKET_TTL).min(o.until);
    let id = uuid::Uuid::new_v4().to_string();
    let key: [u8; 32] = sha2::Sha256::digest(ticket.as_bytes()).into();
    admit.run(|| {
        with_host_live(&c.target_user_id, o.connection, || {
            let mut st = state();
            st.prune();
            if st.tickets.len() >= 8192 {
                return Err(sentinel(Sentinel::Conflict));
            }
            if st.tickets.values().filter(|p| p.viewer == viewer).count() >= 8 {
                return Err(sentinel(Sentinel::Conflict));
            }
            if now() >= until {
                return Err(JoinError::Expired);
            }
            st.tickets.insert(
                key,
                Pending {
                    public_id: id.clone(),
                    viewer: viewer.to_string(),
                    session: session.to_string(),
                    target: c.target_user_id.clone(),
                    context: c.clone(),
                    offer: o.clone(),
                    until,
                },
            );
            Ok(())
        })
    })?;
    Ok(Obj::new()
        .str("ticket_id", &id)
        .str("ticket", &ticket)
        .str("viewer_user_id", viewer)
        .str("target_user_id", &c.target_user_id)
        .raw("offer_revision", &o.revision.to_string())
        .raw("expires_at", &time_json(until))
        .str("adapter", CS2_STEAM_ADAPTER)
        .finish())
}

/// Consume: the recipe behind a ticket, once, JSON.
pub async fn consume(viewer: &str, session: &str, ticket: &str) -> Result<String, JoinError> {
    if ticket.len() != 43 || super::pool().is_none() {
        return Err(sentinel(Sentinel::NotFound));
    }
    let key: [u8; 32] = sha2::Sha256::digest(ticket.as_bytes()).into();
    let Some(p) = state().tickets.get(&key).cloned() else {
        return Err(sentinel(Sentinel::NotFound));
    };
    if p.viewer != viewer || p.session != session {
        return Err(sentinel(Sentinel::Forbidden));
    }
    let _guard = lock_target(&p.target).await;
    if now() >= p.until {
        return Err(JoinError::Expired);
    }
    let o = current_offer_locked(&p.target)?;
    if o != p.offer {
        return Err(sentinel(Sentinel::Conflict));
    }
    let admit = authorize(viewer, &p.context).await?;
    validate_host(&p.target, o.connection).await?;
    if current_offer_locked(&p.target)? != o {
        return Err(sentinel(Sentinel::Conflict));
    }
    admit.run(|| {
        with_host_live(&p.target, o.connection, || {
            let mut st = state();
            if st.tickets.get(&key) != Some(&p) {
                return Err(sentinel(Sentinel::NotFound));
            }
            if now() >= p.until {
                return Err(JoinError::Expired);
            }
            st.tickets.remove(&key);
            Ok(())
        })
    })?;
    Ok(Obj::new()
        .str("ticket_id", &p.public_id)
        .str("viewer_user_id", viewer)
        .str("target_user_id", &p.target)
        .raw("offer_revision", &o.revision.to_string())
        .raw("expires_at", &time_json(p.until))
        .raw("recipe", &o.recipe.to_json())
        .finish())
}

// ---------------------------------------------------------------- policy

/// The admission closure Authorize returns: a friend join commits as is; a
/// voice join rechecks both voice sessions (same channel, same join, same
/// channel generation) and commits under the voice lock.
pub enum Admission {
    Friend,
    Voice {
        viewer: String,
        target: String,
        server: String,
        channel: String,
        captured: [(std::time::SystemTime, u64); 2],
    },
}

impl Admission {
    pub fn run<T>(&self, commit: impl FnOnce() -> Result<T, JoinError>) -> Result<T, JoinError> {
        match self {
            Admission::Friend => commit(),
            Admission::Voice {
                viewer,
                target,
                server,
                channel,
                captured,
            } => {
                let Some(v) = crate::voice::get() else {
                    return Err(sentinel(Sentinel::Forbidden));
                };
                let l = v.lock();
                let (Some(a), Some(b)) = (l.st.states.get(viewer), l.st.states.get(target)) else {
                    return Err(sentinel(Sentinel::Forbidden));
                };
                if a.server_id != *server
                    || b.server_id != *server
                    || a.channel_id != *channel
                    || b.channel_id != *channel
                    || (a.joined_at, a.channel_generation) != captured[0]
                    || (b.joined_at, b.channel_generation) != captured[1]
                {
                    return Err(sentinel(Sentinel::Forbidden));
                }
                commit()
            }
        }
    }
}

/// voiceService.GameJoinVoiceAdmission: both users in the channel now.
fn voice_admission(
    viewer: &str,
    target: &str,
    server: &str,
    channel: &str,
) -> Result<Admission, JoinError> {
    let Some(v) = crate::voice::get() else {
        return Err(sentinel(Sentinel::Forbidden));
    };
    let l = v.lock();
    let (Some(a), Some(b)) = (l.st.states.get(viewer), l.st.states.get(target)) else {
        return Err(sentinel(Sentinel::Forbidden));
    };
    if a.server_id != server
        || b.server_id != server
        || a.channel_id != channel
        || b.channel_id != channel
    {
        return Err(sentinel(Sentinel::Forbidden));
    }
    Ok(Admission::Voice {
        viewer: viewer.to_string(),
        target: target.to_string(),
        server: server.to_string(),
        channel: channel.to_string(),
        captured: [
            (a.joined_at, a.channel_generation),
            (b.joined_at, b.channel_generation),
        ],
    })
}

/// The join policy's preference fields: json.Unmarshal into
/// `struct{Privacy struct{Share, Friends, Voice bool; Ignored
/// map[string]bool}}` (keys case-insensitive, null leaves a bool and
/// resets the map, any type error fails).
struct JoinPrefs {
    share: bool,
    friends: bool,
    voice: bool,
    ignored: BTreeMap<String, bool>,
}

fn join_prefs(data: &[u8]) -> Option<JoinPrefs> {
    let mut p = JoinPrefs {
        share: false,
        friends: false,
        voice: false,
        ignored: BTreeMap::new(),
    };
    if data.is_empty() {
        return Some(p);
    }
    let members = match gojson::parse_document(data)? {
        Value::Null => return Some(p),
        Value::Object(m) => m,
        _ => return None,
    };
    let mut ok = true;
    for (key, value) in members {
        if gojson::fold(&key) != "privacy" {
            continue;
        }
        match value {
            Value::Null => {}
            Value::Object(inner) => {
                for (k, v) in inner {
                    let dst = match gojson::fold(&k).as_str() {
                        "sharegameactivity" => &mut p.share,
                        "allowfriendstojoingame" => &mut p.friends,
                        "allowvoiceparticipantstojoingame" => &mut p.voice,
                        "ignoredusers" => {
                            match v {
                                Value::Null => p.ignored.clear(),
                                Value::Object(entries) => {
                                    for (id, flag) in entries {
                                        match flag {
                                            Value::Bool(b) => {
                                                p.ignored.insert(id, b);
                                            }
                                            Value::Null => {
                                                p.ignored.insert(id, false);
                                            }
                                            _ => ok = false,
                                        }
                                    }
                                }
                                _ => ok = false,
                            }
                            continue;
                        }
                        _ => continue,
                    };
                    match v {
                        Value::Null => {}
                        Value::Bool(b) => *dst = b,
                        _ => ok = false,
                    }
                }
            }
            _ => ok = false,
        }
    }
    ok.then_some(p)
}

fn internal(e: sqlx::Error) -> JoinError {
    JoinError::Go(GoError::from(e))
}

/// The account gates for one side: present, human, not suspended, not
/// disabled.
async fn account_ok(pool: &PgPool, user: &str) -> Result<bool, JoinError> {
    let mut conn = pool.acquire().await.map_err(internal)?;
    let Some(u) = crate::auth::repo::user_by_id(&mut conn, user)
        .await
        .map_err(internal)?
    else {
        return Err(sentinel(Sentinel::NotFound));
    };
    if u.is_bot || u.is_platform_banned {
        return Ok(false);
    }
    let row: Option<Option<i64>> = sqlx::query_scalar(
        "SELECT a.disabled_at FROM users u LEFT JOIN account_lifecycle a ON a.user_id=u.id WHERE u.id=$1",
    )
    .bind(user)
    .fetch_optional(&mut *conn)
    .await
    .map_err(internal)?;
    match row {
        None => Err(sentinel(Sentinel::NotFound)),
        Some(disabled) => Ok(disabled.is_none()),
    }
}

/// gameJoinPolicy.Authorize: fresh checks of both accounts, the activity
/// view, both users' join preferences, then the friendship or the voice
/// channel (both in it, members, not banned, View and Connect).
pub async fn authorize(viewer: &str, c: &JoinContext) -> Result<Admission, JoinError> {
    let deny = || Err(sentinel(Sentinel::Forbidden));
    let Some(pool) = super::pool() else {
        return deny();
    };
    if !c.valid() || viewer.is_empty() || viewer == c.target_user_id {
        return deny();
    }
    let target = c.target_user_id.as_str();
    for id in [viewer, target] {
        if !account_ok(&pool, id).await? {
            return deny();
        }
    }
    if !privacy::can_view(&pool, viewer, target, &c.server_id).await? {
        return deny();
    }
    let mut target_join = false;
    for id in [viewer, target] {
        let data = privacy::preferences(&pool, id).await?;
        let prefs = join_prefs(data.as_bytes()).ok_or_else(|| {
            JoinError::Go(GoError::chain(
                Sentinel::Internal,
                "invalid join preferences",
            ))
        })?;
        let other = if id == viewer { target } else { viewer };
        if prefs.ignored.get(other) == Some(&true) {
            return deny();
        }
        if id == target {
            if !prefs.share {
                return deny();
            }
            target_join =
                (c.context == "friend" && prefs.friends) || (c.context == "voice" && prefs.voice);
        }
    }
    if !target_join {
        return deny();
    }
    if c.context == "friend" {
        return match privacy::friendship_status(&pool, viewer, target).await? {
            None => Err(sentinel(Sentinel::NotFound)),
            Some(s) if s == "accepted" => Ok(Admission::Friend),
            Some(_) => deny(),
        };
    }
    let admission = voice_admission(viewer, target, &c.server_id, &c.channel_id)?;
    let community: Option<i32> =
        sqlx::query_scalar("SELECT is_community FROM servers WHERE id = $1")
            .bind(&c.server_id)
            .fetch_optional(&pool)
            .await
            .map_err(|e| JoinError::Go(crate::goresp::internal("failed to get server", e)))?;
    match community {
        None => return Err(sentinel(Sentinel::NotFound)),
        Some(1) => return deny(),
        Some(_) => {}
    }
    // Given back before each of the reads below, which take their own: as
    // many joins as the pool has connections would wait for each other.
    let mut conn = pool.acquire().await.map_err(internal)?;
    let channel = crate::servers::repo::channel_by_id(&mut conn, &c.channel_id).await;
    drop(conn);
    let Some(channel) = channel.map_err(internal)? else {
        return Err(sentinel(Sentinel::NotFound));
    };
    if channel.server_id != c.server_id || channel.kind != "voice" {
        return deny();
    }
    for id in [viewer, target] {
        if !privacy::is_member(&pool, &c.server_id, id).await? {
            return deny();
        }
        if privacy::is_banned(&pool, &c.server_id, id).await? {
            return deny();
        }
    }
    let mut conn = pool.acquire().await.map_err(internal)?;
    use crate::servers::perm;
    let connect = perm::bit("PermConnectVoice").unwrap_or(0);
    for id in [viewer, target] {
        let p = crate::servers::overrides::resolve_channel(&mut conn, id, &c.channel_id)
            .await
            .map_err(|e| JoinError::Go(GoError::chain(Sentinel::Internal, e)))?;
        if !perm::has(p, perm::VIEW_CHANNEL) || !perm::has(p, connect) {
            return deny();
        }
    }
    Ok(admission)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contexts() {
        let mut c = JoinContext {
            target_user_id: "t".into(),
            context: "friend".into(),
            ..JoinContext::default()
        };
        assert!(c.valid());
        c.server_id = "s".into();
        assert!(!c.valid());
        c.context = "voice".into();
        assert!(!c.valid());
        c.channel_id = "c".into();
        assert!(c.valid());
    }

    #[test]
    fn join_preferences() {
        let p = join_prefs(
            br#"{"privacy":{"shareGameActivity":true,"AllowFriendsToJoinGame":true,"ignoredUsers":{"x":true}}}"#,
        )
        .unwrap();
        assert!(p.share && p.friends && !p.voice);
        assert_eq!(p.ignored.get("x"), Some(&true));
        assert!(join_prefs(br#"{"privacy":{"shareGameActivity":1}}"#).is_none());
        assert!(join_prefs(br#"{"privacy":[]}"#).is_none());
        assert!(!join_prefs(br#"{"privacy":null}"#).unwrap().share);
    }
}
