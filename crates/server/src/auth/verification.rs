//! services/email_verification.go and repository/sqlite_email_verification.go:
//! the e-mail verification status, the link request up to the e-mail, and
//! the single-use link itself.

use super::{Auth, AuthResult, bare, now_unix};
use crate::goresp::{Obj, Sentinel, json_string};
use sqlx::Connection;

/// The cooldown between two link requests, in seconds.
const REQUEST_COOLDOWN: i64 = 60;

/// models.EmailVerificationStatus without DeliveryAvailable, which the
/// service adds from its configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub email: Option<String>,
    pub generation: i64,
    pub verified: bool,
    pub verified_at: Option<i64>,
    pub retry_after: i64,
}

impl Status {
    /// The struct in its field order: email, generation, verified,
    /// verified_at, delivery_available, retry_after.
    pub fn to_json(&self, delivery_available: bool) -> String {
        Obj::new()
            .raw(
                "email",
                &self.email.as_deref().map_or("null".into(), json_string),
            )
            .raw("generation", &self.generation.to_string())
            .bool("verified", self.verified)
            .raw(
                "verified_at",
                &self.verified_at.map_or("null".into(), |v| v.to_string()),
            )
            .bool("delivery_available", delivery_available)
            .raw("retry_after", &self.retry_after.to_string())
            .finish()
    }
}

/// users.email, email_generation, email_verified_at and the token row's
/// last_requested_at.
type StatusRow = (Option<String>, i64, Option<i64>, Option<i64>);

/// Where a link request stops before anything is written.
#[derive(Debug, PartialEq, Eq)]
pub enum RequestRefusal {
    /// ErrVerificationUnavailable: no e-mail provider.
    Unavailable,
    /// ErrVerificationChanged: the generation moved on.
    Changed,
    /// No address, or already verified: pkg.ErrBadRequest.
    NothingToVerify,
    /// ErrVerificationCooldown.
    Cooldown,
}

impl Auth {
    /// Whether an e-mail provider is configured (the service's sender).
    pub fn email_configured(&self) -> bool {
        self.email_configured
    }

    /// EmailVerificationService.Status: pkg.ErrNotFound without the user.
    pub async fn verification_status(&self, owner: &str) -> AuthResult<Status> {
        let now = now_unix();
        let mut conn = self.pool.acquire().await?;
        let row: Option<StatusRow> = sqlx::query_as(
            "SELECT u.email, u.email_generation, u.email_verified_at, t.last_requested_at \
             FROM users u LEFT JOIN account_email_tokens t ON t.user_id = u.id WHERE u.id = $1",
        )
        .bind(owner)
        .fetch_optional(&mut *conn)
        .await?;
        let Some((email, generation, verified_at, last)) = row else {
            return Err(bare(Sentinel::NotFound));
        };
        let verified = email.is_some() && verified_at.is_some();
        let retry_after = match last {
            Some(last) if last.saturating_add(REQUEST_COOLDOWN) > now => {
                last.saturating_add(REQUEST_COOLDOWN) - now
            }
            _ => 0,
        };
        Ok(Status {
            email,
            generation,
            verified,
            verified_at: if verified { verified_at } else { None },
            retry_after,
        })
    }

    /// EmailVerificationService.Request up to the reservation. Every refusal
    /// Go makes before it writes is made here; past them Go stores a hashed
    /// proof and sends the link, which needs the e-mail provider (not
    /// ported), so `Ok(())` means "would reserve and send".
    pub async fn request_verification(
        &self,
        owner: &str,
        generation: i64,
    ) -> AuthResult<Result<(), RequestRefusal>> {
        if !self.email_configured {
            return Ok(Err(RequestRefusal::Unavailable));
        }
        let status = self.verification_status(owner).await?;
        if status.generation != generation {
            return Ok(Err(RequestRefusal::Changed));
        }
        if status.email.is_none() || status.verified {
            return Ok(Err(RequestRefusal::NothingToVerify));
        }
        if status.retry_after > 0 {
            return Ok(Err(RequestRefusal::Cooldown));
        }
        Ok(Ok(()))
    }

    /// EmailVerificationService.Verify: false for a malformed, unknown,
    /// expired or stale link.
    pub async fn verify_email(&self, token: &str) -> AuthResult<bool> {
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Ok(false);
        }
        let hash = super::repo::hash_refresh_token(token);
        let now = now_unix();
        let mut conn = self.pool.acquire().await?;
        let mut tx = conn.begin().await?;
        let row: Option<(String, String, i64)> = sqlx::query_as(
            "SELECT user_id, email, generation FROM account_email_tokens \
             WHERE token_hash = $1 AND expires_at > $2",
        )
        .bind(&hash)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        let Some((owner, address, generation)) = row else {
            return Ok(false);
        };
        let updated = sqlx::query(
            "UPDATE users SET email_verified_at = $1 WHERE id = $2 AND email = $3 \
             AND email_generation = $4 AND email_verified_at IS NULL",
        )
        .bind(now)
        .bind(&owner)
        .bind(&address)
        .bind(generation)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if updated != 1 {
            // database.WithTx commits a nil-error callback: nothing changed.
            tx.commit().await?;
            return Ok(false);
        }
        sqlx::query("DELETE FROM account_email_tokens WHERE token_hash = $1")
            .bind(&hash)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_marshals_like_go() {
        let s = Status {
            email: Some("a<b>@x.io".into()),
            generation: 2,
            verified: true,
            verified_at: Some(1_700_000_000),
            retry_after: 0,
        };
        assert_eq!(
            s.to_json(false),
            r#"{"email":"a\u003cb\u003e@x.io","generation":2,"verified":true,"verified_at":1700000000,"delivery_available":false,"retry_after":0}"#
        );
        let s = Status {
            email: None,
            generation: 0,
            verified: false,
            verified_at: None,
            retry_after: 42,
        };
        assert_eq!(
            s.to_json(true),
            r#"{"email":null,"generation":0,"verified":false,"verified_at":null,"delivery_available":true,"retry_after":42}"#
        );
    }
}
