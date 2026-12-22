//! The bot-token half of middleware.AuthMiddleware.Require:
//! services/bot_service.go ValidateBotToken over
//! repository/bot_repository.go BotUserIDByTokenHash.

use crate::gotime;
use sha2::{Digest, Sha256};
use sqlx::PgPool;

/// models.BotTokenPrefix.
pub const BOT_TOKEN_PREFIX: &str = "hb_";

/// models.HashBotToken: hex SHA-256 of the whole token.
pub fn hash_bot_token(token: &str) -> String {
    let sum = Sha256::digest(token.as_bytes());
    let mut out = String::with_capacity(64);
    for b in sum {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// ValidateBotToken: the bot user id of a live token, or None for every
/// failure (no row, a revoked token, a database error), all of which the
/// middleware answers the same way. A found token gets `last_used_at` stamped;
/// that update's error is ignored as in Go.
pub async fn validate_bot_token(pool: &PgPool, token: &str) -> Option<String> {
    if !token.starts_with(BOT_TOKEN_PREFIX) {
        return None;
    }
    let hash = hash_bot_token(token);
    let id: String = sqlx::query_scalar(LIVE_TOKEN_SQL)
        .bind(&hash)
        .fetch_one(pool)
        .await
        .ok()?;
    let _ = sqlx::query(TOUCH_TOKEN_SQL)
        .bind(touch_time())
        .bind(&hash)
        .execute(pool)
        .await;
    Some(id)
}

/// ValidateBotToken on a connection the caller already holds (the upload
/// read path, which resolves its caller in the middle of the access
/// lookups): the same two statements, with the same outcomes.
pub async fn validate_bot_token_on(conn: &mut sqlx::PgConnection, token: &str) -> Option<String> {
    if !token.starts_with(BOT_TOKEN_PREFIX) {
        return None;
    }
    let hash = hash_bot_token(token);
    let id: String = sqlx::query_scalar(LIVE_TOKEN_SQL)
        .bind(&hash)
        .fetch_one(&mut *conn)
        .await
        .ok()?;
    let _ = sqlx::query(TOUCH_TOKEN_SQL)
        .bind(touch_time())
        .bind(&hash)
        .execute(&mut *conn)
        .await;
    Some(id)
}

/// BotUserIDByTokenHash: a token that is not revoked, of a bot that is not
/// deleted, banned or disabled.
const LIVE_TOKEN_SQL: &str = "SELECT t.bot_user_id FROM bot_tokens t JOIN users b ON b.id=t.bot_user_id
		 WHERE t.token_hash=$1 AND t.revoked_at IS NULL AND b.is_bot=1 AND b.deleted_at IS NULL AND b.is_platform_banned=0
		 AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=b.id AND l.disabled_at IS NOT NULL)";
const TOUCH_TOKEN_SQL: &str =
    "UPDATE bot_tokens SET last_used_at = $1::timestamptz WHERE token_hash = $2";

/// time.Now().UTC(), bound to the microsecond as pgx sends it.
fn touch_time() -> String {
    gotime::rfc3339_nano(gotime::now_nanos().div_euclid(1000) as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_hex_sha256_of_the_whole_token() {
        assert_eq!(
            hash_bot_token(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
