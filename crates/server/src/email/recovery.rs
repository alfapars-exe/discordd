//! The two auth flows that send directly through the provider:
//! authService.ForgotPassword past its configuration check, and
//! EmailVerificationService.Request past its refusals (the reservation of
//! the hashed proof, then the link).
use crate::logx::err_text;

use super::Email;
use sha2::{Digest, Sha256};

fn sha_hex(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn token() -> String {
    let mut raw = [0u8; 32];
    getrandom::fill(&mut raw).expect("operating system randomness");
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// resetCooldown and resetTokenExpiry.
const RESET_COOLDOWN_SECS: f64 = 90.0;
const RESET_EXPIRY_NANOS: i128 = 20 * 60 * 1_000_000_000;

impl Email {
    /// ForgotPassword once the provider is known to be configured. Every
    /// failure is account-specific and the handler answers 200 regardless,
    /// so the result only feeds the log.
    pub async fn forgot_password(&self, identifier: &str) -> Result<(), String> {
        let Some(sender) = self.sender.clone() else {
            return Err("password recovery unavailable".into());
        };
        let identifier = identifier.trim();
        let mut conn = self.pool.acquire().await.map_err(|e| err_text(&e))?;
        let by_email: Option<(String, Option<String>)> =
            sqlx::query_as("SELECT id, email FROM users WHERE email = $1")
                .bind(identifier)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|e| format!("failed to look up user: {e}", e = err_text(&e)))?;
        let user = match by_email {
            Some(u) => Some(u),
            None => crate::auth::repo::user_by_username(&mut conn, identifier)
                .await
                .map_err(|e| format!("failed to look up user: {e}", e = err_text(&e)))?
                .map(|u| (u.id, u.email)),
        };
        let Some((user_id, Some(address))) = user else {
            return Ok(());
        };
        let address = address.trim().to_string();
        if address.is_empty() {
            return Ok(());
        }
        // passwordResetCooldown: the newest token's age.
        let age: Option<f64> = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM (CURRENT_TIMESTAMP - created_at))::float8 FROM password_reset_tokens WHERE user_id = $1 ORDER BY created_at DESC LIMIT 1",
        )
        .bind(&user_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| format!("failed to check password reset cooldown: {e}", e = err_text(&e)))?
        .flatten();
        if let Some(age) = age
            && RESET_COOLDOWN_SECS - age > 0.0
        {
            return Ok(());
        }
        if let Err(e) = sqlx::query("DELETE FROM password_reset_tokens WHERE user_id = $1")
            .bind(&user_id)
            .execute(&mut *conn)
            .await
        {
            eprintln!("WARN auth failed to delete old reset tokens user_id={user_id} err={e}");
            crate::logx::Rec::warn("auth", "failed to delete old reset tokens")
                .str("user_id", &user_id)
                .err("err", &crate::logx::err_text(&e))
                .forward();
        }
        if let Err(e) =
            sqlx::query("DELETE FROM password_reset_tokens WHERE expires_at < CURRENT_TIMESTAMP")
                .execute(&mut *conn)
                .await
        {
            eprintln!("WARN auth failed to delete expired reset tokens err={e}");
            crate::logx::Rec::warn("auth", "failed to delete expired reset tokens")
                .err("err", &crate::logx::err_text(&e))
                .forward();
        }
        let plain = token();
        let expires = super::delivery::email_time(crate::gotime::now_nanos() + RESET_EXPIRY_NANOS);
        sqlx::query(
            "INSERT INTO password_reset_tokens (user_id, token_hash, expires_at) VALUES ($1, $2, $3::timestamptz)",
        )
        .bind(&user_id)
        .bind(sha_hex(&plain))
        .bind(expires)
        .execute(&mut *conn)
        .await
        .map_err(|e| format!("failed to store reset token: {e}", e = err_text(&e)))?;
        drop(conn);
        sender
            .send_password_reset(&address, &plain)
            .await
            .map_err(|e| format!("failed to send reset email: {e:?}"))?;
        eprintln!("INFO auth password reset email sent user_id={user_id}");
        Ok(())
    }

    /// EmailVerificationService.Request after every refusal: reserve the
    /// hashed proof for 20 minutes, then send the link.
    pub async fn send_verification(
        &self,
        owner: &str,
        generation: i64,
        address: &str,
    ) -> Result<(), VerificationSend> {
        let Some(sender) = self.sender.clone() else {
            return Err(VerificationSend::Delivery);
        };
        let plain = token();
        let now = (crate::gotime::now_nanos() / 1_000_000_000) as i64;
        let reserved = sqlx::query(
            "INSERT INTO account_email_tokens(user_id,email,generation,token_hash,expires_at,last_requested_at) \
             SELECT id,email,email_generation,$1,$2,$3 FROM users WHERE id=$4 AND email IS NOT NULL AND email<>'' AND email_generation=$5 AND email_verified_at IS NULL AND is_platform_banned=0 AND is_bot=0 AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=users.id AND disabled_at IS NOT NULL) \
             ON CONFLICT(user_id) DO UPDATE SET email=excluded.email,generation=excluded.generation,token_hash=excluded.token_hash,expires_at=excluded.expires_at,last_requested_at=excluded.last_requested_at WHERE account_email_tokens.last_requested_at<=$6",
        )
        .bind(sha_hex(&plain))
        .bind(now + 1200)
        .bind(now)
        .bind(owner)
        .bind(generation)
        .bind(now - 60)
        .execute(&self.pool)
        .await
        .map_err(|e| VerificationSend::Internal(err_text(&e)))?
        .rows_affected();
        if reserved != 1 {
            return Err(VerificationSend::Changed);
        }
        sender
            .send_verification(address, &plain)
            .await
            .map_err(|_| VerificationSend::Delivery)
    }
}

#[derive(Debug)]
pub enum VerificationSend {
    /// ErrVerificationChanged.
    Changed,
    /// ErrVerificationDelivery.
    Delivery,
    Internal(String),
}
