//! The repository queries the auth paths use, as the Go PostgreSQL dialect
//! layer sends them (`?` bound as `$n`, booleans as 0/1). Sources:
//! repository/sqlite_user*.go, sqlite_session.go, sqlite_auth_session.go,
//! sqlite_account_lifecycle.go and sqlite_mfa.go.

use super::user::{User, user_columns};
use crate::epoch_micros;
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool, Row};

pub type DbResult<T> = Result<T, sqlx::Error>;

/// repository.generateIDN: n random bytes as lower-case hex.
pub fn random_hex(n: usize) -> String {
    let mut raw = vec![0u8; n];
    getrandom::fill(&mut raw).expect("operating system randomness");
    hex_lower(&raw)
}

pub fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// hashRefreshToken.
pub fn hash_refresh_token(token: &str) -> String {
    hex_lower(&Sha256::digest(token.as_bytes()))
}

pub async fn user_by_id(db: &mut PgConnection, id: &str) -> DbResult<Option<User>> {
    let sql = concat!(
        "SELECT ",
        user_columns!(),
        ", ",
        epoch_micros!("last_seen_at"),
        " FROM users WHERE id = $1"
    );
    let row = sqlx::query(sql).bind(id).fetch_optional(db).await?;
    row.map(|r| User::from_row(&r, true)).transpose()
}

pub async fn user_by_username(db: &mut PgConnection, username: &str) -> DbResult<Option<User>> {
    let sql = concat!(
        "SELECT ",
        user_columns!(),
        " FROM users WHERE hichat_ascii_lower(username) = hichat_ascii_lower($1)"
    );
    let row = sqlx::query(sql).bind(username).fetch_optional(db).await?;
    row.map(|r| User::from_row(&r, false)).transpose()
}

pub async fn is_email_platform_banned(db: &mut PgConnection, email: &str) -> DbResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users WHERE email = $1 AND is_platform_banned = 1",
    )
    .bind(email)
    .fetch_one(db)
    .await?;
    Ok(n > 0)
}

pub enum CreateUserError {
    EmailTaken,
    UsernameTaken,
    Db(sqlx::Error),
}

/// sqliteUserRepo.Create: a fresh 8-byte id, then created_at read back.
pub async fn create_user(db: &mut PgConnection, user: &mut User) -> Result<(), CreateUserError> {
    user.id = random_hex(8);
    let result = sqlx::query(
        "INSERT INTO users (id, username, display_name, avatar_url, password_hash, status, email, language, is_platform_admin) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
    )
    .bind(&user.id)
    .bind(&user.username)
    .bind(&user.display_name)
    .bind(&user.avatar_url)
    .bind(&user.password_hash)
    .bind(&user.status)
    .bind(&user.email)
    .bind(&user.language)
    .bind(i64::from(user.is_platform_admin))
    .execute(&mut *db)
    .await;
    if let Err(e) = result {
        if let sqlx::Error::Database(d) = &e
            && d.code().as_deref() == Some("23505")
        {
            let text = format!("{} {}", d.message(), d.constraint().unwrap_or(""));
            return Err(if text.contains("idx_users_email") {
                CreateUserError::EmailTaken
            } else {
                CreateUserError::UsernameTaken
            });
        }
        return Err(CreateUserError::Db(e));
    }
    let sql = concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM users WHERE id = $1"
    );
    if let Ok(Some(t)) = sqlx::query_scalar::<_, Option<i64>>(sql)
        .bind(&user.id)
        .fetch_one(&mut *db)
        .await
    {
        user.created_at = Some(t);
    }
    Ok(())
}

/// models.AuthSession.
#[derive(Debug, Clone, Default)]
pub struct AuthSession {
    pub id: String,
    pub user_id: String,
    pub token_version: i64,
    pub client_type: String,
    pub user_agent: String,
    pub created_at: i64,
    pub last_active_at: i64,
    pub expires_at: i64,
}

/// sqliteAuthSessionRepo.Create: false when the user is gone, banned,
/// disabled or at another token version (Go returns ErrUnauthorized).
pub async fn create_auth_session(db: &mut PgConnection, s: &AuthSession) -> DbResult<bool> {
    let done = sqlx::query(
        "INSERT INTO auth_sessions(id,user_id,token_version,client_type,user_agent,created_at,last_active_at,expires_at) \
         SELECT $1,$2,$3,$4,$5,$6,$7,$8 FROM users WHERE id=$9 AND token_version=$10 AND is_platform_banned=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=users.id AND disabled_at IS NOT NULL)",
    )
    .bind(&s.id)
    .bind(&s.user_id)
    .bind(s.token_version)
    .bind(&s.client_type)
    .bind(&s.user_agent)
    .bind(s.created_at)
    .bind(s.last_active_at)
    .bind(s.expires_at)
    .bind(&s.user_id)
    .bind(s.token_version)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// models.Session as the refresh paths need it.
#[derive(Debug, Clone, Default)]
pub struct RefreshSession {
    pub id: String,
    pub user_id: String,
    pub refresh_token: String,
    /// Unix seconds; Go writes "2006-01-02 15:04:05" in UTC, so whole seconds.
    pub expires_at: i64,
    pub auth_session_id: String,
    pub token_version: i64,
}

/// sqliteSessionRepo.Create: a fresh 8-byte id; the legacy refresh_token
/// column holds the hash too.
pub async fn create_refresh_session(db: &mut PgConnection, s: &mut RefreshSession) -> DbResult<()> {
    s.id = random_hex(8);
    let hash = hash_refresh_token(&s.refresh_token);
    sqlx::query(
        "INSERT INTO sessions (id, user_id, refresh_token_hash, refresh_token, expires_at, auth_session_id, token_version) \
         VALUES ($1, $2, $3, $3, to_timestamp($4), NULLIF($5,''), $6)",
    )
    .bind(&s.id)
    .bind(&s.user_id)
    .bind(&hash)
    .bind(s.expires_at as f64)
    .bind(&s.auth_session_id)
    .bind(s.token_version)
    .execute(db)
    .await?;
    Ok(())
}

pub async fn session_by_refresh_token(
    db: &mut PgConnection,
    token: &str,
) -> DbResult<Option<RefreshSession>> {
    let sql = concat!(
        "SELECT id, user_id, ",
        epoch_micros!("expires_at"),
        ", COALESCE(auth_session_id,''), token_version FROM sessions WHERE refresh_token_hash = $1"
    );
    let row = sqlx::query(sql)
        .bind(hash_refresh_token(token))
        .fetch_optional(db)
        .await?;
    row.map(|r| {
        let micros: i64 = r.try_get(2)?;
        Ok(RefreshSession {
            id: r.try_get(0)?,
            user_id: r.try_get(1)?,
            refresh_token: token.to_string(),
            expires_at: micros.div_euclid(1_000_000),
            auth_session_id: r.try_get(3)?,
            token_version: r.try_get(4)?,
        })
    })
    .transpose()
}

pub async fn delete_session(db: &mut PgConnection, id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM sessions WHERE id = $1")
        .bind(id)
        .execute(db)
        .await?;
    Ok(())
}

/// sqliteAuthSessionRepo.GetActive, with TouchAuthSession inline when the
/// session was last active more than a minute ago.
pub async fn active_auth_session(
    db: &mut PgConnection,
    user_id: &str,
    id: &str,
    now: i64,
) -> DbResult<Option<AuthSession>> {
    let row = sqlx::query(
        "SELECT a.id,a.user_id,a.token_version,a.client_type,a.user_agent,a.created_at,a.last_active_at,a.expires_at \
         FROM auth_sessions a JOIN users u ON u.id=a.user_id AND u.token_version=a.token_version \
         WHERE a.id=$1 AND a.user_id=$2 AND a.revoked_at IS NULL AND a.expires_at>$3 AND u.is_platform_banned=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=u.id AND disabled_at IS NOT NULL)",
    )
    .bind(id)
    .bind(user_id)
    .bind(now)
    .fetch_optional(&mut *db)
    .await?;
    let Some(r) = row else { return Ok(None) };
    let mut s = AuthSession {
        id: r.try_get(0)?,
        user_id: r.try_get(1)?,
        token_version: r.try_get(2)?,
        client_type: r.try_get(3)?,
        user_agent: r.try_get(4)?,
        created_at: r.try_get(5)?,
        last_active_at: r.try_get(6)?,
        expires_at: r.try_get(7)?,
    };
    if s.last_active_at < now - 60 {
        let touched = sqlx::query(
            "UPDATE auth_sessions SET last_active_at=$1 WHERE id=$2 AND user_id=$3 AND revoked_at IS NULL AND last_active_at<$4",
        )
        .bind(now)
        .bind(id)
        .bind(user_id)
        .bind(now - 60)
        .execute(&mut *db)
        .await;
        if touched.is_ok_and(|t| t.rows_affected() == 1) {
            s.last_active_at = now;
        }
    }
    Ok(Some(s))
}

/// sqliteAuthSessionRepo.Revoke without the acting-session condition.
pub async fn revoke_auth_session(
    db: &mut PgConnection,
    user_id: &str,
    id: &str,
    now: i64,
) -> DbResult<bool> {
    let done = sqlx::query(
        "UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1) WHERE user_id=$2 AND id=$3",
    )
    .bind(now)
    .bind(user_id)
    .bind(id)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// sqliteAuthSessionRepo.RevokeAll: one transaction.
pub async fn revoke_all(pool: &PgPool, user_id: &str, now: i64) -> DbResult<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("UPDATE users SET token_version=token_version+1 WHERE id=$1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1) WHERE user_id=$2")
        .bind(now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id=$1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Ok(false) is Go's pkg.ErrUnauthorized from inside the transaction.
pub async fn create_with_refresh(
    pool: &PgPool,
    logical: &AuthSession,
    refresh: &mut RefreshSession,
) -> DbResult<bool> {
    let mut tx = pool.begin().await?;
    if !create_auth_session(&mut tx, logical).await? {
        return Ok(false);
    }
    refresh.auth_session_id = logical.id.clone();
    refresh.token_version = logical.token_version;
    create_refresh_session(&mut tx, refresh).await?;
    sqlx::query("UPDATE users SET status='online' WHERE id=$1")
        .bind(&logical.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// sqliteAuthSessionRepo.RotateRefresh: Ok(false) when the old refresh row
/// or the logical session is no longer usable.
pub async fn rotate_refresh(
    pool: &PgPool,
    old: &RefreshSession,
    next: &mut RefreshSession,
    logical: &AuthSession,
    now: i64,
) -> DbResult<bool> {
    let mut tx = pool.begin().await?;
    let deleted = sqlx::query(
        "DELETE FROM sessions WHERE id=$1 AND user_id=$2 AND refresh_token_hash=$3 AND token_version=$4",
    )
    .bind(&old.id)
    .bind(&old.user_id)
    .bind(hash_refresh_token(&old.refresh_token))
    .bind(old.token_version)
    .execute(&mut *tx)
    .await?;
    if deleted.rows_affected() != 1 {
        return Ok(false);
    }
    if old.auth_session_id.is_empty() {
        if !create_auth_session(&mut tx, logical).await? {
            return Ok(false);
        }
    } else {
        let updated = sqlx::query(
            "UPDATE auth_sessions SET last_active_at=$1,expires_at=$2,\
             client_type=CASE WHEN client_type='unknown' THEN $3 ELSE client_type END,\
             user_agent=CASE WHEN user_agent='' THEN $4 ELSE user_agent END \
             WHERE id=$5 AND user_id=$6 AND revoked_at IS NULL AND expires_at>$7 AND token_version=$8 \
             AND EXISTS(SELECT 1 FROM users WHERE id=$9 AND token_version=$10 AND is_platform_banned=0 \
             AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=users.id AND disabled_at IS NOT NULL))",
        )
        .bind(now)
        .bind(logical.expires_at)
        .bind(&logical.client_type)
        .bind(&logical.user_agent)
        .bind(&logical.id)
        .bind(&old.user_id)
        .bind(now)
        .bind(old.token_version)
        .bind(&old.user_id)
        .bind(old.token_version)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Ok(false);
        }
    }
    next.auth_session_id = logical.id.clone();
    next.token_version = logical.token_version;
    create_refresh_session(&mut tx, next).await?;
    tx.commit().await?;
    Ok(true)
}

/// sqliteAccountLifecycleRepo.Get: None when the user does not exist,
/// otherwise disabled_at.
pub async fn lifecycle_disabled_at(
    db: &mut PgConnection,
    user_id: &str,
) -> DbResult<Option<Option<i64>>> {
    let row = sqlx::query(
        "SELECT a.disabled_at,COALESCE(a.version,0) FROM users u LEFT JOIN account_lifecycle a ON a.user_id=u.id WHERE u.id=$1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| r.try_get::<Option<i64>, _>(0)).transpose()
}

/// sqliteMFARepo.Get, the enabled secret only ("" when MFA is off).
pub async fn mfa_secret(db: &mut PgConnection, user_id: &str) -> DbResult<String> {
    let row = sqlx::query(
        "SELECT COALESCE(secret,''), json_array_length(recovery_hashes) FROM account_mfa WHERE user_id=$1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    match row {
        Some(r) => r.try_get(0),
        None => Ok(String::new()),
    }
}

/// sqliteMFARepo.ReserveAttempt: five attempts per five minutes.
pub async fn mfa_reserve_attempt(db: &mut PgConnection, user_id: &str, now: i64) -> DbResult<bool> {
    sqlx::query("INSERT INTO account_mfa(user_id) VALUES($1) ON CONFLICT(user_id) DO NOTHING")
        .bind(user_id)
        .execute(&mut *db)
        .await?;
    let done = sqlx::query(
        "UPDATE account_mfa SET attempt_count=CASE WHEN attempt_window<=$1 THEN 1 ELSE attempt_count+1 END, \
         attempt_window=CASE WHEN attempt_window<=$2 THEN $3 ELSE attempt_window END \
         WHERE user_id=$4 AND (attempt_window<=$5 OR attempt_count<5)",
    )
    .bind(now - 300)
    .bind(now - 300)
    .bind(now)
    .bind(user_id)
    .bind(now - 300)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub async fn mfa_consume_totp(
    db: &mut PgConnection,
    user_id: &str,
    secret: &str,
    step: i64,
) -> DbResult<bool> {
    let done = sqlx::query(
        "UPDATE account_mfa SET last_step=$1 WHERE user_id=$2 AND secret=$3 AND last_step<$4",
    )
    .bind(step)
    .bind(user_id)
    .bind(secret)
    .bind(step)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub async fn mfa_consume_recovery(
    db: &mut PgConnection,
    user_id: &str,
    secret: &str,
    hash: &str,
) -> DbResult<bool> {
    let done = sqlx::query(
        "UPDATE account_mfa SET recovery_hashes=(recovery_hashes::jsonb - \
         (SELECT (ordinality-1)::integer FROM jsonb_array_elements_text(recovery_hashes::jsonb) WITH ORDINALITY \
          WHERE value=$1 LIMIT 1))::text \
         WHERE user_id=$2 AND secret=$3 AND recovery_hashes::jsonb @> jsonb_build_array($4::text)",
    )
    .bind(hash)
    .bind(user_id)
    .bind(secret)
    .bind(hash)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}
