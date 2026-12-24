//! channelService's writes (services/channel_service.go) over
//! repository/sqlite_channel.go, with the audit events, the inbox and upload
//! cleanup after a delete, and the voice-state seam.

use super::positions::PositionUpdate;
use super::repo::{self, Channel};
use super::{Servers, ServersResult, internal};
use crate::audit;
use crate::auth::validate::contains_steering_chars;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::redact::redact_secrets;
use crate::social::go_quote;
use sqlx::PgConnection;

fn bad_request(text: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, redact_secrets(text))
}

fn trim(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

fn validate_name(name: &str) -> Result<String, GoError> {
    let name = trim(name);
    if !(1..=50).contains(&name.chars().count()) {
        return Err(bad_request(
            "channel name must be between 1 and 50 characters",
        ));
    }
    if contains_steering_chars(&name) {
        return Err(bad_request(
            "channel name contains disallowed control or formatting characters",
        ));
    }
    Ok(name)
}

fn validate_topic(topic: &str) -> Result<String, GoError> {
    let topic = trim(topic);
    if topic.chars().count() > 1024 {
        return Err(bad_request("channel topic must be at most 1024 characters"));
    }
    Ok(topic)
}

/// models.CreateChannelRequest after Validate.
pub struct CreateChannel {
    pub name: String,
    pub kind: String,
    pub category_id: String,
    pub topic: String,
}

impl CreateChannel {
    fn validate(mut self) -> Result<CreateChannel, GoError> {
        self.name = validate_name(&self.name)?;
        if !matches!(self.kind.as_str(), "text" | "voice" | "audit") {
            return Err(bad_request(
                "channel type must be 'text', 'voice', or 'audit'",
            ));
        }
        self.topic = validate_topic(&self.topic)?;
        Ok(self)
    }
}

/// models.UpdateChannelRequest: None leaves a field as it is.
#[derive(Default)]
pub struct UpdateChannel {
    pub name: Option<String>,
    pub topic: Option<String>,
    pub category_id: Option<String>,
    pub bitrate: Option<i64>,
    pub user_limit: Option<i64>,
}

impl UpdateChannel {
    fn validate(mut self) -> Result<UpdateChannel, GoError> {
        self.name = self.name.as_deref().map(validate_name).transpose()?;
        self.topic = self.topic.as_deref().map(validate_topic).transpose()?;
        if self.bitrate.is_some_and(|b| !(8000..=384_000).contains(&b)) {
            return Err(bad_request("bitrate must be between 8000 and 384000 bps"));
        }
        if self.user_limit.is_some_and(|u| !(0..=99).contains(&u)) {
            return Err(bad_request("user_limit must be between 0 and 99"));
        }
        Ok(self)
    }
}

/// ReorderChannelsRequest.Validate.
fn validate_reorder(items: &[PositionUpdate]) -> Result<(), GoError> {
    if items.is_empty() {
        return Err(bad_request("items cannot be empty"));
    }
    let mut seen = std::collections::HashSet::new();
    for item in items {
        if item.id.is_empty() {
            return Err(bad_request("item id cannot be empty"));
        }
        if item.position < 0 {
            return Err(bad_request("position cannot be negative"));
        }
        if !seen.insert(item.id.as_str()) {
            return Err(bad_request(&format!("duplicate channel id: {}", item.id)));
        }
    }
    Ok(())
}

/// A category a channel is placed in: any read error is a 400, another
/// server's category a 404.
async fn check_category(conn: &mut PgConnection, server_id: &str, id: &str) -> ServersResult<()> {
    match repo::category_by_id(conn, id).await {
        Ok(Some(c)) if c.server_id == server_id => Ok(()),
        Ok(Some(_)) => Err(GoError::new(Sentinel::NotFound, "category not found")),
        _ => Err(GoError::new(Sentinel::BadRequest, "category not found")),
    }
}

/// channelRepo.GetByID then the ServerID check.
async fn own_channel(conn: &mut PgConnection, server_id: &str, id: &str) -> ServersResult<Channel> {
    let channel = repo::channel_by_id(conn, id)
        .await
        .map_err(internal)?
        .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
    if channel.server_id != server_id {
        return Err(GoError::new(Sentinel::NotFound, "channel not found"));
    }
    Ok(channel)
}

impl Servers {
    pub(super) fn audit_event(
        &self,
        component: &'static str,
        server_id: &str,
        actor: &str,
        event_type: &'static str,
        metadata: String,
    ) {
        self.audit.emit(
            component,
            audit::Entry {
                server_id: server_id.to_string(),
                actor_user_id: Some(actor.to_string()),
                event_type,
                metadata,
                ..Default::default()
            },
        );
    }

    /// channelService.Create.
    pub async fn create_channel(
        &self,
        server_id: &str,
        actor: &str,
        req: CreateChannel,
    ) -> ServersResult<String> {
        let req = req.validate()?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        if req.kind == "audit" {
            // A list error skips the one-per-server check, as in Go.
            if let Ok(existing) = repo::channels_by_server(&mut conn, server_id).await
                && existing.iter().any(|c| c.kind == "audit")
            {
                return Err(bad_request("this server already has an audit channel"));
            }
        }
        if !req.category_id.is_empty() {
            check_category(&mut conn, server_id, &req.category_id).await?;
        }
        let max = repo::channel_max_position(&mut conn, &req.category_id)
            .await
            .map_err(|e| crate::goresp::internal("failed to get max position", e))?;
        let mut channel = Channel {
            id: crate::auth::repo::random_hex(8),
            server_id: server_id.to_string(),
            name: req.name,
            bitrate: if req.kind == "voice" { 384_000 } else { 0 },
            kind: req.kind,
            category_id: (!req.category_id.is_empty()).then_some(req.category_id),
            topic: (!req.topic.is_empty()).then_some(req.topic),
            position: max.wrapping_add(1),
            user_limit: 0,
            created_at: None,
            parent_channel_id: None,
            starter_message_id: None,
            archived_at: None,
        };
        repo::create_channel(&mut conn, &mut channel)
            .await
            .map_err(|e| crate::goresp::internal("failed to create channel", e))?;
        self.hub
            .to_server(server_id, "channel_create", || "null".to_string());
        self.audit_event(
            "service.channel",
            server_id,
            actor,
            "channel_create",
            format!(
                "{{\"channel_name\":{},\"channel_type\":{}}}",
                go_quote(&channel.name),
                go_quote(&channel.kind)
            ),
        );
        Ok(channel.to_json(None))
    }

    /// channelService.Update.
    pub async fn update_channel(
        &self,
        server_id: &str,
        actor: &str,
        id: &str,
        req: UpdateChannel,
    ) -> ServersResult<String> {
        let req = req.validate()?;
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let mut channel = own_channel(&mut conn, server_id, id).await?;
        if channel.kind == "audit" && req.name.as_ref().is_some_and(|n| *n != channel.name) {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "audit channel cannot be renamed",
            ));
        }
        let old_name = channel.name.clone();
        if let Some(name) = req.name {
            channel.name = name;
        }
        if req.topic.is_some() {
            channel.topic = req.topic;
        }
        if let Some(cat) = req.category_id {
            if cat.is_empty() {
                channel.category_id = None;
            } else {
                check_category(&mut conn, server_id, &cat).await?;
                channel.category_id = Some(cat);
            }
        }
        // Voice-only fields change the answer but are not written: the
        // repository's UPDATE sets name, topic and category only.
        if channel.kind == "voice" {
            if let Some(b) = req.bitrate {
                channel.bitrate = b;
            }
            if let Some(u) = req.user_limit {
                channel.user_limit = u;
            }
        }
        if !repo::update_channel(&mut conn, &channel)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let json = channel.to_json(None);
        self.hub
            .channel_to_viewers(server_id, &channel.id, "channel_update", || json.clone());
        if old_name != channel.name {
            self.audit_event(
                "service.channel",
                server_id,
                actor,
                "channel_rename",
                format!(
                    "{{\"old_name\":{},\"new_name\":{}}}",
                    go_quote(&old_name),
                    go_quote(&channel.name)
                ),
            );
        }
        Ok(json)
    }

    /// channelService.Delete.
    pub async fn delete_channel(
        &self,
        server_id: &str,
        actor: &str,
        id: &str,
    ) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let existing = own_channel(&mut conn, server_id, id).await?;
        if existing.kind == "audit" {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "audit channel cannot be deleted",
            ));
        }
        let file_urls = repo::channel_file_urls(&mut conn, id)
            .await
            .unwrap_or_else(|e| {
                crate::logx::Rec::error(
                    "service.channel",
                    "failed to fetch file urls before channel delete",
                )
                .str("channel_id", id)
                .err(
                    "err",
                    &format!(
                        "failed to get file urls by channel id: {}",
                        crate::logx::err_text(&e)
                    ),
                )
                .log();
                Vec::new()
            });
        if !repo::delete_channel(&mut conn, id)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        if existing.kind == "voice" {
            self.hub.voice_channel_deleted(server_id, id);
        }
        if let Err(e) = repo::delete_channel_notifications(&mut conn, id).await {
            crate::logx::Rec::error(
                "service.channel",
                "failed to delete notifications for channel",
            )
            .str("channel_id", id)
            .err("err", &crate::logx::err_text(&e))
            .log();
        }
        crate::uploads::remove_files_by_url(&self.upload_dir, &file_urls).await;
        self.hub.to_server(server_id, "channel_delete", || {
            Obj::new().str("id", id).finish()
        });
        self.audit_event(
            "service.channel",
            server_id,
            actor,
            "channel_delete",
            format!("{{\"channel_name\":{}}}", go_quote(&existing.name)),
        );
        Ok(())
    }

    /// channelService.ReorderChannels.
    pub async fn reorder_channels(
        &self,
        server_id: &str,
        items: &[PositionUpdate],
        user_id: &str,
    ) -> ServersResult<String> {
        validate_reorder(items)?;
        {
            let mut conn = self.pool.acquire().await.map_err(internal)?;
            for item in items {
                own_channel(&mut conn, server_id, &item.id).await?;
                if let Some(cat) = item.category_id.as_deref().filter(|c| !c.is_empty()) {
                    check_category(&mut conn, server_id, cat).await?;
                }
            }
            if let Some(missing) = repo::channel_positions(&mut conn, items)
                .await
                .map_err(|e| crate::goresp::internal("failed to update channel positions", e))?
            {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    format!("failed to update channel positions: not found: channel {missing}"),
                ));
            }
        }
        self.hub
            .to_server(server_id, "channel_reorder", || "null".to_string());
        self.channels_grouped(server_id, user_id)
            .await
            .map_err(|e| {
                GoError::chain(
                    e.sentinel,
                    format!("failed to reload channels after reorder: {}", e.message()),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: &str, position: i64) -> PositionUpdate {
        PositionUpdate {
            id: id.to_string(),
            position,
            category_id: None,
        }
    }

    #[test]
    fn reorder_requests_validate_like_go() {
        let msg = |items: &[PositionUpdate]| validate_reorder(items).unwrap_err().message();
        assert_eq!(msg(&[]), "bad request: items cannot be empty");
        assert_eq!(msg(&[item("", 0)]), "bad request: item id cannot be empty");
        assert_eq!(
            msg(&[item("a", -1)]),
            "bad request: position cannot be negative"
        );
        assert_eq!(
            msg(&[item("token=x", 0), item("token=x", 1)]),
            "bad request: duplicate channel id: token=***"
        );
        assert!(validate_reorder(&[item("a", 0), item("b", 0)]).is_ok());
    }
}
