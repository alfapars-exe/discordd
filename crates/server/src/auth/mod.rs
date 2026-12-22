//! The auth domain: services/auth_service.go, auth_sessions.go, the MFA checks
//! of mfa_service.go that login and session actions use, and the request
//! gate of middleware/auth.go.
//!
//! Not ported here (each answers 501 or is listed in PARITY.md): bot tokens, the app_logs audit rows, the 30-second
//! user cache, and the voice disconnects after a revocation. The WebSocket
//! disconnects (hub DisconnectUser / DisconnectSession) follow each durable
//! revocation, as in Go.

pub mod account;
pub mod anonymize;
pub mod handlers;
pub mod music_retirement;
pub mod repo;
pub mod user;
pub mod validate;
pub mod verification;
pub mod ws_ticket;

use crate::goresp::{GoError, Sentinel};
use crate::jwt::{ISSUER, TokenClaims};
use crate::ratelimit::{LoginRateLimiter, Prefix};
use hmac::{Hmac, KeyInit, Mac};
use repo::{AuthSession, RefreshSession};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use user::User;

/// Everything an auth path can fail with, mapped to Go's responses in handlers.rs.
#[derive(Debug)]
pub enum AuthError {
    /// pkg.Error(err) for a sentinel-wrapped error.
    Go(GoError),
    RefreshSuperseded,
    SessionMismatch,
    AccountMismatch,
    AccountDisabled,
    MfaRequired,
    MfaInvalid,
    MfaRateLimited,
    /// repository.ErrDeletionOwnsServers.
    DeletionOwnsServers,
    /// repository.ErrDeletionOwnsBots.
    DeletionOwnsBots,
    /// repository.ErrDeletionAdmin.
    DeletionAdmin,
    NotPorted(&'static str),
}

impl From<sqlx::Error> for AuthError {
    fn from(e: sqlx::Error) -> Self {
        eprintln!("ERROR auth database error: {e}");
        AuthError::Go(GoError::bare(Sentinel::Internal))
    }
}

fn go(sentinel: Sentinel, detail: &str) -> AuthError {
    AuthError::Go(GoError::new(sentinel, detail))
}

pub(crate) fn bare(sentinel: Sentinel) -> AuthError {
    AuthError::Go(GoError::bare(sentinel))
}

pub type AuthResult<T> = Result<T, AuthError>;

/// services.SessionMetadata after WithSessionMetadata's cleaning.
#[derive(Debug, Clone)]
pub struct Meta {
    pub client_type: String,
    pub user_agent: String,
}

impl Meta {
    /// WithSessionMetadata(ctx, X-HiChat-Client, User-Agent).
    pub fn new(client_hint: &str, user_agent: &[u8]) -> Meta {
        let client_type = match client_hint {
            "web" | "electron" => client_hint.to_string(),
            _ => "unknown".to_string(),
        };
        let mut ua: String = crate::gojson::go_lossy(user_agent)
            .chars()
            .filter(|c| (*c as u32) >= 32 && (*c as u32) != 127)
            .collect();
        if ua.len() > 256 {
            let mut end = 256;
            while !ua.is_char_boundary(end) {
                end -= 1;
            }
            ua.truncate(end);
        }
        Meta {
            client_type,
            user_agent: ua,
        }
    }
}

/// services.AuthTokens: SessionID and RefreshToken stay out of the JSON.
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: String,
    pub user: User,
    pub session_id: String,
}

impl Tokens {
    pub fn to_json(&self) -> String {
        crate::goresp::Obj::new()
            .str("access_token", &self.access_token)
            .raw("user", &self.user.to_json())
            .finish()
    }
}

struct UsedRefresh {
    user_id: String,
    session_id: String,
    rotated_at: Instant,
    expires_at: Instant,
}

const USED_REFRESH_EMERGENCY_THRESHOLD: usize = 10_000;
const MEDIA_TOKEN_TTL: i64 = 7 * 24 * 3600;
const BCRYPT_COST: u32 = 12;

pub struct Auth {
    pub pool: PgPool,
    jwt_secret: Vec<u8>,
    access_exp: i64,
    refresh_exp: i64,
    mfa_key: [u8; 32],
    used_refresh: Mutex<HashMap<String, UsedRefresh>>,
    pub login_limiter: LoginRateLimiter,
    pub register_limiter: LoginRateLimiter,
    pub refresh_limiter: LoginRateLimiter,
    pub device_enum_limiter: LoginRateLimiter,
    pub forgot_password_limiter: LoginRateLimiter,
    pub reset_password_limiter: LoginRateLimiter,
    pub verify_email_limiter: LoginRateLimiter,
    pub ws_ticket_limiter: LoginRateLimiter,
    pub ws_tickets: ws_ticket::WsTickets,
    pub trusted_proxies: Vec<Prefix>,
    email_configured: bool,
    dummy_hash: String,
}

pub(crate) fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Runs bcrypt off the async workers.
pub(crate) async fn bcrypt_verify(hash: String, password: String) -> bool {
    tokio::task::spawn_blocking(move || {
        crate::bcrypt::verify(hash.as_bytes(), password.as_bytes()).is_ok()
    })
    .await
    .unwrap_or(false)
}

pub struct Config {
    pub jwt_secret: Vec<u8>,
    /// JWT_ACCESS_EXPIRY_MINUTES.
    pub access_minutes: i64,
    /// JWT_REFRESH_EXPIRY_DAYS.
    pub refresh_days: i64,
    /// crypto.DeriveKey(ENCRYPTION_KEY).
    pub encryption_key: [u8; 32],
    pub trusted_proxies: Vec<Prefix>,
    /// RESEND_API_KEY, RESEND_FROM and APP_URL are all set.
    pub email_configured: bool,
}

impl Auth {
    pub fn new(pool: PgPool, config: Config) -> Auth {
        let dummy_hash = crate::bcrypt::hash(b"hichat-login-timing-equalizer", BCRYPT_COST)
            .expect("bcrypt cost 12 is valid");
        Auth {
            pool,
            jwt_secret: config.jwt_secret,
            access_exp: config.access_minutes.saturating_mul(60),
            refresh_exp: config.refresh_days.saturating_mul(24 * 3600),
            mfa_key: config.encryption_key,
            used_refresh: Mutex::new(HashMap::new()),
            // init_rate_limiters.go
            login_limiter: LoginRateLimiter::new(5, Duration::from_secs(120)),
            register_limiter: LoginRateLimiter::new(3, Duration::from_secs(600)),
            refresh_limiter: LoginRateLimiter::new(30, Duration::from_secs(60)),
            device_enum_limiter: LoginRateLimiter::new(30, Duration::from_secs(60)),
            forgot_password_limiter: LoginRateLimiter::new(3, Duration::from_secs(300)),
            reset_password_limiter: LoginRateLimiter::new(5, Duration::from_secs(300)),
            verify_email_limiter: LoginRateLimiter::new(10, Duration::from_secs(300)),
            ws_ticket_limiter: LoginRateLimiter::new(30, Duration::from_secs(60)),
            ws_tickets: ws_ticket::WsTickets::default(),
            email_configured: config.email_configured,
            trusted_proxies: config.trusted_proxies,
            dummy_hash,
        }
    }

    /// The periodic sweeps: limiter buckets and expired used-refresh entries.
    pub fn sweep(&self) {
        self.login_limiter.cleanup();
        self.register_limiter.cleanup();
        self.refresh_limiter.cleanup();
        self.device_enum_limiter.cleanup();
        self.forgot_password_limiter.cleanup();
        self.reset_password_limiter.cleanup();
        self.verify_email_limiter.cleanup();
        self.ws_ticket_limiter.cleanup();
        self.ws_tickets.sweep();
        let now = Instant::now();
        self.used_refresh
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|_, e| now <= e.expires_at);
    }

    fn sign(&self, claims: &TokenClaims) -> String {
        crate::jwt::sign_hs256(claims, &self.jwt_secret)
    }

    /// signAccessToken.
    fn access_token(&self, user: &User, session_id: &str) -> String {
        let now = now_unix();
        self.sign(&TokenClaims {
            session_id: session_id.to_string(),
            user_id: user.id.clone(),
            username: user.username.clone(),
            token_version: user.token_version,
            scope: String::new(),
            iss: ISSUER.to_string(),
            exp: Some(now + self.access_exp),
            iat: Some(now),
        })
    }

    /// GenerateSessionMediaToken.
    pub fn media_token(&self, user_id: &str, session_id: &str) -> String {
        let now = now_unix();
        self.sign(&TokenClaims {
            session_id: session_id.to_string(),
            user_id: user_id.to_string(),
            username: String::new(),
            token_version: 0,
            scope: "media".to_string(),
            iss: ISSUER.to_string(),
            exp: Some(now + MEDIA_TOKEN_TTL),
            iat: Some(now),
        })
    }

    pub fn parse_access_token(&self, token: &str) -> Option<TokenClaims> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        crate::jwt::parse::<TokenClaims>(token, &self.jwt_secret, now).ok()
    }

    fn new_auth_session(&self, meta: &Meta, user_id: &str, tv: i64, expires: i64) -> AuthSession {
        let now = now_unix();
        AuthSession {
            id: repo::random_hex(16),
            user_id: user_id.to_string(),
            token_version: tv,
            client_type: meta.client_type.clone(),
            user_agent: meta.user_agent.clone(),
            created_at: now,
            last_active_at: now,
            expires_at: expires,
        }
    }

    // ------------------------------------------------------------ register

    pub async fn register(&self, meta: &Meta, req: validate::NewUser) -> AuthResult<Tokens> {
        let req = validate::validate_new_user(req).map_err(|m| go(Sentinel::BadRequest, m))?;
        let password = req.password.clone();
        let hash = tokio::task::spawn_blocking(move || {
            crate::bcrypt::hash(password.as_bytes(), BCRYPT_COST)
        })
        .await
        .map_err(|_| bare(Sentinel::Internal))?
        .map_err(|_| bare(Sentinel::Internal))?;
        let mut conn = self.pool.acquire().await?;
        if repo::is_email_platform_banned(&mut conn, &req.email).await? {
            return Err(go(Sentinel::Forbidden, "this email is not allowed"));
        }
        drop(conn);
        let mut user = User {
            username: req.username.clone(),
            display_name: (!req.display_name.is_empty()).then(|| req.display_name.clone()),
            email: Some(req.email.clone()),
            password_hash: hash,
            status: "online".into(),
            language: "en".into(),
            dm_privacy: "message_request".into(),
            ..User::default()
        };
        let expires = now_unix() + self.refresh_exp;
        let mut refresh = RefreshSession {
            refresh_token: repo::random_hex(32),
            expires_at: expires,
            ..RefreshSession::default()
        };
        let mut logical = self.new_auth_session(meta, "", 0, expires);

        // CreateWithSession: user, logical session and refresh row in one transaction.
        let mut tx = self.pool.begin().await?;
        match repo::create_user(&mut tx, &mut user).await {
            Ok(()) => {}
            Err(repo::CreateUserError::EmailTaken) => {
                return Err(go(Sentinel::AlreadyExists, "email already in use"));
            }
            Err(repo::CreateUserError::UsernameTaken) => {
                return Err(go(Sentinel::AlreadyExists, "username already taken"));
            }
            Err(repo::CreateUserError::Db(e)) => return Err(e.into()),
        }
        logical.user_id = user.id.clone();
        logical.token_version = user.token_version;
        if !repo::create_auth_session(&mut tx, &logical).await? {
            return Err(bare(Sentinel::Unauthorized));
        }
        refresh.user_id = user.id.clone();
        refresh.auth_session_id = logical.id.clone();
        refresh.token_version = user.token_version;
        repo::create_refresh_session(&mut tx, &mut refresh).await?;
        tx.commit().await?;

        let access_token = self.access_token(&user, &logical.id);
        user.password_hash.clear();
        Ok(Tokens {
            access_token,
            refresh_token: refresh.refresh_token,
            user,
            session_id: logical.id,
        })
    }

    // ------------------------------------------------------------ login

    pub async fn login(
        &self,
        meta: &Meta,
        username: &str,
        password: &str,
        mfa_code: &str,
        reactivate: bool,
    ) -> AuthResult<Tokens> {
        let username = username.trim();
        if username.is_empty() {
            return Err(go(Sentinel::BadRequest, "username is required"));
        }
        if password.is_empty() {
            return Err(go(Sentinel::BadRequest, "password is required"));
        }
        let mut conn = self.pool.acquire().await?;
        let Some(mut user) = repo::user_by_username(&mut conn, username).await? else {
            let _ = bcrypt_verify(self.dummy_hash.clone(), password.to_string()).await;
            return Err(go(Sentinel::Unauthorized, "invalid username or password"));
        };
        if !bcrypt_verify(user.password_hash.clone(), password.to_string()).await {
            eprintln!("WARN Login failed: invalid password (user_id {})", user.id);
            auth_warn(
                &user.id,
                "Login failed: invalid password",
                &[("username", username)],
            );
            return Err(go(Sentinel::Unauthorized, "invalid username or password"));
        }
        if user.is_platform_banned {
            eprintln!(
                "WARN Login blocked: account suspended (user_id {})",
                user.id
            );
            auth_warn(
                &user.id,
                "Login blocked: account suspended",
                &[("username", username)],
            );
            return Err(go(Sentinel::Forbidden, "account suspended"));
        }
        let Some((disabled_at, version)) = repo::lifecycle(&mut conn, &user.id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        if disabled_at.is_some() && !reactivate {
            return Err(AuthError::AccountDisabled);
        }
        drop(conn);
        self.mfa_check_login(&user.id, mfa_code).await?;
        if disabled_at.is_some() {
            user.token_version += 1;
            user.status = "online".into();
            return self.restore_tokens(meta, user, version).await;
        }
        user.status = "online".into();
        self.bound_tokens(meta, user).await
    }

    /// generateBoundTokens without the restore path.
    async fn bound_tokens(&self, meta: &Meta, mut user: User) -> AuthResult<Tokens> {
        let expires = now_unix() + self.refresh_exp;
        let logical = self.new_auth_session(meta, &user.id, user.token_version, expires);
        let mut refresh = RefreshSession {
            user_id: user.id.clone(),
            refresh_token: repo::random_hex(32),
            expires_at: expires,
            ..RefreshSession::default()
        };
        let access_token = self.access_token(&user, &logical.id);
        if !repo::create_with_refresh(&self.pool, &logical, &mut refresh).await? {
            return Err(bare(Sentinel::Unauthorized));
        }
        user.password_hash.clear();
        Ok(Tokens {
            access_token,
            refresh_token: refresh.refresh_token,
            user,
            session_id: logical.id,
        })
    }

    /// generateBoundTokens with a lifecycle to restore: RestoreWithSession.
    async fn restore_tokens(
        &self,
        meta: &Meta,
        mut user: User,
        version: i64,
    ) -> AuthResult<Tokens> {
        let expires = now_unix() + self.refresh_exp;
        let logical = self.new_auth_session(meta, &user.id, user.token_version, expires);
        let mut refresh = RefreshSession {
            user_id: user.id.clone(),
            refresh_token: repo::random_hex(32),
            expires_at: expires,
            ..RefreshSession::default()
        };
        let access_token = self.access_token(&user, &logical.id);
        if !repo::restore_with_session(
            &self.pool,
            &user.id,
            version,
            &user.password_hash,
            &logical,
            &mut refresh,
        )
        .await?
        {
            return Err(bare(Sentinel::Unauthorized));
        }
        // Login's restore path drops the cached (disabled) identity.
        crate::permcache::invalidate_user(&user.id);
        user.password_hash.clear();
        Ok(Tokens {
            access_token,
            refresh_token: refresh.refresh_token,
            user,
            session_id: logical.id,
        })
    }

    // ------------------------------------------------------------ refresh

    pub async fn refresh(
        &self,
        meta: &Meta,
        token: &str,
        expected_user: &str,
        expected_session: &str,
    ) -> AuthResult<Tokens> {
        let check_account = |actual: &str| {
            if !expected_user.is_empty() && expected_user != actual {
                Err(AuthError::AccountMismatch)
            } else {
                Ok(())
            }
        };
        let check_session = |actual: &str| {
            if !expected_session.is_empty() && expected_session != actual {
                Err(AuthError::SessionMismatch)
            } else {
                Ok(())
            }
        };
        let token_hash = repo::hash_refresh_token(token);
        let mut conn = self.pool.acquire().await?;
        let Some(session) = repo::session_by_refresh_token(&mut conn, token).await? else {
            drop(conn);
            let used = {
                let map = self.used_refresh.lock().unwrap_or_else(|e| e.into_inner());
                map.get(&token_hash).and_then(|e| {
                    (Instant::now() < e.expires_at).then(|| {
                        (
                            e.user_id.clone(),
                            e.session_id.clone(),
                            e.rotated_at.elapsed(),
                        )
                    })
                })
            };
            if let Some((user_id, session_id, since)) = used {
                check_account(&user_id)?;
                if !session_id.is_empty() {
                    check_session(&session_id)?;
                    if since < Duration::from_secs(5) {
                        return Err(AuthError::RefreshSuperseded);
                    }
                }
                eprintln!(
                    "ERROR Refresh token reuse detected; all sessions invalidated (user_id {user_id})"
                );
                // logError: claims the request's error, then EmitAppEvent.
                if crate::logx::claim_request_error() {
                    let now = std::time::SystemTime::now();
                    let stamp = |t: std::time::SystemTime| {
                        let secs = t
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_secs() as i64)
                            .unwrap_or(0);
                        crate::gotime::rfc3339_nano(secs * 1_000_000)
                    };
                    let reuse = stamp(now);
                    let original = stamp(now - since);
                    crate::logx::app_event_ctx(
                        "auth",
                        crate::admin::applog::Level::Error,
                        "auth",
                        Some(&user_id),
                        "Refresh token reuse detected — all sessions invalidated",
                        &[
                            ("event", "token_compromise_detected"),
                            ("severity", "critical"),
                            (
                                "action_taken",
                                "all_sessions_invalidated,token_version_incremented",
                            ),
                            ("reuse_window_at", &reuse),
                            ("original_used", &original),
                        ],
                    )
                    .forward();
                }
                match repo::revoke_all(&self.pool, &user_id, now_unix()).await {
                    Ok(()) => {
                        crate::permcache::invalidate_user(&user_id);
                        crate::hub::publish::disconnect_user(&user_id);
                    }
                    Err(e) => {
                        eprintln!("WARN failed to revoke logical sessions: {e}");
                        crate::logx::Rec::warn("auth", "failed to revoke logical sessions")
                            .str("user_id", &user_id)
                            .forward();
                    }
                }
                return Err(go(
                    Sentinel::Unauthorized,
                    "token reuse detected, all sessions invalidated",
                ));
            }
            return Err(go(Sentinel::Unauthorized, "invalid refresh token"));
        };
        check_account(&session.user_id)?;
        check_session(&session.auth_session_id)?;
        if now_unix() > session.expires_at {
            repo::delete_session(&mut conn, &session.id).await?;
            return Err(go(Sentinel::Unauthorized, "refresh token expired"));
        }

        // refreshBoundTokens.
        let Some(mut user) = repo::user_by_id(&mut conn, &session.user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        if user.is_platform_banned {
            return Err(bare(Sentinel::Forbidden));
        }
        if session.token_version != user.token_version {
            return Err(go(Sentinel::Unauthorized, "session revoked"));
        }
        let expires = now_unix() + self.refresh_exp;
        let mut logical = if session.auth_session_id.is_empty() {
            self.new_auth_session(meta, &user.id, user.token_version, expires)
        } else {
            match repo::active_auth_session(
                &mut conn,
                &user.id,
                &session.auth_session_id,
                now_unix(),
            )
            .await?
            {
                Some(s) => s,
                None => return Err(bare(Sentinel::Unauthorized)),
            }
        };
        drop(conn);
        logical.expires_at = expires;
        if logical.client_type == "unknown" {
            logical.client_type = meta.client_type.clone();
            logical.user_agent = meta.user_agent.clone();
        }
        let mut next = RefreshSession {
            user_id: user.id.clone(),
            refresh_token: repo::random_hex(32),
            expires_at: expires,
            ..RefreshSession::default()
        };
        let access_token = self.access_token(&user, &logical.id);
        if !repo::rotate_refresh(&self.pool, &session, &mut next, &logical, now_unix()).await? {
            if !session.auth_session_id.is_empty()
                && self
                    .validate_session(&user.id, &session.auth_session_id)
                    .await
                    .is_ok()
            {
                return Err(AuthError::RefreshSuperseded);
            }
            return Err(go(
                Sentinel::Unauthorized,
                "refresh token already consumed or session revoked",
            ));
        }
        {
            let mut map = self.used_refresh.lock().unwrap_or_else(|e| e.into_inner());
            let now = Instant::now();
            map.insert(
                token_hash,
                UsedRefresh {
                    user_id: user.id.clone(),
                    session_id: logical.id.clone(),
                    rotated_at: now,
                    expires_at: now + Duration::from_secs(self.refresh_exp.max(0) as u64),
                },
            );
            if map.len() > USED_REFRESH_EMERGENCY_THRESHOLD {
                map.retain(|_, e| now <= e.expires_at);
            }
        }
        user.password_hash.clear();
        Ok(Tokens {
            access_token,
            refresh_token: next.refresh_token,
            user,
            session_id: logical.id,
        })
    }

    // ------------------------------------------------------------ sessions

    /// ValidateSession.
    pub async fn validate_session(&self, user_id: &str, session_id: &str) -> AuthResult<()> {
        self.validate_session_conn(user_id, session_id)
            .await
            .map(drop)
    }

    /// ValidateSession, handing back the connection it read on: the auth
    /// gate keeps it for the reads that follow (`web::require_auth`).
    pub async fn validate_session_conn(
        &self,
        user_id: &str,
        session_id: &str,
    ) -> AuthResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        if session_id.is_empty() {
            return Err(go(Sentinel::Unauthorized, "session upgrade required"));
        }
        let mut conn = self.pool.acquire().await?;
        match repo::active_auth_session(&mut conn, user_id, session_id, now_unix()).await? {
            Some(_) => Ok(conn),
            None => Err(go(Sentinel::Unauthorized, "session revoked or expired")),
        }
    }

    /// EndSession.
    pub async fn end_session(&self, user_id: &str, session_id: &str) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        repo::revoke_auth_session(&mut conn, user_id, session_id, now_unix()).await?;
        crate::hub::publish::disconnect_session(user_id, session_id);
        Ok(())
    }

    /// Logout(refreshToken) for a request without a bound session.
    pub async fn logout_refresh(&self, token: &str, expected_user: &str) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        let Some(session) = repo::session_by_refresh_token(&mut conn, token).await? else {
            return Ok(());
        };
        if !expected_user.is_empty() && expected_user != session.user_id {
            return Err(AuthError::AccountMismatch);
        }
        if !session.auth_session_id.is_empty() {
            repo::revoke_auth_session(
                &mut conn,
                &session.user_id,
                &session.auth_session_id,
                now_unix(),
            )
            .await?;
            crate::hub::publish::disconnect_session(&session.user_id, &session.auth_session_id);
            repo::delete_session(&mut conn, &session.id).await?;
            return Ok(());
        }
        // UpdateStatus(offline) stamps last_seen_at.
        sqlx::query("UPDATE users SET status = $1, last_seen_at = CURRENT_TIMESTAMP WHERE id = $2")
            .bind("offline")
            .bind(&session.user_id)
            .execute(&mut *conn)
            .await?;
        repo::delete_session(&mut conn, &session.id).await?;
        Ok(())
    }

    /// RevokeAllSessionsVerified.
    pub async fn revoke_all_verified(
        &self,
        user_id: &str,
        current: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<()> {
        self.verify_session_action(user_id, current, password, code)
            .await?;
        repo::revoke_all(&self.pool, user_id, now_unix()).await?;
        crate::permcache::invalidate_user(user_id);
        crate::hub::publish::disconnect_user(user_id);
        Ok(())
    }

    /// verifySessionAction.
    pub(crate) async fn verify_session_action(
        &self,
        user_id: &str,
        current: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<()> {
        self.validate_session(user_id, current).await?;
        self.mfa_attempt(user_id).await?;
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if !bcrypt_verify(user.password_hash, password.to_string()).await {
            return Err(go(Sentinel::Unauthorized, "current password is incorrect"));
        }
        let mut conn = self.pool.acquire().await?;
        let secret = repo::mfa_secret(&mut conn, user_id).await?;
        drop(conn);
        if !secret.is_empty() {
            if code.trim().is_empty() {
                return Err(AuthError::MfaRequired);
            }
            self.mfa_verify(user_id, code).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ MFA

    async fn mfa_attempt(&self, user_id: &str) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        if !repo::mfa_reserve_attempt(&mut conn, user_id, now_unix()).await? {
            return Err(AuthError::MfaRateLimited);
        }
        Ok(())
    }

    /// MFAService.CheckLogin.
    async fn mfa_check_login(&self, user_id: &str, code: &str) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        let secret = repo::mfa_secret(&mut conn, user_id).await?;
        drop(conn);
        if secret.is_empty() {
            return Ok(());
        }
        if code.trim().is_empty() {
            return Err(AuthError::MfaRequired);
        }
        self.mfa_attempt(user_id).await?;
        self.mfa_verify(user_id, code).await.map(|_| ())
    }

    /// MFAService.verify.
    async fn mfa_verify(&self, user_id: &str, code: &str) -> AuthResult<repo::MfaRecord> {
        let mut conn = self.pool.acquire().await?;
        let record = repo::mfa_record(&mut conn, user_id).await?;
        let record_secret = record.secret.clone();
        if record_secret.is_empty() {
            return Err(AuthError::MfaInvalid);
        }
        let plain =
            crate::gocrypto::decrypt(&record_secret, &mfa_account_key(&self.mfa_key, user_id))
                .map_err(|_| bare(Sentinel::Internal))?;
        let plain = String::from_utf8_lossy(&plain).into_owned();
        let ok = match crate::gocrypto::match_totp(&plain, code, now_unix()) {
            Some(step) => repo::mfa_consume_totp(&mut conn, user_id, &record_secret, step).await?,
            None => {
                repo::mfa_consume_recovery(
                    &mut conn,
                    user_id,
                    &record_secret,
                    &recovery_hash(user_id, code),
                )
                .await?
            }
        };
        if !ok {
            return Err(AuthError::MfaInvalid);
        }
        Ok(record)
    }
}

/// MFAService.accountKey.
fn mfa_account_key(key: &[u8; 32], user_id: &str) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    mac.update(format!("hichat-account-mfa-v1:{user_id}").as_bytes());
    mac.finalize().into_bytes().into()
}

/// recoveryHash: strings.ToLower is a simple per-rune mapping, which differs
/// from Rust's full mapping only for U+0130.
fn recovery_hash(user_id: &str, code: &str) -> String {
    let normalized: String = code
        .trim()
        .replace('-', "")
        .chars()
        .flat_map(|c| match c {
            'İ' => vec!['i'],
            c => c.to_lowercase().collect(),
        })
        .collect();
    let sum = Sha256::digest(format!("hichat-recovery-v1:{user_id}:{normalized}").as_bytes());
    repo::hex_lower(&sum)
}

/// authService.logWarn: an auth app event with the request's context.
pub(crate) fn auth_warn(user_id: &str, message: &str, metadata: &[(&str, &str)]) {
    crate::logx::app_event_ctx(
        "auth",
        crate::admin::applog::Level::Warn,
        "auth",
        Some(user_id),
        message,
        metadata,
    )
    .forward();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_metadata_cleaning() {
        let m = Meta::new("electron", b"UA\x01\x7f ok");
        assert_eq!(
            (m.client_type.as_str(), m.user_agent.as_str()),
            ("electron", "UA ok")
        );
        assert_eq!(Meta::new("capacitor", b"").client_type, "unknown");
        assert_eq!(Meta::new("Electron", b"").client_type, "unknown");
        let long = "é".repeat(200);
        let m = Meta::new("web", long.as_bytes());
        assert_eq!(m.user_agent.len(), 256);
        let m = Meta::new("web", format!("a{long}").as_bytes());
        assert_eq!(m.user_agent.len(), 255);
        assert_eq!(Meta::new("", b"\xffx").user_agent, "\u{FFFD}x");
    }

    #[test]
    fn mfa_derivations_match_reference() {
        assert_eq!(
            recovery_hash("user1", " ABCD-1234 "),
            "d8aeeab52c7f2a8670869ae0a1a128399443451193ac0e94ae0a23e6e90ab07e"
        );
        let key: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(
            repo::hex_lower(&mfa_account_key(&key, "user1")),
            "f4b1f433b12e365a0134441944d7eb8a31d02df32548abe0c21efc9eb8842c0b"
        );
    }
}
