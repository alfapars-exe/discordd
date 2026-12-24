//! serverMuteService and channelMuteService: a user's own notification
//! mutes ("1h", "8h", "7d" or "forever"), with Go's behaviour kept: an
//! unknown duration is a plain error (500), and a channel mute is not
//! checked against the server beyond the foreign keys.
use crate::logx::err_text;

use super::moderation::{now_unix, sql_seconds};
use super::{Servers, ServersResult, internal};
use crate::goresp::{GoError, Sentinel};
use crate::social::go_quote;

fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

/// validDurations and ParseMutedUntil: Some(None) is "forever"; the bound
/// value is time.Now().UTC().Add(d) formatted to whole seconds.
fn muted_until(duration: &str) -> Option<Option<String>> {
    let secs = match duration {
        "1h" => 3600,
        "8h" => 8 * 3600,
        "7d" => 7 * 24 * 3600,
        "forever" => return Some(None),
        _ => return None,
    };
    Some(Some(sql_seconds(now_unix().0 + secs)))
}

fn ids_json(ids: Vec<String>) -> String {
    let items: Vec<String> = ids.iter().map(|s| go_quote(s)).collect();
    format!("[{}]", items.join(","))
}

impl Servers {
    /// serverMuteService.MuteServer.
    pub async fn mute_server(&self, user: &str, server: &str, duration: &str) -> ServersResult<()> {
        let Some(until) = muted_until(duration) else {
            return Err(fail(format!("invalid duration: {duration}")));
        };
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        sqlx::query(
            "INSERT INTO server_mutes (user_id, server_id, muted_until) VALUES ($1, $2, CAST($3 AS TIMESTAMPTZ)) \
             ON CONFLICT(user_id, server_id) DO UPDATE SET muted_until = excluded.muted_until, \
             created_at = CURRENT_TIMESTAMP",
        )
        .bind(user)
        .bind(server)
        .bind(until)
        .execute(&mut *conn)
        .await
        .map_err(|e| fail(format!("failed to upsert server mute: {e}", e = err_text(&e))))?;
        Ok(())
    }

    /// serverMuteService.UnmuteServer: no row is fine.
    pub async fn unmute_server(&self, user: &str, server: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        sqlx::query("DELETE FROM server_mutes WHERE user_id = $1 AND server_id = $2")
            .bind(user)
            .bind(server)
            .execute(&mut *conn)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to delete server mute: {e}",
                    e = err_text(&e)
                ))
            })?;
        Ok(())
    }

    /// serverMuteService.GetMutedServerIDs: `[]` when none.
    pub async fn muted_servers(&self, user: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT server_id FROM server_mutes WHERE user_id = $1 \
             AND (muted_until IS NULL OR muted_until > CURRENT_TIMESTAMP)",
        )
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            fail(format!(
                "failed to get muted server ids: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(ids_json(ids))
    }

    /// channelMuteService.MuteChannel.
    pub async fn mute_channel(
        &self,
        user: &str,
        channel: &str,
        server: &str,
        duration: &str,
    ) -> ServersResult<()> {
        let Some(until) = muted_until(duration) else {
            return Err(fail(format!("invalid duration: {duration}")));
        };
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        sqlx::query(
            "INSERT INTO channel_mutes (user_id, channel_id, server_id, muted_until) \
             VALUES ($1, $2, $3, CAST($4 AS TIMESTAMPTZ)) ON CONFLICT(user_id, channel_id) \
             DO UPDATE SET muted_until = excluded.muted_until, created_at = CURRENT_TIMESTAMP",
        )
        .bind(user)
        .bind(channel)
        .bind(server)
        .bind(until)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            fail(format!(
                "failed to upsert channel mute: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(())
    }

    /// channelMuteService.UnmuteChannel: by user and channel, no row is fine.
    pub async fn unmute_channel(&self, user: &str, channel: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        sqlx::query("DELETE FROM channel_mutes WHERE user_id = $1 AND channel_id = $2")
            .bind(user)
            .bind(channel)
            .execute(&mut *conn)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to delete channel mute: {e}",
                    e = err_text(&e)
                ))
            })?;
        Ok(())
    }

    /// channelMuteService.GetMutedChannelIDs: `[]` when none.
    pub async fn muted_channels(&self, user: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let ids: Vec<String> = sqlx::query_scalar(
            "SELECT channel_id FROM channel_mutes WHERE user_id = $1 \
             AND (muted_until IS NULL OR muted_until > CURRENT_TIMESTAMP)",
        )
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            fail(format!(
                "failed to get muted channel ids: {e}",
                e = err_text(&e)
            ))
        })?;
        Ok(ids_json(ids))
    }
}
