//! The repository queries the auth paths use, as the Go PostgreSQL dialect
//! layer sends them (`?` bound as `$n`, booleans as 0/1). Sources:
//! repository/sqlite_user*.go, sqlite_session.go, sqlite_auth_session.go,
//! sqlite_account_lifecycle.go and sqlite_mfa.go.

use super::user::{User, user_columns};
use crate::db::wrap;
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
    let row = sqlx::query(sql)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get user by id"))?;
    row.map(|r| User::from_row(&r, true)).transpose()
}

pub async fn user_by_username(db: &mut PgConnection, username: &str) -> DbResult<Option<User>> {
    let sql = concat!(
        "SELECT ",
        user_columns!(),
        " FROM users WHERE hichat_ascii_lower(username) = hichat_ascii_lower($1)"
    );
    let row = sqlx::query(sql)
        .bind(username)
        .fetch_optional(db)
        .await
        .map_err(wrap("failed to get user by username"))?;
    row.map(|r| User::from_row(&r, false)).transpose()
}

pub async fn is_email_platform_banned(db: &mut PgConnection, email: &str) -> DbResult<bool> {
    let n: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM users WHERE email = $1 AND is_platform_banned = 1",
    )
    .bind(email)
    .fetch_one(db)
    .await
    .map_err(wrap("failed to check email platform ban"))?;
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
    .await.map_err(wrap("failed to create session"))?;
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
        .await
        .map_err(wrap("failed to get session by refresh token"))?;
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
        .await
        .map_err(wrap("failed to delete session"))?;
    Ok(())
}

/// sqliteAuthSessionRepo.GetActive with its touch scheduler: when the session
/// was last active more than a minute ago the writer in `touch` records it,
/// and the answer already says so.
pub async fn active_auth_session(
    db: &mut PgConnection,
    user_id: &str,
    id: &str,
    now: i64,
) -> DbResult<Option<AuthSession>> {
    let mut session = read_active(db, user_id, id, now).await?;
    if let Some(s) = &mut session
        && s.last_active_at < now - 60
        && (super::touch::schedule(user_id, id, now)
            || touch_session(db, user_id, id, now).await.unwrap_or(false))
    {
        s.last_active_at = now;
    }
    Ok(session)
}

/// TouchAuthSession: was the session's activity recorded?
pub async fn touch_session(
    db: &mut PgConnection,
    user_id: &str,
    id: &str,
    now: i64,
) -> DbResult<bool> {
    let done = sqlx::query(
        "UPDATE auth_sessions SET last_active_at=$1 WHERE id=$2 AND user_id=$3 AND revoked_at IS NULL AND last_active_at<$4",
    )
    .bind(now)
    .bind(id)
    .bind(user_id)
    .bind(now - 60)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

async fn read_active(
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
    Ok(Some(AuthSession {
        id: r.try_get(0)?,
        user_id: r.try_get(1)?,
        token_version: r.try_get(2)?,
        client_type: r.try_get(3)?,
        user_agent: r.try_get(4)?,
        created_at: r.try_get(5)?,
        last_active_at: r.try_get(6)?,
        expires_at: r.try_get(7)?,
    }))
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

// ---------------------------------------------------------------- sessions

fn auth_session_from(r: &sqlx::postgres::PgRow) -> DbResult<AuthSession> {
    Ok(AuthSession {
        id: r.try_get(0)?,
        user_id: r.try_get(1)?,
        token_version: r.try_get(2)?,
        client_type: r.try_get(3)?,
        user_agent: r.try_get(4)?,
        created_at: r.try_get(5)?,
        last_active_at: r.try_get(6)?,
        expires_at: r.try_get(7)?,
    })
}

/// sqliteAuthSessionRepo.ListActive.
pub async fn list_active(
    db: &mut PgConnection,
    user_id: &str,
    now: i64,
) -> DbResult<Vec<AuthSession>> {
    let rows = sqlx::query(
        "SELECT a.id,a.user_id,a.token_version,a.client_type,a.user_agent,a.created_at,a.last_active_at,a.expires_at \
         FROM auth_sessions a JOIN users u ON u.id=a.user_id AND u.token_version=a.token_version \
         WHERE a.user_id=$1 AND a.revoked_at IS NULL AND a.expires_at>$2 ORDER BY a.last_active_at DESC,a.id",
    )
    .bind(user_id)
    .bind(now)
    .fetch_all(db)
    .await?;
    rows.iter().map(auth_session_from).collect()
}

/// sqliteAuthSessionRepo.Revoke with the acting-session condition.
pub async fn revoke_auth_session_as(
    db: &mut PgConnection,
    user_id: &str,
    id: &str,
    now: i64,
    actor: &str,
) -> DbResult<bool> {
    let done = sqlx::query(
        "UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1) WHERE user_id=$2 AND id=$3 \
         AND EXISTS(SELECT 1 FROM auth_sessions actor JOIN users u ON u.id=actor.user_id AND u.token_version=actor.token_version \
         WHERE actor.id=$4 AND actor.user_id=$5 AND actor.revoked_at IS NULL AND actor.expires_at>$6)",
    )
    .bind(now)
    .bind(user_id)
    .bind(id)
    .bind(actor)
    .bind(user_id)
    .bind(now)
    .execute(db)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// sqliteAuthSessionRepo.RevokeOthers: None is Go's pkg.ErrUnauthorized.
pub async fn revoke_others(
    pool: &PgPool,
    user_id: &str,
    current: &str,
    now: i64,
) -> DbResult<Option<Vec<String>>> {
    let mut tx = pool.begin().await?;
    // Go's repository over a transaction has no scheduler: the touch is part
    // of it.
    match read_active(&mut tx, user_id, current, now).await? {
        None => return Ok(None),
        Some(s) if s.last_active_at < now - 60 => {
            touch_session(&mut tx, user_id, current, now).await?;
        }
        Some(_) => {}
    }
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM auth_sessions WHERE user_id=$1 AND id<>$2 AND revoked_at IS NULL AND expires_at>$3",
    )
    .bind(user_id)
    .bind(current)
    .bind(now)
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE auth_sessions SET revoked_at=$1 WHERE user_id=$2 AND id<>$3 AND revoked_at IS NULL",
    )
    .bind(now)
    .bind(user_id)
    .bind(current)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(ids))
}

/// The one proof UpdatePasswordAndRevoke accepts.
pub enum PasswordProof<'a> {
    /// The password hash the service already checked.
    Expected(&'a str),
    /// A live reset-token hash.
    Reset(&'a str),
}

/// sqliteAuthSessionRepo.UpdatePasswordAndRevoke on PostgreSQL: Ok(false) is
/// Go's pkg.ErrUnauthorized.
pub async fn update_password_and_revoke(
    pool: &PgPool,
    user_id: &str,
    proof: PasswordProof<'_>,
    new_hash: &str,
    now: i64,
) -> DbResult<bool> {
    let mut tx = pool.begin().await?;
    let done = match proof {
        PasswordProof::Expected(expected) => {
            sqlx::query(
                "UPDATE users SET password_hash=$1,token_version=token_version+1 WHERE id=$2 AND password_hash=$3",
            )
            .bind(new_hash)
            .bind(user_id)
            .bind(expected)
            .execute(&mut *tx)
            .await?
        }
        PasswordProof::Reset(reset_hash) => {
            let locked: Option<String> = sqlx::query_scalar("SELECT id FROM users WHERE id=$1 FOR UPDATE")
                .bind(user_id)
                .fetch_optional(&mut *tx)
                .await?;
            if locked.is_none() {
                return Ok(false);
            }
            sqlx::query(
                "UPDATE users SET password_hash=$1,token_version=token_version+1 WHERE id=$2 \
                 AND EXISTS(SELECT 1 FROM password_reset_tokens WHERE user_id=$3 AND token_hash=$4 \
                 AND CAST(EXTRACT(EPOCH FROM expires_at) AS BIGINT)>$5)",
            )
            .bind(new_hash)
            .bind(user_id)
            .bind(user_id)
            .bind(reset_hash)
            .bind(now)
            .execute(&mut *tx)
            .await?
        }
    };
    if done.rows_affected() != 1 {
        return Ok(false);
    }
    sqlx::query("UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1) WHERE user_id=$2")
        .bind(now)
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id=$1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM password_reset_tokens WHERE user_id=$1")
        .bind(user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// Why sqliteUserRepo.UpdateEmail refused.
pub enum UpdateEmailError {
    Taken,
    NotFound,
    Db(sqlx::Error),
}

/// sqliteUserRepo.UpdateEmail.
pub async fn update_email(
    db: &mut PgConnection,
    user_id: &str,
    email: &str,
) -> Result<(), UpdateEmailError> {
    let done = sqlx::query("UPDATE users SET email = $1 WHERE id = $2")
        .bind(email)
        .bind(user_id)
        .execute(db)
        .await;
    match done {
        Ok(d) if d.rows_affected() == 0 => Err(UpdateEmailError::NotFound),
        Ok(_) => Ok(()),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("23505") => {
            Err(UpdateEmailError::Taken)
        }
        Err(e) => Err(UpdateEmailError::Db(e)),
    }
}

// ---------------------------------------------------------------- reset tokens

pub struct ResetToken {
    pub id: String,
    pub user_id: String,
    /// expires_at in Unix microseconds.
    pub expires_at: i64,
}

/// sqliteResetTokenRepo.GetByTokenHash.
pub async fn reset_token_by_hash(
    db: &mut PgConnection,
    hash: &str,
) -> DbResult<Option<ResetToken>> {
    let row = sqlx::query(concat!(
        "SELECT id, user_id, ",
        epoch_micros!("expires_at"),
        " FROM password_reset_tokens WHERE token_hash = $1"
    ))
    .bind(hash)
    .fetch_optional(db)
    .await
    .map_err(wrap("failed to get password reset token"))?;
    row.map(|r| {
        Ok(ResetToken {
            id: r.try_get(0)?,
            user_id: r.try_get(1)?,
            expires_at: r.try_get(2)?,
        })
    })
    .transpose()
}

pub async fn delete_reset_token(db: &mut PgConnection, id: &str) -> DbResult<()> {
    sqlx::query("DELETE FROM password_reset_tokens WHERE id = $1")
        .bind(id)
        .execute(db)
        .await
        .map_err(wrap("failed to delete password reset token"))?;
    Ok(())
}

// ---------------------------------------------------------------- MFA records

/// models.MFARecord.
#[derive(Default)]
pub struct MfaRecord {
    pub secret: String,
    pub pending_secret: String,
    pub pending_id: String,
    pub pending_expires: i64,
    pub recovery_remaining: i64,
    pub recovery_version: i64,
}

/// sqliteMFARepo.Get: an empty record when the row does not exist.
pub async fn mfa_record(db: &mut PgConnection, user_id: &str) -> DbResult<MfaRecord> {
    let row = sqlx::query(
        "SELECT COALESCE(secret,''), COALESCE(pending_secret,''), COALESCE(pending_id,''), pending_expires, last_step, \
         json_array_length(recovery_hashes)::bigint, recovery_version FROM account_mfa WHERE user_id=$1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    let Some(r) = row else {
        return Ok(MfaRecord::default());
    };
    Ok(MfaRecord {
        secret: r.try_get(0)?,
        pending_secret: r.try_get(1)?,
        pending_id: r.try_get(2)?,
        pending_expires: r.try_get(3)?,
        recovery_remaining: r.try_get(5)?,
        recovery_version: r.try_get(6)?,
    })
}

async fn mfa_update(
    q: sqlx::query::Query<'_, sqlx::Postgres, sqlx::postgres::PgArguments>,
    db: &mut PgConnection,
) -> DbResult<bool> {
    Ok(q.execute(db).await?.rows_affected() == 1)
}

pub async fn mfa_prepare(
    db: &mut PgConnection,
    user_id: &str,
    encrypted: &str,
    setup_id: &str,
    expires: i64,
) -> DbResult<bool> {
    mfa_update(
        sqlx::query("UPDATE account_mfa SET pending_secret=$1, pending_id=$2, pending_expires=$3 WHERE user_id=$4 AND secret IS NULL")
            .bind(encrypted.to_string())
            .bind(setup_id.to_string())
            .bind(expires)
            .bind(user_id.to_string()),
        db,
    )
    .await
}

pub async fn mfa_cancel_setup(
    db: &mut PgConnection,
    user_id: &str,
    setup_id: &str,
) -> DbResult<bool> {
    mfa_update(
        sqlx::query("UPDATE account_mfa SET pending_secret=NULL,pending_id=NULL,pending_expires=0 WHERE user_id=$1 AND pending_id=$2 AND secret IS NULL")
            .bind(user_id.to_string())
            .bind(setup_id.to_string()),
        db,
    )
    .await
}

/// json.Marshal of a []string of hex/dash codes.
fn json_strings(items: &[String]) -> String {
    let parts: Vec<String> = items
        .iter()
        .map(|s| crate::goresp::json_string(s))
        .collect();
    format!("[{}]", parts.join(","))
}

pub async fn mfa_enable(
    db: &mut PgConnection,
    user_id: &str,
    setup_id: &str,
    now: i64,
    step: i64,
    hashes: &[String],
) -> DbResult<bool> {
    mfa_update(
        sqlx::query(
            "UPDATE account_mfa SET secret=pending_secret, pending_secret=NULL, pending_id=NULL, pending_expires=0, last_step=$1, \
             recovery_hashes=$2, recovery_version=recovery_version+1 WHERE user_id=$3 AND secret IS NULL AND pending_id=$4 \
             AND pending_secret IS NOT NULL AND pending_expires>$5",
        )
        .bind(step)
        .bind(json_strings(hashes))
        .bind(user_id.to_string())
        .bind(setup_id.to_string())
        .bind(now),
        db,
    )
    .await
}

pub async fn mfa_replace_recovery(
    db: &mut PgConnection,
    user_id: &str,
    secret: &str,
    version: i64,
    hashes: &[String],
) -> DbResult<bool> {
    mfa_update(
        sqlx::query("UPDATE account_mfa SET recovery_hashes=$1, recovery_version=recovery_version+1 WHERE user_id=$2 AND secret=$3 AND recovery_version=$4")
            .bind(json_strings(hashes))
            .bind(user_id.to_string())
            .bind(secret.to_string())
            .bind(version),
        db,
    )
    .await
}

pub async fn mfa_disable(db: &mut PgConnection, user_id: &str, secret: &str) -> DbResult<bool> {
    mfa_update(
        sqlx::query("UPDATE account_mfa SET secret=NULL, pending_secret=NULL, pending_id=NULL, pending_expires=0, last_step=-1, recovery_hashes='[]' WHERE user_id=$1 AND secret=$2")
            .bind(user_id.to_string())
            .bind(secret.to_string()),
        db,
    )
    .await
}

// ---------------------------------------------------------------- account lifecycle

/// sqliteAccountLifecycleRepo.Get: None when the user does not exist,
/// otherwise (disabled_at, version).
pub async fn lifecycle(
    db: &mut PgConnection,
    user_id: &str,
) -> DbResult<Option<(Option<i64>, i64)>> {
    let row = sqlx::query(
        "SELECT a.disabled_at,COALESCE(a.version,0) FROM users u LEFT JOIN account_lifecycle a ON a.user_id=u.id WHERE u.id=$1",
    )
    .bind(user_id)
    .fetch_optional(db)
    .await?;
    row.map(|r| Ok((r.try_get(0)?, r.try_get(1)?))).transpose()
}

/// sqliteAccountLifecycleRepo.Disable: Ok(false) is Go's pkg.ErrUnauthorized.
pub async fn disable_account(
    pool: &PgPool,
    owner: &str,
    sid: &str,
    expected_hash: &str,
    now: i64,
) -> DbResult<bool> {
    let mut tx = pool.begin().await?;
    let done = sqlx::query(
        "UPDATE users SET status='offline',last_seen_at=CURRENT_TIMESTAMP,token_version=token_version+1 \
         WHERE id=$1 AND password_hash=$2 AND is_bot=0 AND is_platform_banned=0 \
         AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=$3 AND disabled_at IS NOT NULL) \
         AND EXISTS(SELECT 1 FROM auth_sessions WHERE id=$4 AND user_id=users.id AND token_version=users.token_version AND revoked_at IS NULL AND expires_at>$5)",
    )
    .bind(owner)
    .bind(expected_hash)
    .bind(owner)
    .bind(sid)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Ok(false);
    }
    sqlx::query(
        "INSERT INTO account_lifecycle(user_id,disabled_at,version) VALUES($1,$2,1) \
         ON CONFLICT(user_id) DO UPDATE SET disabled_at=excluded.disabled_at,version=account_lifecycle.version+1",
    )
    .bind(owner)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("UPDATE auth_sessions SET revoked_at=COALESCE(revoked_at,$1) WHERE user_id=$2")
        .bind(now)
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id=$1")
        .bind(owner)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// sqliteAccountLifecycleRepo.RestoreWithSession: Ok(false) is Go's
/// pkg.ErrUnauthorized.
pub async fn restore_with_session(
    pool: &PgPool,
    owner: &str,
    version: i64,
    expected_hash: &str,
    logical: &AuthSession,
    refresh: &mut RefreshSession,
) -> DbResult<bool> {
    let mut tx = pool.begin().await?;
    let done = sqlx::query(
        "UPDATE users SET token_version=token_version+1,status='online' WHERE id=$1 AND password_hash=$2 AND token_version=$3 \
         AND is_bot=0 AND is_platform_banned=0 \
         AND EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=$4 AND disabled_at IS NOT NULL AND version=$5)",
    )
    .bind(owner)
    .bind(expected_hash)
    .bind(logical.token_version - 1)
    .bind(owner)
    .bind(version)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Ok(false);
    }
    sqlx::query("UPDATE account_lifecycle SET disabled_at=NULL,version=version+1 WHERE user_id=$1 AND version=$2")
        .bind(owner)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    if !create_auth_session(&mut tx, logical).await? {
        return Ok(false);
    }
    refresh.auth_session_id = logical.id.clone();
    refresh.token_version = logical.token_version;
    create_refresh_session(&mut tx, refresh).await?;
    tx.commit().await?;
    Ok(true)
}

/// next_offset: null or the next page.
fn next_offset_json(next: Option<i64>) -> String {
    next.map_or_else(|| "null".to_string(), |n| n.to_string())
}

/// sqliteAccountStatusRepo.Get as JSON; None is pkg.ErrNotFound.
pub async fn account_status(
    db: &mut PgConnection,
    owner: &str,
    offset: i64,
) -> DbResult<Option<String>> {
    let rows = sqlx::query(
        "WITH active AS (\n\
SELECT 'ban' kind,b.server_id,s.name server_name,b.reason,CAST(EXTRACT(EPOCH FROM b.created_at) AS BIGINT) created_at,CAST(EXTRACT(EPOCH FROM b.expires_at) AS BIGINT) expires_at\n\
FROM bans b JOIN servers s ON s.id=b.server_id WHERE b.user_id=$1 AND (b.expires_at IS NULL OR b.expires_at>CURRENT_TIMESTAMP)\n\
UNION ALL\n\
SELECT 'timeout',m.server_id,s.name,m.reason,CAST(EXTRACT(EPOCH FROM m.created_at) AS BIGINT),CAST(EXTRACT(EPOCH FROM m.expires_at) AS BIGINT)\n\
FROM member_timeouts m JOIN servers s ON s.id=m.server_id WHERE m.user_id=$2 AND m.expires_at>CURRENT_TIMESTAMP\n\
), page AS (SELECT * FROM active ORDER BY created_at DESC,kind,server_id LIMIT 51 OFFSET $3)\n\
SELECT u.is_platform_banned,CASE WHEN u.is_platform_banned <> 0 THEN COALESCE(u.platform_ban_reason,'') ELSE '' END,CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT),p.kind,p.server_id,p.server_name,p.reason,p.created_at,p.expires_at\n\
FROM users u LEFT JOIN page p ON 1=1 WHERE u.id=$4 ORDER BY p.created_at DESC,p.kind,p.server_id",
    )
    .bind(owner)
    .bind(owner)
    .bind(offset)
    .bind(owner)
    .fetch_all(db)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let banned = super::user::go_bool(first.try_get(0)?)?;
    let reason: String = first.try_get(1)?;
    let checked: i64 = first.try_get(2)?;
    let mut items = Vec::new();
    let mut next = None;
    for r in &rows {
        // Every row repeats the user columns; Go scans them each time.
        super::user::go_bool(r.try_get(0)?)?;
        let Some(kind) = r.try_get::<Option<String>, _>(3)? else {
            continue;
        };
        if items.len() == 50 {
            next = Some(offset + 50);
            continue;
        }
        let expires: Option<i64> = r.try_get(8)?;
        items.push(
            crate::goresp::Obj::new()
                .str("kind", &kind)
                .str(
                    "server_id",
                    &r.try_get::<Option<String>, _>(4)?.unwrap_or_default(),
                )
                .str(
                    "server_name",
                    &r.try_get::<Option<String>, _>(5)?.unwrap_or_default(),
                )
                .str(
                    "reason",
                    &r.try_get::<Option<String>, _>(6)?.unwrap_or_default(),
                )
                .raw(
                    "created_at",
                    &r.try_get::<Option<i64>, _>(7)?.unwrap_or(0).to_string(),
                )
                .raw("expires_at", &next_offset_json(expires))
                .finish(),
        );
    }
    let mut obj = crate::goresp::Obj::new().bool("platform_banned", banned);
    if !reason.is_empty() {
        obj = obj.str("platform_reason", &reason);
    }
    Ok(Some(
        obj.raw("checked_at", &checked.to_string())
            .raw("restrictions", &format!("[{}]", items.join(",")))
            .raw("next_offset", &next_offset_json(next))
            .finish(),
    ))
}

/// sqliteAccountDeletionStatusRepo.Get as JSON; None is pkg.ErrNotFound.
pub async fn deletion_status(
    db: &mut PgConnection,
    owner: &str,
    offset: i64,
) -> DbResult<Option<String>> {
    let rows = sqlx::query(
        "WITH owned AS (\n\
\t SELECT 'server' kind,id,name FROM servers WHERE owner_id=$1\n\
\t UNION ALL SELECT 'application',id,COALESCE(NULLIF(display_name,''),username) FROM users WHERE owner_user_id=$1\n\
\t), page AS (SELECT * FROM owned ORDER BY kind,id LIMIT 51 OFFSET $2)\n\
\tSELECT u.is_platform_admin,(SELECT COUNT(*) FROM owned),CAST(EXTRACT(EPOCH FROM CURRENT_TIMESTAMP) AS BIGINT),p.kind,p.id,p.name\n\
\tFROM users u LEFT JOIN page p ON 1=1 WHERE u.id=$1 AND u.deleted_at IS NULL ORDER BY p.kind,p.id",
    )
    .bind(owner)
    .bind(offset)
    .fetch_all(db)
    .await?;
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let admin = super::user::go_bool(first.try_get(0)?)?;
    let owned: i64 = first.try_get(1)?;
    let checked: i64 = first.try_get(2)?;
    let mut items = Vec::new();
    let mut next = None;
    for r in &rows {
        super::user::go_bool(r.try_get(0)?)?;
        let Some(kind) = r.try_get::<Option<String>, _>(3)? else {
            continue;
        };
        if items.len() == 50 {
            next = Some(offset + 50);
            continue;
        }
        items.push(
            crate::goresp::Obj::new()
                .str("kind", &kind)
                .str(
                    "id",
                    &r.try_get::<Option<String>, _>(4)?.unwrap_or_default(),
                )
                .str(
                    "name",
                    &r.try_get::<Option<String>, _>(5)?.unwrap_or_default(),
                )
                .finish(),
        );
    }
    Ok(Some(
        crate::goresp::Obj::new()
            .bool("platform_admin", admin)
            .raw("owned_count", &owned.to_string())
            .raw("resources", &format!("[{}]", items.join(",")))
            .raw("next_offset", &next_offset_json(next))
            .raw("checked_at", &checked.to_string())
            .finish(),
    ))
}
