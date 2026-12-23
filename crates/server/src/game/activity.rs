//! services/game_activity_service.go and game_activity_transition.go: the
//! per-connection sources, the selected activity per user, the grants each
//! viewer holds and the `game_activity_update` frames that open and revoke
//! them.

use super::wire::ClientGame;
use super::{Cx, lock_target, lock_target_until, now, privacy};
use crate::goresp::Obj;
use crate::hub::{Frame, publish};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{LazyLock, Mutex, MutexGuard};

/// gameActivityLease.
pub(super) const LEASE: i128 = 90_000_000_000;

#[derive(Clone, Debug)]
pub(super) struct Source {
    pub incarnation: String,
    pub game: ClientGame,
    pub changed_at: i128,
    pub lease_until: i128,
}

/// ws.GameActivityGame.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct PubGame {
    id: String,
    name: String,
    canonical_game_id: String,
    started_at: String,
}

impl PubGame {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("name", &self.name)
            .str("started_at", &self.started_at);
        if !self.canonical_game_id.is_empty() {
            o = o.str("canonical_game_id", &self.canonical_game_id);
        }
        o.finish()
    }
}

#[derive(Clone, Default)]
struct Published {
    game: Option<PubGame>,
    active: bool,
}

/// (viewer, server) — gameActivityGrant.
type Grant = (String, String);

#[derive(Default)]
pub(super) struct State {
    pub sources: HashMap<String, HashMap<u64, Source>>,
    pub connections: HashMap<String, HashSet<u64>>,
    last_sequences: HashMap<String, HashMap<u64, u64>>,
    grants: HashMap<String, BTreeSet<Grant>>,
    pub revisions: HashMap<String, u64>,
    published: HashMap<String, Published>,
    reconcile_cursor: String,
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));

/// GameActivityService.mu: never held across an await.
pub(super) fn state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

impl State {
    /// selectedLocked: the live source that changed last.
    fn selected(&self, user: &str, now: i128) -> Option<PubGame> {
        let mut selected: Option<&Source> = None;
        for source in self.sources.get(user).into_iter().flat_map(|m| m.values()) {
            if now >= source.lease_until {
                continue;
            }
            if selected.is_none_or(|s| source.changed_at > s.changed_at) {
                selected = Some(source);
            }
        }
        selected.map(|s| PubGame {
            id: s.game.id.clone(),
            name: s.game.name.clone(),
            canonical_game_id: s.game.canonical_game_id.clone(),
            started_at: crate::gotime::rfc3339_nanos(s.changed_at),
        })
    }

    /// selectedTransitionLocked: the update's own source is still the one
    /// selected, and no other live source is as new (ties fail closed).
    fn selected_transition(
        &self,
        target: &str,
        connection: u64,
        incarnation: &str,
        now: i128,
    ) -> bool {
        let Some(sources) = self.sources.get(target) else {
            return false;
        };
        let Some(source) = sources.get(&connection) else {
            return false;
        };
        if source.incarnation != incarnation || now >= source.lease_until {
            return false;
        }
        !sources.iter().any(|(id, o)| {
            *id != connection && now < o.lease_until && o.changed_at >= source.changed_at
        })
    }

    fn remove_source(&mut self, user: &str, connection: u64) {
        if let Some(by) = self.sources.get_mut(user) {
            by.remove(&connection);
            if by.is_empty() {
                self.sources.remove(user);
            }
        }
    }
}

/// deliverActivityTransition: the next revision of the target, to every
/// connection of the viewer.
fn deliver(viewer: &str, target: &str, server: &str, game: Option<&PubGame>, transition: bool) {
    let revision = {
        let mut st = state();
        let r = st.revisions.entry(target.to_string()).or_insert(0);
        *r += 1;
        *r
    };
    let mut o = Obj::new().str("user_id", target);
    if !server.is_empty() {
        o = o.str("server_id", server);
    }
    o = o
        .raw(
            "game",
            &game.map_or_else(|| "null".to_string(), PubGame::to_json),
        )
        .raw("revision", &revision.to_string())
        .str("epoch", super::epoch());
    if transition && game.is_some() && server.is_empty() && viewer != target {
        o = o.bool("transition", true);
    }
    publish::to_users(
        &[viewer.to_string()],
        Frame {
            op: "game_activity_update",
            data: &o.finish(),
            ..Frame::default()
        },
    );
}

/// Connect.
pub async fn connect(user: &str, connection: u64) {
    if user.is_empty() || connection == 0 {
        return;
    }
    let _guard = lock_target(user).await;
    let mut st = state();
    st.connections
        .entry(user.to_string())
        .or_default()
        .insert(connection);
    st.last_sequences
        .entry(user.to_string())
        .or_default()
        .insert(connection, 0);
}

/// Update.
pub async fn update(cx: Cx, user: &str, connection: u64, sequence: u64, game: Option<ClientGame>) {
    if user.is_empty() || connection == 0 {
        return;
    }
    let Some(pool) = super::pool() else { return };
    let _guard = lock_target(user).await;
    {
        let mut st = state();
        let known = st
            .connections
            .get(user)
            .is_some_and(|c| c.contains(&connection));
        let last = st
            .last_sequences
            .get(user)
            .and_then(|m| m.get(&connection))
            .copied()
            .unwrap_or(0);
        if !known || sequence <= last {
            return;
        }
        st.last_sequences
            .entry(user.to_string())
            .or_default()
            .insert(connection, sequence);
    }
    let Some(game) = game else {
        state().remove_source(user, connection);
        reconcile_locked(cx, user, None).await;
        return;
    };
    if !matches!(cx.read(privacy::can_publish(&pool, user)).await, Ok(true)) {
        state().sources.remove(user);
        reconcile_locked(cx, user, None).await;
        return;
    }
    let (notify, incarnation) = {
        let mut st = state();
        let now = now();
        let old = st
            .sources
            .get(user)
            .and_then(|m| m.get(&connection))
            .cloned();
        let (changed, notify) = match &old {
            None => (true, true),
            Some(o) => {
                let expired = now >= o.lease_until;
                (
                    o.game.id != game.id
                        || o.game.name != game.name
                        || o.game.canonical_game_id != game.canonical_game_id
                        || expired,
                    o.game.id != game.id
                        || o.game.canonical_game_id != game.canonical_game_id
                        || expired,
                )
            }
        };
        let (started, incarnation) = match (&old, changed) {
            (Some(o), false) => (o.changed_at, o.incarnation.clone()),
            _ => (now, uuid::Uuid::new_v4().to_string()),
        };
        st.sources.entry(user.to_string()).or_default().insert(
            connection,
            Source {
                incarnation: incarnation.clone(),
                game,
                changed_at: started,
                lease_until: now + LEASE,
            },
        );
        (notify, incarnation)
    };
    let transition = notify.then_some((connection, incarnation));
    reconcile_locked(cx, user, transition).await;
}

/// Disconnect.
pub async fn disconnect(cx: Cx, user: &str, connection: u64) {
    let _guard = lock_target(user).await;
    {
        let mut st = state();
        let Some(conns) = st.connections.get_mut(user) else {
            return;
        };
        if !conns.remove(&connection) {
            return;
        }
        if conns.is_empty() {
            st.connections.remove(user);
            st.last_sequences.remove(user);
        } else if let Some(m) = st.last_sequences.get_mut(user) {
            m.remove(&connection);
        }
        st.remove_source(user, connection);
    }
    super::join::disconnect_locked(user, connection);
    reconcile_locked(cx, user, None).await;
}

/// Snapshot: the activity each target lets this viewer see, per context.
pub async fn snapshot(cx: Cx, viewer: &str) {
    let Some(pool) = super::pool() else { return };
    let mut ids: Vec<String> = state().sources.keys().cloned().collect();
    ids.sort();
    for target in ids {
        let _guard = lock_target(&target).await;
        let Some(game) = state().selected(&target, now()) else {
            continue;
        };
        for server in contexts_for_viewer(cx, &pool, &target, viewer).await {
            if matches!(
                cx.read(privacy::can_view(&pool, viewer, &target, &server))
                    .await,
                Ok(true)
            ) {
                state()
                    .grants
                    .entry(target.clone())
                    .or_default()
                    .insert((viewer.to_string(), server.clone()));
                deliver(viewer, &target, &server, Some(&game), false);
            }
        }
    }
}

/// contextsForViewer.
async fn contexts_for_viewer(
    cx: Cx,
    pool: &sqlx::PgPool,
    target: &str,
    viewer: &str,
) -> Vec<String> {
    if viewer == target {
        return vec![String::new()];
    }
    let mut result = Vec::new();
    if let Ok(friends) = cx.read(privacy::accepted_friends(pool, target)).await
        && friends.iter().any(|f| f == viewer)
    {
        result.push(String::new());
    }
    if let Ok(servers) = cx.read(privacy::user_servers(pool, target)).await {
        for server in servers {
            if matches!(
                cx.read(privacy::is_member(pool, &server, viewer)).await,
                Ok(true)
            ) {
                result.push(server);
            }
        }
    }
    result
}

/// ReconcileTarget.
pub async fn reconcile_target(cx: Cx, user: &str) {
    let _guard = lock_target(user).await;
    reconcile_locked(cx, user, None).await;
}

/// MembershipAdded: the server's active members, then the joining user.
pub async fn membership_added(cx: Cx, server: &str, user: &str) {
    if server.is_empty() || user.is_empty() {
        return;
    }
    let Some(pool) = super::pool() else { return };
    let members = cx.read(privacy::member_ids(&pool, server)).await;
    let Ok(members) = members
        .map_err(|_| ())
        .and_then(|m| if cx.err() { Err(()) } else { Ok(m) })
    else {
        reconcile_target(cx, user).await;
        return;
    };
    let active: HashSet<String> = state().sources.keys().cloned().collect();
    for member in members {
        if cx.err() {
            return;
        }
        if active.contains(&member) {
            reconcile_target(cx, &member).await;
        }
    }
    reconcile_target(cx, user).await;
}

/// MembershipRemoved: revokes the server grants the user held, then
/// reconciles the user's own activity.
pub async fn membership_removed(cx: Cx, server: &str, user: &str) {
    if server.is_empty() || user.is_empty() {
        return;
    }
    let grant = (user.to_string(), server.to_string());
    let mut targets: Vec<String> = state()
        .grants
        .iter()
        .filter(|(_, g)| g.contains(&grant))
        .map(|(t, _)| t.clone())
        .collect();
    targets.sort();
    for target in targets {
        let _guard = lock_target(&target).await;
        let present = {
            let mut st = state();
            let present = st.grants.get_mut(&target).is_some_and(|g| g.remove(&grant));
            if st.grants.get(&target).is_some_and(BTreeSet::is_empty) {
                st.grants.remove(&target);
            }
            present
        };
        if present {
            deliver(user, &target, server, None, false);
        }
    }
    reconcile_target(cx, user).await;
}

/// ServerDeleted: every grant in the server is revoked.
pub async fn server_deleted(server: &str) {
    if server.is_empty() {
        return;
    }
    let mut targets: Vec<String> = state()
        .grants
        .iter()
        .filter(|(_, g)| g.iter().any(|(_, s)| s == server))
        .map(|(t, _)| t.clone())
        .collect();
    targets.sort();
    for target in targets {
        let _guard = lock_target(&target).await;
        let revoked: Vec<String> = {
            let mut st = state();
            let mut revoked = Vec::new();
            if let Some(g) = st.grants.get_mut(&target) {
                g.retain(|(viewer, s)| {
                    if s == server {
                        revoked.push(viewer.clone());
                        false
                    } else {
                        true
                    }
                });
                if g.is_empty() {
                    st.grants.remove(&target);
                }
            }
            revoked
        };
        for viewer in revoked {
            deliver(&viewer, &target, server, None, false);
        }
    }
}

/// ExpireAndReconcile: drops expired sources (reconciling at once), then
/// re-evaluates up to 32 active targets from a rotating cursor.
pub async fn expire_and_reconcile(cx: Cx) {
    if cx.err() {
        return;
    }
    let mut all: Vec<String> = state().sources.keys().cloned().collect();
    all.sort();
    let now = now();
    for user in all {
        if cx.err() {
            return;
        }
        let Some(_guard) = lock_target_until(cx, &user).await else {
            return;
        };
        let expired = {
            let mut st = state();
            let mut expired = false;
            if let Some(by) = st.sources.get_mut(&user) {
                by.retain(|_, s| {
                    let live = now < s.lease_until;
                    expired |= !live;
                    live
                });
                if by.is_empty() {
                    st.sources.remove(&user);
                }
            }
            expired
        };
        if expired {
            reconcile_locked(cx, &user, None).await;
        }
    }
    let (ids, start, limit) = {
        let st = state();
        let mut ids: Vec<String> = st.sources.keys().cloned().collect();
        ids.sort();
        let mut start = 0;
        if !st.reconcile_cursor.is_empty() && !ids.is_empty() {
            start = ids.partition_point(|id| id.as_str() < st.reconcile_cursor.as_str());
            if start < ids.len() && ids[start] <= st.reconcile_cursor {
                start += 1;
            }
            if start >= ids.len() {
                start = 0;
            }
        }
        let limit = ids.len().min(32);
        (ids, start, limit)
    };
    for i in 0..limit {
        if cx.err() {
            return;
        }
        let user = &ids[(start + i) % ids.len()];
        let Some(_guard) = lock_target_until(cx, user).await else {
            return;
        };
        let exists = state().sources.contains_key(user);
        if exists {
            reconcile_locked(cx, user, None).await;
        }
    }
    if limit > 0 {
        state().reconcile_cursor = ids[(start + limit - 1) % ids.len()].clone();
    }
}

/// revokeTargetLocked: every known grant ends, without a database read.
fn revoke_locked(target: &str) {
    let grants = {
        let mut st = state();
        st.published
            .insert(target.to_string(), Published::default());
        st.grants.remove(target).unwrap_or_default()
    };
    for (viewer, server) in grants {
        deliver(&viewer, target, &server, None, false);
    }
}

/// reconcileTargetLocked (the caller holds the target lock): re-evaluates
/// the previous grants and every current candidate (the user, accepted
/// friends, members of each shared server), opening, refreshing and
/// revoking as the policy now decides.
pub(super) async fn reconcile_locked(cx: Cx, target: &str, transition: Option<(u64, String)>) {
    super::join::retire_obsolete_offer_locked(target);
    let Some(pool) = super::pool() else { return };
    let (mut game, old_published, old_grants) = {
        let st = state();
        (
            st.selected(target, now()),
            st.published.get(target).cloned().unwrap_or_default(),
            st.grants.get(target).cloned().unwrap_or_default(),
        )
    };
    let mut active = game.is_some();
    if active && !matches!(cx.read(privacy::can_publish(&pool, target)).await, Ok(true)) {
        state().sources.remove(target);
        active = false;
        game = None;
    }
    let mut candidates: BTreeSet<Grant> = old_grants.clone();
    candidates.insert((target.to_string(), String::new()));
    let friends = cx.read(privacy::accepted_friends(&pool, target)).await;
    if cx.err() {
        revoke_locked(target);
        return;
    }
    if let Ok(friends) = friends {
        for f in friends {
            candidates.insert((f, String::new()));
        }
    }
    let servers = cx.read(privacy::user_servers(&pool, target)).await;
    if cx.err() {
        revoke_locked(target);
        return;
    }
    if let Ok(servers) = servers {
        for server in servers {
            if cx.err() {
                revoke_locked(target);
                return;
            }
            let members = cx.read(privacy::member_ids(&pool, &server)).await;
            if cx.err() {
                revoke_locked(target);
                return;
            }
            if let Ok(members) = members {
                for viewer in members {
                    candidates.insert((viewer, server.clone()));
                }
            }
        }
    }
    let state_changed = old_published.active != active
        || (active
            && match (&old_published.game, &game) {
                (Some(a), Some(b)) => a != b,
                _ => true,
            });
    let mut next: BTreeSet<Grant> = BTreeSet::new();
    for grant in candidates {
        if cx.err() {
            revoke_locked(target);
            return;
        }
        let (viewer, server) = &grant;
        if viewer.is_empty() {
            continue;
        }
        let allowed = active
            && matches!(
                cx.read(privacy::can_view(&pool, viewer, target, server))
                    .await,
                Ok(true)
            );
        if cx.err() {
            revoke_locked(target);
            return;
        }
        if allowed {
            if state_changed || !old_grants.contains(&grant) {
                let live = server.is_empty()
                    && viewer != target
                    && transition.as_ref().is_some_and(|(conn, inc)| {
                        state().selected_transition(target, *conn, inc, now())
                    });
                deliver(viewer, target, server, game.as_ref(), live);
            }
            next.insert(grant);
        } else if old_grants.contains(&grant) {
            deliver(viewer, target, server, None, false);
        }
    }
    let mut st = state();
    if next.is_empty() {
        st.grants.remove(target);
    } else {
        st.grants.insert(target.to_string(), next);
    }
    st.published
        .insert(target.to_string(), Published { game, active });
}
