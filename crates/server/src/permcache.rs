//! The three in-memory caches Go keeps on the request hot paths, with Go's
//! TTLs, keys and invalidation rules:
//!
//! - `AUTH_USERS` (middleware/auth_user_cache.go): the authenticated user
//!   row by id for 30 s, password hash cleared. Invalidated by
//!   `invalidate_user` exactly where Go calls UserCacheInvalidator.
//! - `SERVER_PERMS` (middleware/permission_cache.go): the OR of a member's
//!   role bits per `user:server` for 5 s, read by the PermissionMiddleware
//!   gate.
//! - `CHANNEL_PERMS` (services/channel_permission_cache.go): a user's
//!   effective bits on a channel, with the channel whose overrides decided
//!   them (a thread's parent), for 30 s.
//!
//! Go's PermissionInvalidator composite (channel cache, then server cache)
//! is `invalidate_permissions`; an override change is `invalidate_channel`.
//! Like pkg/cache.TTLCache, an expired entry is a miss but stays until the
//! cleanup sweep (`start_sweeper`, Go's cleanup intervals); there is no size
//! limit. The permission caches carry Go's revision counter: an invalidation
//! during a database read discards that read, three such losses end in
//! ErrForbidden.

use crate::auth::user::User;
use sqlx::{PgConnection, PgPool};
use std::borrow::Borrow;
use std::collections::HashMap;
use std::hash::Hash;
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// userCacheTTL.
pub const USER_TTL: Duration = Duration::from_secs(30);
/// middleware permCacheTTL.
pub const SERVER_PERM_TTL: Duration = Duration::from_secs(5);
/// services permCacheTTL.
pub const CHANNEL_PERM_TTL: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// pkg/cache.TTLCache.
pub struct TtlCache<K, V> {
    ttl: Duration,
    entries: Mutex<HashMap<K, (V, Instant)>>,
}

impl<K: Eq + Hash, V: Clone> TtlCache<K, V> {
    pub fn new(ttl: Duration) -> Self {
        TtlCache {
            ttl,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// Get: the value if present and not expired; an expired entry is left
    /// for the sweep.
    pub fn get<Q>(&self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        let entries = lock(&self.entries);
        let (value, expires) = entries.get(key)?;
        (Instant::now() <= *expires).then(|| value.clone())
    }

    pub fn set(&self, key: K, value: V) {
        let expires = Instant::now() + self.ttl;
        lock(&self.entries).insert(key, (value, expires));
    }

    pub fn delete<Q>(&self, key: &Q)
    where
        K: Borrow<Q>,
        Q: Eq + Hash + ?Sized,
    {
        lock(&self.entries).remove(key);
    }

    /// DeleteEntriesFunc.
    pub fn delete_where(&self, mut drop: impl FnMut(&K, &V) -> bool) {
        lock(&self.entries).retain(|k, (v, _)| !drop(k, v));
    }

    pub fn clear(&self) {
        lock(&self.entries).clear();
    }

    /// evictExpired.
    pub fn evict_expired(&self) {
        let now = Instant::now();
        lock(&self.entries).retain(|_, (_, expires)| now <= *expires);
    }

    /// Len: every entry, expired ones included.
    #[cfg(test)]
    pub fn len(&self) -> usize {
        lock(&self.entries).len()
    }
}

/// Why a cached permission read failed.
#[derive(Debug)]
pub enum PermError {
    Db(sqlx::Error),
    /// Three reads in a row were superseded by invalidations (pkg.ErrForbidden).
    Superseded,
}

impl std::fmt::Display for PermError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PermError::Db(e) => e.fmt(f),
            PermError::Superseded => f.write_str("forbidden"),
        }
    }
}

// ---------------------------------------------------------------- users

/// AuthUserCache.
pub struct AuthUserCache {
    entries: TtlCache<String, User>,
}

impl AuthUserCache {
    pub fn new() -> Self {
        AuthUserCache {
            entries: TtlCache::new(USER_TTL),
        }
    }

    pub fn get(&self, id: &str) -> Option<User> {
        self.entries.get(id)
    }

    /// Stores the user with the password hash cleared.
    pub fn set(&self, mut user: User) {
        user.password_hash.clear();
        self.entries.set(user.id.clone(), user);
    }

    pub fn invalidate_user(&self, id: &str) {
        self.entries.delete(id);
    }
}

impl Default for AuthUserCache {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- server permissions

/// middleware.PermissionCache: `user:server` -> the OR of the member's roles.
pub struct ServerPermCache {
    revision: Mutex<u64>,
    entries: TtlCache<String, i64>,
}

impl ServerPermCache {
    pub fn new() -> Self {
        ServerPermCache {
            revision: Mutex::new(0),
            entries: TtlCache::new(SERVER_PERM_TTL),
        }
    }

    fn key(user: &str, server: &str) -> String {
        format!("{user}:{server}")
    }

    /// The cached bits and the revision to publish a fresh read under.
    fn probe(&self, user: &str, server: &str) -> Result<i64, u64> {
        let rev = lock(&self.revision);
        self.entries.get(&Self::key(user, server)).ok_or(*rev)
    }

    /// Publishes a read unless an invalidation happened since `revision`.
    fn publish(&self, user: &str, server: &str, revision: u64, bits: i64) -> bool {
        let rev = lock(&self.revision);
        if *rev != revision {
            return false;
        }
        self.entries.set(Self::key(user, server), bits);
        true
    }

    /// resolveEffectivePerms with the read supplied by the caller.
    pub async fn resolve<F, Fut>(
        &self,
        user: &str,
        server: &str,
        mut read: F,
    ) -> Result<i64, PermError>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = Result<i64, sqlx::Error>>,
    {
        for _ in 0..3 {
            let revision = match self.probe(user, server) {
                Ok(bits) => return Ok(bits),
                Err(rev) => rev,
            };
            let bits = read().await.map_err(PermError::Db)?;
            if self.publish(user, server, revision, bits) {
                return Ok(bits);
            }
        }
        Err(PermError::Superseded)
    }

    /// InvalidateUserPermissions: every server of this user.
    pub fn invalidate_user(&self, user: &str) {
        let mut rev = lock(&self.revision);
        *rev += 1;
        let prefix = format!("{user}:");
        self.entries.delete_where(|k, _| k.starts_with(&prefix));
    }

    /// InvalidateAll.
    pub fn invalidate_all(&self) {
        let mut rev = lock(&self.revision);
        *rev += 1;
        self.entries.clear();
    }
}

impl Default for ServerPermCache {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- channel permissions

/// cachingPermResolver: (user, channel) -> (bits, policy channel).
pub struct ChannelPermCache {
    revision: Mutex<u64>,
    entries: TtlCache<(String, String), (i64, String)>,
}

impl ChannelPermCache {
    pub fn new() -> Self {
        ChannelPermCache {
            revision: Mutex::new(0),
            entries: TtlCache::new(CHANNEL_PERM_TTL),
        }
    }

    fn key(user: &str, channel: &str) -> (String, String) {
        (user.to_string(), channel.to_string())
    }

    /// The cached bits, or the revision a fresh read must be published under.
    pub fn probe(&self, user: &str, channel: &str) -> Result<i64, u64> {
        let rev = lock(&self.revision);
        match self.entries.get(&Self::key(user, channel)) {
            Some((bits, _)) => Ok(bits),
            None => Err(*rev),
        }
    }

    /// Stores a fresh read unless an invalidation superseded it.
    pub fn publish(
        &self,
        user: &str,
        channel: &str,
        revision: u64,
        bits: i64,
        policy: String,
    ) -> bool {
        let rev = lock(&self.revision);
        if *rev != revision {
            return false;
        }
        self.entries.set(Self::key(user, channel), (bits, policy));
        true
    }

    /// resolveBulkAttempt's probe: the hits, the misses (duplicates
    /// collapsed, first occurrence kept) and the revision.
    pub fn probe_bulk(
        &self,
        channel: &str,
        users: &[String],
    ) -> (HashMap<String, i64>, Vec<String>, u64) {
        let rev = lock(&self.revision);
        let mut resolved = HashMap::with_capacity(users.len());
        let mut misses = Vec::new();
        let mut seen = std::collections::HashSet::with_capacity(users.len());
        for user in users {
            if !seen.insert(user.as_str()) {
                continue;
            }
            match self.entries.get(&Self::key(user, channel)) {
                Some((bits, _)) => {
                    resolved.insert(user.clone(), bits);
                }
                None => misses.push(user.clone()),
            }
        }
        (resolved, misses, *rev)
    }

    /// resolveBulkAttempt's publication: false (nothing stored) when an
    /// invalidation superseded the read.
    pub fn publish_bulk(
        &self,
        channel: &str,
        revision: u64,
        fresh: &HashMap<String, i64>,
        policy: &str,
    ) -> bool {
        let rev = lock(&self.revision);
        if *rev != revision {
            return false;
        }
        for (user, bits) in fresh {
            self.entries
                .set(Self::key(user, channel), (*bits, policy.to_string()));
        }
        true
    }

    /// invalidateChannelCache: the channel's entries and every entry its
    /// overrides decided (threads under a parent).
    pub fn invalidate_channel(&self, channel: &str) {
        let mut rev = lock(&self.revision);
        *rev += 1;
        self.entries
            .delete_where(|(_, ch), (_, policy)| ch == channel || policy == channel);
    }

    /// InvalidateUser.
    pub fn invalidate_user(&self, user: &str) {
        let mut rev = lock(&self.revision);
        *rev += 1;
        self.entries.delete_where(|(u, _), _| u == user);
    }

    /// InvalidateAll.
    pub fn invalidate_all(&self) {
        let mut rev = lock(&self.revision);
        *rev += 1;
        self.entries.clear();
    }
}

impl Default for ChannelPermCache {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------- the process-wide owners

pub static AUTH_USERS: LazyLock<AuthUserCache> = LazyLock::new(AuthUserCache::new);
pub static SERVER_PERMS: LazyLock<ServerPermCache> = LazyLock::new(ServerPermCache::new);
pub static CHANNEL_PERMS: LazyLock<ChannelPermCache> = LazyLock::new(ChannelPermCache::new);

/// UserCacheInvalidator.InvalidateUser: drop the cached identity.
pub fn invalidate_user(user: &str) {
    AUTH_USERS.invalidate_user(user);
}

/// PermissionInvalidator (NewMultiInvalidator(channel, server)): an empty
/// user is InvalidateAll. The voice recheck Go runs from the channel cache's
/// afterInvalidation hook stays with `voice::permissions_invalidated`.
pub fn invalidate_permissions(user: &str) {
    if user.is_empty() {
        CHANNEL_PERMS.invalidate_all();
        SERVER_PERMS.invalidate_all();
    } else {
        CHANNEL_PERMS.invalidate_user(user);
        SERVER_PERMS.invalidate_user(user);
    }
}

/// cachingPermResolver.SetOverride / DeleteOverride's invalidation.
pub fn invalidate_channel(channel: &str) {
    CHANNEL_PERMS.invalidate_channel(channel);
}

/// PermissionMiddleware.resolveEffectivePerms: the gate's cached read, with
/// its own checkout on a miss. This is for a caller that holds no connection
/// (the bot path); one that does must use `server_permissions_on`.
pub async fn server_permissions(pool: &PgPool, user: &str, server: &str) -> Result<i64, PermError> {
    SERVER_PERMS
        .resolve(user, server, || async {
            let mut conn = pool.acquire().await?;
            let roles = crate::servers::repo::member_roles(&mut conn, user, server).await?;
            Ok(roles.iter().fold(0, |acc, r| acc | r.permissions))
        })
        .await
}

/// `server_permissions` on a connection the caller already holds. The gate
/// has one checked out for its whole chain, and a second checkout from
/// inside it would wait on the pool while holding the first: with as many
/// such requests as the pool has connections, none could go on until the
/// acquire timeout.
pub async fn server_permissions_on(
    conn: &mut PgConnection,
    user: &str,
    server: &str,
) -> Result<i64, PermError> {
    for _ in 0..3 {
        let revision = match SERVER_PERMS.probe(user, server) {
            Ok(bits) => return Ok(bits),
            Err(rev) => rev,
        };
        let roles = crate::servers::repo::member_roles(conn, user, server)
            .await
            .map_err(PermError::Db)?;
        let bits = roles.iter().fold(0, |acc, r| acc | r.permissions);
        if SERVER_PERMS.publish(user, server, revision, bits) {
            return Ok(bits);
        }
    }
    Err(PermError::Superseded)
}

/// cachingPermResolver.ResolveChannelPermissions.
pub async fn channel(conn: &mut PgConnection, user: &str, channel: &str) -> Result<i64, String> {
    for _ in 0..3 {
        let revision = match CHANNEL_PERMS.probe(user, channel) {
            Ok(bits) => return Ok(bits),
            Err(rev) => rev,
        };
        let (bits, policy) =
            crate::servers::overrides::resolve_channel_policy(conn, user, channel).await?;
        if CHANNEL_PERMS.publish(user, channel, revision, bits, policy) {
            return Ok(bits);
        }
    }
    Err(PermError::Superseded.to_string())
}

/// cachingPermResolver.ResolveChannelPermissionsBulk: only the misses reach
/// the database, in one bulk read.
pub async fn channel_bulk(
    conn: &mut PgConnection,
    channel: &str,
    users: &[String],
) -> Result<HashMap<String, i64>, String> {
    for _ in 0..3 {
        if users.is_empty() {
            return Ok(HashMap::new());
        }
        let (mut resolved, misses, revision) = CHANNEL_PERMS.probe_bulk(channel, users);
        if misses.is_empty() {
            return Ok(resolved);
        }
        let (fresh, policy) =
            crate::servers::overrides::resolve_channel_bulk_policy(conn, channel, &misses).await?;
        if CHANNEL_PERMS.publish_bulk(channel, revision, &fresh, &policy) {
            resolved.extend(fresh);
            return Ok(resolved);
        }
    }
    Err(PermError::Superseded.to_string())
}

/// The caches' cleanup workers: Go's one-minute sweep for the user and
/// server caches, five minutes for the channel cache.
pub fn start_sweeper() -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {
        let mut minute = tokio::time::interval(Duration::from_secs(60));
        let mut five = tokio::time::interval(Duration::from_secs(300));
        minute.tick().await;
        five.tick().await;
        loop {
            tokio::select! {
                _ = minute.tick() => {
                    AUTH_USERS.entries.evict_expired();
                    SERVER_PERMS.entries.evict_expired();
                }
                _ = five.tick() => CHANNEL_PERMS.entries.evict_expired(),
            }
        }
    })
}

// ---------------------------------------------------------------- fenced fresh reads

/// Why a fenced fresh read failed.
#[derive(Debug, PartialEq, Eq)]
pub enum FreshError {
    /// The read itself failed: the uncached resolver's error text.
    Read(String),
    /// Three reads in a row were superseded by invalidations (pkg.ErrForbidden).
    Superseded,
}

impl std::fmt::Display for FreshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FreshError::Read(text) => f.write_str(text),
            FreshError::Superseded => f.write_str("forbidden"),
        }
    }
}

impl ChannelPermCache {
    fn current_revision(&self) -> u64 {
        *lock(&self.revision)
    }

    /// cachingPermResolver.ResolveChannelPermissionsFresh with the read
    /// supplied by the caller (`read(on)`, `on` being whatever the read
    /// needs, a connection in production): no cache probe and no cache
    /// write, but a read that an invalidation overtook is thrown away and
    /// repeated, and three such losses end in ErrForbidden. A read error
    /// ends the call at once.
    pub async fn fresh<C, F>(&self, on: &mut C, mut read: F) -> Result<i64, FreshError>
    where
        C: ?Sized + Send,
        F: for<'a> FnMut(&'a mut C) -> FreshRead<'a> + Send,
    {
        for _ in 0..3 {
            let revision = self.current_revision();
            let bits = read(on).await.map_err(FreshError::Read)?;
            if self.current_revision() == revision {
                return Ok(bits);
            }
        }
        Err(FreshError::Superseded)
    }
}

/// One uncached read of `ChannelPermCache::fresh`.
pub type FreshRead<'a> =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<i64, String>> + Send + 'a>>;

/// cachingPermResolver.ResolveChannelPermissionsFresh: the revalidation read
/// of long-running authorized work (voice currentVoicePermissions, the music
/// access check and the music audience).
pub async fn channel_fresh(
    conn: &mut PgConnection,
    user: &str,
    channel: &str,
) -> Result<i64, FreshError> {
    let mut on = (conn, user, channel);
    CHANNEL_PERMS
        .fresh(&mut on, |(conn, user, channel)| {
            Box::pin(crate::servers::overrides::resolve_channel(
                conn, user, channel,
            ))
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &str) -> String {
        v.to_string()
    }

    #[test]
    fn expired_entries_miss_but_stay_until_the_sweep() {
        let c: TtlCache<String, i64> = TtlCache::new(Duration::from_millis(20));
        c.set(s("a"), 1);
        assert_eq!(c.get("a"), Some(1));
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(c.get("a"), None, "expired is a miss");
        assert_eq!(c.len(), 1, "Get does not remove");
        c.evict_expired();
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn go_ttls() {
        assert_eq!(USER_TTL, Duration::from_secs(30));
        assert_eq!(SERVER_PERM_TTL, Duration::from_secs(5));
        assert_eq!(CHANNEL_PERM_TTL, Duration::from_secs(30));
    }

    #[test]
    fn user_cache_scrubs_the_hash_and_invalidates_one_user() {
        let c = AuthUserCache::new();
        for id in ["u1", "u2"] {
            c.set(User {
                id: s(id),
                password_hash: s("$2a$hash"),
                ..User::default()
            });
        }
        assert_eq!(c.get("u1").map(|u| u.password_hash), Some(String::new()));
        c.invalidate_user("u1");
        assert!(c.get("u1").is_none());
        assert!(c.get("u2").is_some());
    }

    #[test]
    fn server_cache_invalidates_by_user_prefix_and_all() {
        let c = ServerPermCache::new();
        for (u, sv) in [("u1", "s1"), ("u1", "s2"), ("u10", "s1"), ("u2", "s1")] {
            let rev = c.probe(u, sv).unwrap_err();
            assert!(c.publish(u, sv, rev, 7));
        }
        c.invalidate_user("u1");
        assert!(c.probe("u1", "s1").is_err());
        assert!(c.probe("u1", "s2").is_err());
        assert_eq!(c.probe("u10", "s1"), Ok(7), "u10 is not u1");
        assert_eq!(c.probe("u2", "s1"), Ok(7));
        c.invalidate_all();
        assert!(c.probe("u2", "s1").is_err());
    }

    #[test]
    fn server_read_superseded_by_an_invalidation_is_not_published() {
        let c = ServerPermCache::new();
        let rev = c.probe("u", "s").unwrap_err();
        c.invalidate_user("other");
        assert!(
            !c.publish("u", "s", rev, 7),
            "any invalidation bumps the revision"
        );
        assert!(c.probe("u", "s").is_err());
    }

    #[tokio::test]
    async fn server_resolve_gives_up_after_three_superseded_reads() {
        let c = ServerPermCache::new();
        let reads = std::sync::atomic::AtomicUsize::new(0);
        let r = c
            .resolve("u", "s", || {
                reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                c.invalidate_all();
                async { Ok(1) }
            })
            .await;
        assert!(matches!(r, Err(PermError::Superseded)));
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 3);
        let r = c.resolve("u", "s", || async { Ok(5) }).await;
        assert_eq!(r.ok(), Some(5));
        let r = c.resolve("u", "s", || async { Ok(9) }).await;
        assert_eq!(r.ok(), Some(5), "served from the cache");
    }

    #[test]
    fn channel_invalidation_covers_threads_through_their_policy_channel() {
        let c = ChannelPermCache::new();
        let put = |u: &str, ch: &str, policy: &str| {
            let rev = c.probe(u, ch).unwrap_err();
            assert!(c.publish(u, ch, rev, 1, s(policy)));
        };
        put("u1", "text", "text");
        put("u1", "thread", "text");
        put("u1", "other", "other");
        put("u2", "text", "text");
        c.invalidate_channel("text");
        assert!(c.probe("u1", "text").is_err());
        assert!(
            c.probe("u1", "thread").is_err(),
            "the parent's override governs the thread"
        );
        assert!(c.probe("u2", "text").is_err());
        assert_eq!(c.probe("u1", "other"), Ok(1));
        put("u2", "other", "other");
        c.invalidate_user("u1");
        assert!(c.probe("u1", "other").is_err());
        assert_eq!(c.probe("u2", "other"), Ok(1));
        c.invalidate_all();
        assert!(c.probe("u2", "other").is_err());
    }

    #[test]
    fn channel_bulk_probes_the_cache_and_reads_only_misses() {
        let c = ChannelPermCache::new();
        let rev = c.probe("a", "ch").unwrap_err();
        assert!(c.publish("a", "ch", rev, 3, s("ch")));
        let users = vec![s("a"), s("b"), s("b"), s("c")];
        let (hits, misses, rev) = c.probe_bulk("ch", &users);
        assert_eq!(hits.get("a"), Some(&3));
        assert_eq!(misses, vec![s("b"), s("c")], "duplicates collapsed");
        let fresh: HashMap<String, i64> = [(s("b"), 4), (s("c"), 0)].into();
        assert!(c.publish_bulk("ch", rev, &fresh, "ch"));
        assert_eq!(c.probe("c", "ch"), Ok(0));
        let (_, misses, rev) = c.probe_bulk("ch2", &users);
        c.invalidate_channel("elsewhere");
        let fresh: HashMap<String, i64> = misses.into_iter().map(|u| (u, 1)).collect();
        assert!(!c.publish_bulk("ch2", rev, &fresh, "ch2"), "superseded");
        assert!(c.probe("a", "ch2").is_err());
    }

    #[test]
    fn global_invalidators_follow_the_go_composite() {
        let rev = CHANNEL_PERMS.probe("gu1", "gch").unwrap_err();
        assert!(CHANNEL_PERMS.publish("gu1", "gch", rev, 1, s("gch")));
        let rev = SERVER_PERMS.probe("gu1", "gs").unwrap_err();
        assert!(SERVER_PERMS.publish("gu1", "gs", rev, 1));
        AUTH_USERS.set(User {
            id: s("gu1"),
            ..User::default()
        });
        invalidate_permissions("gu1");
        assert!(CHANNEL_PERMS.probe("gu1", "gch").is_err());
        assert!(SERVER_PERMS.probe("gu1", "gs").is_err());
        assert!(
            AUTH_USERS.get("gu1").is_some(),
            "permissions leave the identity alone"
        );
        invalidate_user("gu1");
        assert!(AUTH_USERS.get("gu1").is_none());
    }

    #[tokio::test]
    async fn fresh_read_ignores_the_cache_and_writes_nothing() {
        // channel_permission_fresh_test.go, first half: a positive cached
        // entry is not reused, and the fresh result is not stored.
        let c = ChannelPermCache::new();
        let rev = c.probe("user", "ch").unwrap_err();
        assert!(c.publish("user", "ch", rev, 3, s("ch")));
        let r = c.fresh(&mut (), |_| Box::pin(async { Ok(1) })).await;
        assert_eq!(r, Ok(1), "fresh authorization reused the positive cache");
        assert_eq!(c.probe("user", "ch"), Ok(3), "no cache write");
    }

    #[tokio::test]
    async fn fresh_read_superseded_by_an_invalidation_is_read_again() {
        // channel_permission_fresh_test.go, second half: InvalidateUser
        // lands during the first read, so its result (every bit) is
        // discarded and the second read decides.
        let c = ChannelPermCache::new();
        let mut calls = 0;
        let r = c
            .fresh(&mut calls, |calls| {
                *calls += 1;
                let first = *calls == 1;
                if first {
                    c.invalidate_user("user");
                }
                Box::pin(async move { Ok(if first { -1 } else { 1 }) })
            })
            .await;
        assert_eq!(r, Ok(1), "in-flight invalidation fence failed");
        assert_eq!(calls, 2);
    }

    #[tokio::test]
    async fn fresh_read_gives_up_after_three_superseded_reads() {
        let c = ChannelPermCache::new();
        let mut calls = 0;
        let r = c
            .fresh(&mut calls, |calls| {
                *calls += 1;
                c.invalidate_channel("elsewhere");
                Box::pin(async { Ok(7) })
            })
            .await;
        assert_eq!(r, Err(FreshError::Superseded));
        assert_eq!(calls, 3);
        assert_eq!(FreshError::Superseded.to_string(), "forbidden");
    }

    #[tokio::test]
    async fn fresh_read_error_ends_the_call_at_once() {
        let c = ChannelPermCache::new();
        let mut calls = 0;
        let r = c
            .fresh(&mut calls, |calls| {
                *calls += 1;
                c.invalidate_all();
                Box::pin(async { Err(s("failed to get user roles: boom")) })
            })
            .await;
        assert_eq!(
            r,
            Err(FreshError::Read(s("failed to get user roles: boom"))),
            "the error wins over the fence"
        );
        assert_eq!(calls, 1);
    }
}
