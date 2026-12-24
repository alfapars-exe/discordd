//! The friendship and block domain: services/friendship_service.go,
//! block_service.go, friend_request_policy.go and the parts of the DM,
//! notification and e-mail services a friendship touches.
//!
//! Every database write Go makes is made here in the same order, and every
//! WebSocket event goes out through `crate::hub` at the same point. The
//! in-memory game-activity reconcile is a no-op (game activity is not
//! ported).

pub mod handlers;
pub mod policy;
pub mod repo;

use crate::auth::repo::{user_by_id, user_by_username};
use crate::auth::user::User;
use crate::goresp::{GoError, Obj, Sentinel, Wrap};
use crate::gotime::{now_nanos, rfc3339_nano, rfc3339_nanos};
use crate::hub::Hub;
use crate::notifications::push as notify;
use crate::ratelimit::MessageRateLimiter;
use repo::{BlockOutcome, FriendView, Friendship};
use sqlx::{PgConnection, PgPool};
use std::time::Duration;

pub type SocialResult<T> = Result<T, GoError>;

impl From<sqlx::Error> for GoError {
    fn from(e: sqlx::Error) -> Self {
        GoError::chain(Sentinel::Internal, crate::logx::db_err_text(&e))
    }
}

fn err(sentinel: Sentinel, detail: impl Into<String>) -> GoError {
    GoError::new(sentinel, detail)
}

/// strconv.Quote, and so the %q verb: the quote and the backslash are
/// escaped, a printable character (strconv.IsPrint) is kept, and anything
/// else is written as \a \b \f \n \r \t \v, \xhh for the other controls,
/// \uhhhh or \Uhhhhhhhh.
pub fn go_quote(s: &str) -> String {
    go_quote_bytes(s.as_bytes())
}

/// strconv.Quote of a Go string that need not be UTF-8 (a query value, an
/// environment variable on Unix): a byte that does not begin a valid
/// sequence is written as \xhh and the scan goes on at the next byte, as
/// utf8.DecodeRuneInString's (RuneError, 1) makes appendQuotedWith do.
pub fn go_quote_bytes(s: &[u8]) -> String {
    let mut out = String::from("\"");
    let mut i = 0;
    while i < s.len() {
        // The shortest valid sequence at `i`, if there is one: UTF-8 is
        // prefix-free, so it is the one DecodeRune reads.
        let rune = (1..=4.min(s.len() - i))
            .find_map(|len| std::str::from_utf8(&s[i..i + len]).ok())
            .and_then(|seq| seq.chars().next());
        let Some(c) = rune else {
            out.push_str(&format!("\\x{:02x}", s[i]));
            i += 1;
            continue;
        };
        i += c.len_utf8();
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if is_go_print(c) => out.push(c),
            '\u{7}' => out.push_str("\\a"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{b}' => out.push_str("\\v"),
            c if (c as u32) < 0x20 || c == '\u{7f}' => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c if (c as u32) < 0x10000 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push_str(&format!("\\U{:08x}", c as u32)),
        }
    }
    out.push('"');
    out
}

/// strconv.IsPrint, from Go's own tables (`strconv_print.rs`): letters,
/// marks, numbers, punctuation, symbols and the ASCII space. Controls,
/// the other separators, format and private-use characters, surrogates and
/// code points Unicode has not assigned are not printable.
fn is_go_print(c: char) -> bool {
    use std::cmp::Ordering;
    let u = c as u32;
    crate::strconv_print::PRINT
        .binary_search_by(|&(lo, hi)| {
            if hi < u {
                Ordering::Less
            } else if lo > u {
                Ordering::Greater
            } else {
                Ordering::Equal
            }
        })
        .is_ok()
}

pub struct Social {
    pool: PgPool,
    /// RateLimiters.SocialAction: 20 a minute per user, then 30 s of
    /// cooldown, shared by SendRequest and BlockUser.
    pub limiter: MessageRateLimiter,
    hub: Hub,
}

const REQUEST_EMAIL: (&str, &str, &str) = (
    "request",
    "New friend request",
    "<p>You have a new friend request. Open HiChat to review and respond.</p>",
);
const ACCEPTED_EMAIL: (&str, &str, &str) = (
    "accepted",
    "Friend request accepted",
    "<p>Your friend request was accepted. Open HiChat to start chatting.</p>",
);

impl Social {
    pub fn new(pool: PgPool) -> Self {
        Social {
            pool,
            limiter: MessageRateLimiter::new(20, Duration::from_secs(60), Duration::from_secs(30)),
            hub: Hub,
        }
    }

    async fn conn(&self) -> SocialResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        Ok(self.pool.acquire().await?)
    }

    // ------------------------------------------------------------ lists

    pub async fn list_friends(&self, user: &str) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        Ok(repo::list_json(&repo::list_friends(&mut conn, user).await?))
    }

    pub async fn list_requests(&self, user: &str) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        let incoming = repo::list_by(&mut conn, user, "user_id", "friend_id", "pending").await?;
        let outgoing = repo::list_by(&mut conn, user, "friend_id", "user_id", "pending").await?;
        Ok(format!(
            "{{\"incoming\":{},\"outgoing\":{}}}",
            repo::list_json(&incoming),
            repo::list_json(&outgoing)
        ))
    }

    pub async fn list_blocked(&self, user: &str) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        Ok(repo::list_json(
            &repo::list_by(&mut conn, user, "friend_id", "user_id", "blocked").await?,
        ))
    }

    // ------------------------------------------------------------ requests

    /// SendRequest: the new request (201), or the accepted friendship when
    /// the target had already asked.
    pub async fn send_request(&self, sender_id: &str, username: &str) -> SocialResult<String> {
        let username = username.trim();
        if username.is_empty() {
            return Err(err(Sentinel::BadRequest, "username is required"));
        }
        let mut conn = self.conn().await?;
        let not_found = || {
            err(
                Sentinel::NotFound,
                format!("user {} not found", go_quote(username)),
            )
        };
        let Some(target) = user_by_username(&mut conn, username).await? else {
            return Err(not_found());
        };
        if sender_id == target.id {
            return Err(err(
                Sentinel::BadRequest,
                "cannot send friend request to yourself",
            ));
        }
        if let Some(existing) = repo::by_pair(&mut conn, sender_id, &target.id).await? {
            match existing.status.as_str() {
                "accepted" => {
                    return Err(err(
                        Sentinel::AlreadyExists,
                        format!("already friends with {username}"),
                    ));
                }
                "pending" if existing.user_id == target.id => {
                    drop(conn);
                    return self.accept_existing(existing, sender_id).await;
                }
                "pending" => {
                    return Err(err(
                        Sentinel::AlreadyExists,
                        format!("friend request already sent to {username}"),
                    ));
                }
                "blocked" => return Err(not_found()),
                _ => {}
            }
        }
        self.check_request_policy(&mut conn, sender_id, &target.id)
            .await?;
        let now = now_nanos();
        let friendship = Friendship {
            id: repo::new_uuid(),
            user_id: sender_id.to_string(),
            friend_id: target.id.clone(),
            status: "pending".into(),
            created_at: 0,
        };
        repo::create(&mut conn, &friendship, (now / 1000) as i64).await?;
        let Some(sender) = user_by_id(&mut conn, sender_id).await? else {
            return Err(GoError::bare(Sentinel::NotFound));
        };
        drop(conn);
        Ok(self.requested(&friendship, now, &sender, &target).await)
    }

    /// What follows the stored request (friendship_service.go:160-208): the
    /// mail, the answer, the event and the notification. Nothing in it can
    /// fail the request any more, a missing connection neither.
    async fn requested(
        &self,
        friendship: &Friendship,
        now: i128,
        sender: &User,
        target: &User,
    ) -> String {
        self.enqueue_email(&target.id, &friendship.id, REQUEST_EMAIL)
            .await;
        let result = FriendView {
            id: friendship.id.clone(),
            status: "pending".into(),
            created_at: rfc3339_nanos(now),
            user_id: target.id.clone(),
            username: target.username.clone(),
            display_name: target.display_name.clone(),
            avatar_url: target.avatar_url.clone(),
            user_status: target.status.clone(),
            user_custom_status: target.custom_status.clone(),
        };
        self.hub.to_user(&target.id, "friend_request_create", || {
            user_view(&friendship.id, "pending", rfc3339_nanos(now), sender).to_json()
        });
        let created = async {
            let mut conn = self.pool.acquire().await?;
            let (id, payload) = repo::create_friend_request_notification(
                &mut conn,
                &target.id,
                &sender.id,
                &friendship.id,
            )
            .await?;
            Ok::<_, sqlx::Error>((conn, id, payload))
        };
        match created.await {
            // The frame is the struct Create filled, with the sender as
            // actor; a failed read-back only leaves created_at empty.
            Ok((mut conn, id, payload)) => {
                let created_at = notify::stored_created_at(&mut conn, &id).await;
                let actor = crate::messages::PublicUser::from_user(sender).to_json();
                let n = notify::Built {
                    id: &id,
                    user_id: &target.id,
                    kind: "friend_request",
                    actor_id: Some(&sender.id),
                    actor: Some(&actor),
                    payload: &payload,
                    created_at: &created_at,
                    ..Default::default()
                };
                notify::create(&target.id, &n.to_json());
            }
            Err(e) => {
                // notificationRepo.Create wraps its insert error.
                let err = format!(
                    "failed to create notification: {}",
                    crate::logx::err_text(&e)
                );
                crate::logx::Rec::error(
                    "service.friendship",
                    "failed to write friend_request notification",
                )
                .str("target_id", &target.id)
                .str("friendship_id", &friendship.id)
                .err("err", &err)
                .log();
            }
        }
        result.to_json()
    }

    /// checkRequestPolicy.
    async fn check_request_policy(
        &self,
        conn: &mut PgConnection,
        sender: &str,
        target: &str,
    ) -> SocialResult<()> {
        if self
            .may_request(conn, sender, target)
            .await
            .wrap("failed to evaluate friend request policy")?
        {
            return Ok(());
        }
        Err(err(
            Sentinel::Forbidden,
            "this user is not accepting friend requests from you",
        ))
    }

    /// RepositoryFriendRequestPolicy.CanSend.
    async fn may_request(
        &self,
        conn: &mut PgConnection,
        sender: &str,
        target: &str,
    ) -> SocialResult<bool> {
        let invalid = |what: &str| {
            GoError::new(
                Sentinel::Internal,
                format!("invalid stored {what} preferences"),
            )
        };
        let raw = repo::preferences_raw(conn, target).await?;
        let Some(rules) =
            policy::friend_request_rules(&raw).map_err(|_| invalid("friend-request"))?
        else {
            return Ok(true);
        };
        if rules.everyone {
            return Ok(true);
        }
        if rules.mutual {
            for friend in repo::list_friends(conn, target).await? {
                if repo::by_pair(conn, sender, &friend.user_id)
                    .await?
                    .is_some_and(|f| f.status == "accepted")
                {
                    return Ok(true);
                }
            }
        }
        if rules.server {
            let prefs = policy::server_dm_prefs(&raw).map_err(|_| invalid("server-DM"))?;
            let sender_servers = repo::member_server_ids(conn, sender).await?;
            let target_servers = repo::member_server_ids(conn, target).await?;
            if policy::shared_allowed_server(&sender_servers, &target_servers, &prefs) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// enqueueFriendshipEmail: failures are logged, never returned. It has
    /// three seconds, on a connection of its own: a statement it gives up on
    /// holds nobody else up.
    async fn enqueue_email(&self, user: &str, friendship_id: &str, mail: (&str, &str, &str)) {
        let (event, subject, body) = mail;
        let work = async {
            let mut conn = self.pool.acquire().await?;
            repo::enqueue_friend_email(&mut conn, user, friendship_id, event, subject, body).await
        };
        let limit = std::time::Duration::from_secs(3);
        if crate::db::within(limit, sqlx::Error::PoolTimedOut, work)
            .await
            .is_err()
        {
            crate::logx::Rec::error("service.friendship", "failed to enqueue friendship email")
                .str("event", event)
                .log();
        }
    }

    /// The accept write shared by AcceptRequest and acceptExisting.
    async fn mark_accepted(&self, conn: &mut PgConnection, id: &str) -> SocialResult<()> {
        let now = now_nanos();
        let micros = (now / 1000) as i64;
        let day = &rfc3339_nano(micros)[5..10];
        if !repo::update_status(conn, id, "accepted", micros, &rfc3339_nanos(now), day).await? {
            return Err(err(Sentinel::NotFound, format!("friendship {id}")));
        }
        Ok(())
    }

    /// acceptExisting: a mutual request accepts the earlier one.
    async fn accept_existing(
        &self,
        existing: Friendship,
        acceptor_id: &str,
    ) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        self.mark_accepted(&mut conn, &existing.id).await?;
        drop(conn);
        self.enqueue_email(&existing.user_id, &existing.id, ACCEPTED_EMAIL)
            .await;
        self.finish_accept(&existing, acceptor_id).await
    }

    pub async fn accept_request(&self, user_id: &str, request_id: &str) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        let Some(f) = repo::by_id(&mut conn, request_id).await? else {
            return Err(err(Sentinel::NotFound, format!("friendship {request_id}")));
        };
        if f.friend_id != user_id {
            return Err(err(
                Sentinel::Forbidden,
                "you can only accept requests sent to you",
            ));
        }
        if f.status != "pending" {
            return Err(err(Sentinel::BadRequest, "request is not pending"));
        }
        self.mark_accepted(&mut conn, request_id).await?;
        self.hub.relationship_changed(&f.user_id, &f.friend_id);
        drop(conn);
        self.enqueue_email(&f.user_id, &f.id, ACCEPTED_EMAIL).await;
        self.finish_accept(&f, user_id).await
    }

    /// The reads, events, DM acceptance and inbox settling after an accept.
    async fn finish_accept(&self, f: &Friendship, acceptor_id: &str) -> SocialResult<String> {
        let mut conn = self.conn().await?;
        let Some(sender) = user_by_id(&mut conn, &f.user_id).await? else {
            return Err(GoError::bare(Sentinel::NotFound));
        };
        let Some(acceptor) = user_by_id(&mut conn, acceptor_id).await? else {
            return Err(GoError::bare(Sentinel::NotFound));
        };
        let created = rfc3339_nano(f.created_at);
        self.hub.to_user(&f.user_id, "friend_request_accept", || {
            user_view(&f.id, "accepted", created.clone(), &acceptor).to_json()
        });
        self.accept_pending_dm(&mut conn, &f.user_id, acceptor_id)
            .await;
        self.settle_friend_request(&mut conn, acceptor_id, &f.user_id)
            .await;
        Ok(user_view(&f.id, "accepted", created, &sender).to_json())
    }

    /// MarkFriendRequestRead + settleRequestNotifications.
    async fn settle_friend_request(&self, conn: &mut PgConnection, user: &str, actor: &str) {
        match repo::mark_request_read(conn, user, "friend_request", "actor_id", actor).await {
            Ok(ids) => notify::settle(conn, user, &ids).await,
            Err(e) => {
                mark_read_failed(user, &e);
            }
        }
    }

    /// dmService.AcceptPendingChannels; its errors are ignored by the caller.
    async fn accept_pending_dm(&self, conn: &mut PgConnection, a: &str, b: &str) {
        let (u1, u2) = if a < b { (a, b) } else { (b, a) };
        let Ok(Some((channel, c1, c2))) = repo::pending_dm(conn, u1, u2).await else {
            return;
        };
        if !matches!(repo::is_blocked(conn, &c1, &c2).await, Ok(false)) {
            return;
        }
        if !matches!(
            repo::accept_pending_unblocked(conn, &channel).await,
            Ok(true)
        ) {
            return;
        }
        let accepted = Obj::new().str("dm_channel_id", &channel).finish();
        self.hub
            .to_user(&c1, "dm_request_accept", || accepted.clone());
        if c1 != c2 {
            self.hub
                .to_user(&c2, "dm_request_accept", || accepted.clone());
        }
        for uid in [u1, u2] {
            match repo::mark_request_read(conn, uid, "dm_request", "dm_channel_id", &channel).await
            {
                Ok(ids) => notify::settle(conn, uid, &ids).await,
                Err(e) => {
                    mark_read_failed(uid, &e);
                }
            }
        }
    }

    /// DeclineRequest: the recipient declines or the sender cancels.
    pub async fn decline_request(&self, user_id: &str, request_id: &str) -> SocialResult<()> {
        let mut conn = self.conn().await?;
        let Some(f) = repo::by_id(&mut conn, request_id).await? else {
            return Err(err(Sentinel::NotFound, format!("friendship {request_id}")));
        };
        if f.user_id != user_id && f.friend_id != user_id {
            return Err(err(Sentinel::Forbidden, "not your friend request"));
        }
        if f.status != "pending" {
            return Err(err(Sentinel::BadRequest, "request is not pending"));
        }
        if !repo::delete(&mut conn, request_id).await? {
            return Err(err(Sentinel::NotFound, format!("friendship {request_id}")));
        }
        let other = if f.user_id == user_id {
            &f.friend_id
        } else {
            &f.user_id
        };
        self.hub.to_user(other, "friend_request_decline", || {
            Obj::new()
                .str("id", request_id)
                .str("user_id", user_id)
                .finish()
        });
        self.settle_friend_request(&mut conn, &f.friend_id, &f.user_id)
            .await;
        Ok(())
    }

    pub async fn remove_friend(&self, user_id: &str, target: &str) -> SocialResult<()> {
        let mut conn = self.conn().await?;
        let between = || {
            err(
                Sentinel::NotFound,
                format!("friendship between {user_id} and {target}"),
            )
        };
        let Some(f) = repo::by_pair(&mut conn, user_id, target).await? else {
            return Err(between());
        };
        if f.status != "accepted" {
            return Err(err(Sentinel::BadRequest, "not friends with this user"));
        }
        if !repo::delete_by_pair(&mut conn, user_id, target).await? {
            return Err(between());
        }
        self.hub.relationship_changed(user_id, target);
        self.hub
            .to_user(target, "friend_remove", || user_id_json(user_id));
        Ok(())
    }

    // ------------------------------------------------------------ blocks

    pub async fn block(&self, blocker: &str, target: &str) -> SocialResult<()> {
        if blocker == target {
            return Err(err(Sentinel::BadRequest, "cannot block yourself"));
        }
        let mut conn = self.conn().await?;
        if !matches!(user_by_id(&mut conn, target).await, Ok(Some(_))) {
            return Err(err(Sentinel::NotFound, "user not found"));
        }
        let now = (now_nanos() / 1000) as i64;
        match repo::create_block(&mut conn, &repo::new_uuid(), blocker, target, now).await? {
            BlockOutcome::AlreadyBlocked => {
                Err(err(Sentinel::AlreadyExists, "user already blocked"))
            }
            BlockOutcome::Blocked(removed) => {
                if removed {
                    self.hub
                        .to_user(target, "friend_remove", || user_id_json(blocker));
                }
                // The same payload to both sides: user_id is the blocker.
                let event = Obj::new()
                    .str("blocked_user_id", target)
                    .str("user_id", blocker)
                    .finish();
                self.hub.to_user(blocker, "user_block", || event.clone());
                self.hub.to_user(target, "user_block", || event.clone());
                self.hub.relationship_changed(blocker, target);
                Ok(())
            }
        }
    }

    pub async fn unblock(&self, blocker: &str, target: &str) -> SocialResult<()> {
        let mut conn = self.conn().await?;
        let Some(f) = repo::by_pair(&mut conn, blocker, target).await? else {
            return Err(err(
                Sentinel::NotFound,
                format!("friendship between {blocker} and {target}"),
            ));
        };
        if f.status != "blocked" {
            return Err(err(Sentinel::BadRequest, "user is not blocked"));
        }
        if f.user_id != blocker {
            return Err(err(
                Sentinel::Forbidden,
                "you can only unblock users you blocked",
            ));
        }
        if !repo::delete(&mut conn, &f.id).await? {
            return Err(err(Sentinel::NotFound, format!("friendship {}", f.id)));
        }
        self.hub.to_user(blocker, "user_unblock", || {
            Obj::new()
                .str("unblocked_user_id", target)
                .str("user_id", blocker)
                .finish()
        });
        self.hub.relationship_changed(blocker, target);
        Ok(())
    }
}

/// map[string]string{"user_id": id}.
fn user_id_json(id: &str) -> String {
    Obj::new().str("user_id", id).finish()
}

/// A FriendshipWithUser naming `user`.
fn user_view(
    id: &str,
    status: &str,
    created_at: String,
    user: &crate::auth::user::User,
) -> FriendView {
    FriendView {
        id: id.to_string(),
        status: status.to_string(),
        created_at,
        user_id: user.id.clone(),
        username: user.username.clone(),
        display_name: user.display_name.clone(),
        avatar_url: user.avatar_url.clone(),
        user_status: user.status.clone(),
        user_custom_status: user.custom_status.clone(),
    }
}

/// settleRequestNotifications' failure record (notificationLogger).
fn mark_read_failed(user: &str, e: &sqlx::Error) {
    crate::logx::Rec::error(
        "service.notification",
        "failed to mark request notifications as read",
    )
    .str("user_id", user)
    .err(
        "err",
        &format!(
            "failed to mark request notifications as read: {}",
            crate::logx::db_err_text(e)
        ),
    )
    .log();
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The mail of a friend request has three seconds.
    #[tokio::test]
    async fn the_mail_of_a_request_has_a_limit() {
        let ((), took) = crate::db::tests::unanswered(async |pool: PgPool| {
            let social = Social::new(pool);
            social.enqueue_email("u", "f", REQUEST_EMAIL).await
        })
        .await;
        assert!(took.as_secs() <= 4, "{took:?}");
    }

    /// A stored request is answered and announced also when the pool has no
    /// connection left for what follows it.
    #[tokio::test]
    async fn a_stored_request_needs_no_further_connection() {
        let (pool, _held) = crate::db::tests::exhausted().await;
        let user = |id: &str| User {
            id: id.into(),
            username: id.into(),
            ..Default::default()
        };
        let friendship = Friendship {
            id: "f".into(),
            user_id: "asks".into(),
            friend_id: "is-asked".into(),
            status: "pending".into(),
            created_at: 0,
        };
        let mut frames = crate::hub::tests::listen("is-asked");
        let social = Social::new(pool);
        let (asks, asked) = (user("asks"), user("is-asked"));
        let start = tokio::time::Instant::now();
        let event = async {
            let frame = frames.recv().await.expect("the event");
            assert!(frame.contains("friend_request_create"), "{frame}");
            start.elapsed()
        };
        let answer = social.requested(&friendship, 0, &asks, &asked);
        let (answer, sent) = tokio::join!(answer, event);
        assert!(answer.contains(r#""user_id":"is-asked""#), "{answer}");
        // After the mail's three seconds, not after the wait for a
        // connection for the notification.
        assert!(sent.as_secs() <= 4, "{sent:?}");
        assert!(start.elapsed().as_secs() >= 30);
    }

    #[test]
    fn quotes_like_strconv() {
        assert_eq!(go_quote("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(go_quote("x\ny\u{1}\u{7f}"), r#""x\ny\x01\x7f""#);
        assert_eq!(go_quote("çağ 😀"), "\"çağ 😀\"");
        assert_eq!(
            go_quote("a\u{a0}b\u{200b}\u{feff}"),
            "\"a\\u00a0b\\u200b\\ufeff\""
        );
        assert_eq!(go_quote("\u{e0001}\u{f0000}"), r#""\U000e0001\U000f0000""#);
        // Code points Unicode has not assigned are escaped too.
        assert_eq!(go_quote("\u{378}\u{10ffff}"), r#""\u0378\U0010ffff""#);
    }

    /// strconv.Quote over Go's vectors: every edge of strconv.IsPrint, and
    /// inputs that are not UTF-8.
    #[test]
    fn quotes_like_go_vectors() {
        let vectors = include_str!("../../tests/quote_go_vectors.txt");
        let (mut n, mut invalid) = (0, 0);
        for line in vectors.lines() {
            let (input, want) = line.split_once(' ').unwrap();
            let input = hex::decode(input).unwrap();
            let want = String::from_utf8(hex::decode(want).unwrap()).unwrap();
            assert_eq!(go_quote_bytes(&input), want, "{input:x?}");
            match std::str::from_utf8(&input) {
                Ok(s) => assert_eq!(go_quote(s), want, "{s:?}"),
                Err(_) => invalid += 1,
            }
            n += 1;
        }
        assert!(n >= 40 && invalid >= 20, "{n} {invalid}");
    }

    #[test]
    fn quotes_bytes_that_are_not_utf8() {
        assert_eq!(go_quote_bytes(b"\xff"), r#""\xff""#);
        assert_eq!(go_quote_bytes(b"a\xffb"), r#""a\xffb""#);
        // A sequence cut short: each of its bytes on its own.
        assert_eq!(go_quote_bytes(b"\xe2\x82"), r#""\xe2\x82""#);
        // A surrogate and an overlong form are not UTF-8 either.
        assert_eq!(go_quote_bytes(b"\xed\xa0\x80"), r#""\xed\xa0\x80""#);
        assert_eq!(go_quote_bytes(b"\xc0\xaf"), r#""\xc0\xaf""#);
        // U+FFFD itself is a valid, printable character.
        assert_eq!(go_quote_bytes(b"\xef\xbf\xbd\xfe"), "\"\u{fffd}\\xfe\"");
    }
}
