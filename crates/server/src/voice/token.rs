//! voice_token.go: the LiveKit access tokens of voice, screen share and
//! group calls, with the room's E2EE key.
use crate::logx::err_text;

use super::Voice;
use super::livekit::{self, VideoGrant};
use super::repo::{Admission, Instance};
use super::state::{CONNECT_VOICE, SPEAK, STREAM};
use crate::admin::applog::Level;
use crate::goresp::{GoError, Obj, Sentinel};
use crate::servers::perm;
use std::collections::BTreeMap;
use std::sync::Arc;

/// validateVoiceAdmission.
pub fn validate_admission(a: &Admission) -> Result<(), GoError> {
    if a.kind != "voice" {
        return Err(GoError::new(Sentinel::BadRequest, "not a voice channel"));
    }
    if !a.member {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "not a member of this server",
        ));
    }
    if a.timed_out {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "you are timed out on this server",
        ));
    }
    Ok(())
}

/// liveKitInstanceNearQuota.
pub fn near_quota(i: &Instance, used: i64) -> bool {
    used + i.switch_threshold_minutes * 60 >= i.monthly_quota_minutes * 60
}

/// voicePublishSources.
pub fn publish_sources(perms: i64, muted: bool) -> Vec<&'static str> {
    if muted {
        return Vec::new();
    }
    let mut out = Vec::new();
    if perm::has(perms, SPEAK) {
        out.extend([livekit::MICROPHONE, livekit::CAMERA]);
    }
    if perm::has(perms, STREAM) {
        out.extend([livekit::SCREEN_SHARE, livekit::SCREEN_SHARE_AUDIO]);
    }
    out
}

/// crypto.Decrypt of a stored instance credential.
pub fn decrypt(v: &Voice, s: &str) -> Result<String, String> {
    crate::gocrypto::decrypt(s, &v.key).map(|b| String::from_utf8_lossy(&b).into_owned())
}

fn meta(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// liveKitCredentials: the decrypted key and secret, logged on failure.
pub fn credentials(v: &Voice, user: &str, i: &Instance) -> Result<(String, String), GoError> {
    let key = decrypt(v, &i.api_key).map_err(|e| {
        v.app_log.log(
            Level::Error,
            "voice",
            Some(user),
            None,
            "LiveKit API key decryption failed",
            &meta(&[("instance_id", &i.id), ("error", &e)]),
            "",
        );
        GoError::chain(
            Sentinel::Internal,
            format!("failed to decrypt livekit api key: {e}", e = err_text(&e)),
        )
    })?;
    let secret = decrypt(v, &i.api_secret).map_err(|e| {
        v.app_log.log(
            Level::Error,
            "voice",
            Some(user),
            None,
            "LiveKit API secret decryption failed",
            &meta(&[("instance_id", &i.id), ("error", &e)]),
            "",
        );
        GoError::chain(
            Sentinel::Internal,
            format!(
                "failed to decrypt livekit api secret: {e}",
                e = err_text(&e)
            ),
        )
    })?;
    Ok((key, secret))
}

/// Instance credentials without the app log (the screen-share and
/// LiveKit-call paths).
pub fn plain_credentials(v: &Voice, i: &Instance) -> Result<(String, String), String> {
    Ok((decrypt(v, &i.api_key)?, decrypt(v, &i.api_secret)?))
}

pub struct Issue<'a> {
    pub user: &'a str,
    pub username: &'a str,
    pub display: &'a str,
    pub server: &'a str,
    pub channel: &'a str,
    pub url: &'a str,
    pub key: &'a str,
    pub secret: &'a str,
    pub permissions: i64,
}

/// models.VoiceTokenResponse.
fn response(token: &str, url: &str, channel: &str, key: (String, u32, String)) -> String {
    let (passphrase, epoch, context) = key;
    Obj::new()
        .str("token", token)
        .str("url", url)
        .str("channel_id", channel)
        .opt_str(
            "e2ee_passphrase",
            Some(passphrase.as_str()).filter(|p| !p.is_empty()),
        )
        .raw("e2ee_key_index", &(epoch % 256).to_string())
        .raw("e2ee_key_epoch", &epoch.to_string())
        .str("e2ee_key_context", &context)
        .finish()
}

/// issueVoiceToken.
pub fn issue(v: &Voice, i: Issue<'_>) -> Result<String, GoError> {
    let sources = publish_sources(i.permissions, v.current_server_mute(i.user, i.server));
    let room = format!("{}:{}", i.server, i.channel);
    let grant = VideoGrant {
        room_join: true,
        room: room.clone(),
        can_publish: Some(!sources.is_empty()),
        can_subscribe: Some(true),
        can_publish_data: Some(true),
        can_publish_sources: sources,
        ..VideoGrant::default()
    };
    let name = if i.display.is_empty() {
        i.username
    } else {
        i.display
    };
    let token = livekit::access_token(
        i.key,
        i.secret,
        i.user,
        name,
        &grant,
        livekit::VOICE_TOKEN_TTL,
    )
    .map_err(|e| {
        v.app_log.log(
            Level::Error,
            "voice",
            Some(i.user),
            None,
            "LiveKit JWT generation failed",
            &meta(&[("channel_id", i.channel), ("error", &e)]),
            "",
        );
        GoError::chain(
            Sentinel::Internal,
            format!("failed to generate livekit token: {e}", e = err_text(&e)),
        )
    })?;
    Ok(response(&token, i.url, i.channel, v.room_media_key(&room)))
}

/// selectVoiceInstance: near the quota, move the server to the next
/// auto-switch instance.
async fn select_instance(v: &Voice, server: &str, inst: Instance, used: i64) -> Instance {
    if !near_quota(&inst, used) {
        return inst;
    }
    match super::repo::next_auto_switch(&v.pool, &inst.id).await {
        Ok(Some(next)) => {
            match crate::admin::livekit::migrate_one(&v.pool, server, &next.id).await {
                Ok(()) => {
                    crate::logx::Rec::info("voice", "auto-switch LiveKit instance")
                        .str("server_id", server)
                        .str("from_instance", &inst.id)
                        .str("to_instance", &next.id)
                        .raw("used_seconds", used)
                        .raw("quota_seconds", inst.monthly_quota_minutes * 60)
                        .raw("threshold_seconds", inst.switch_threshold_minutes * 60)
                        .log();
                    next
                }
                Err(e) => {
                    crate::logx::Rec::error("voice", "auto-switch migrate failed")
                        .str("server_id", server)
                        .err("err", &e.message())
                        .log();
                    inst
                }
            }
        }
        _ => inst,
    }
}

/// GenerateToken, with pkg.MarkVoiceTime as `mark`.
pub async fn generate_timed(
    v: &Arc<Voice>,
    user: &str,
    username: &str,
    display: &str,
    server: &str,
    channel: &str,
    mark: &mut (dyn FnMut(&str) + Send),
) -> Result<String, GoError> {
    let access = super::repo::token_access(&v.pool, user, channel).await;
    mark("token_lookup");
    let access = access.map_err(|e| GoError::chain(Sentinel::Internal, err_text(&e)))?;
    let Some((admission, instance, used)) = access else {
        return Err(GoError::bare(Sentinel::NotFound));
    };
    if admission.server_id != server || server.is_empty() {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "channel outside requested server",
        ));
    }
    validate_admission(&admission)?;
    let instance = if instance.is_platform_managed && instance.auto_switch_enabled {
        select_instance(v, &admission.server_id, instance, used).await
    } else {
        instance
    };
    let (key, secret) = credentials(v, user, &instance)?;
    if !perm::has(admission.permissions, CONNECT_VOICE) && !v.consume_grant(user, channel) {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "missing voice connect permission",
        ));
    }
    if admission.user_limit > 0 {
        let participants = v.channel_participants(channel);
        let already = participants.iter().any(|p| p.user_id == user);
        if !already && participants.len() as i64 >= admission.user_limit {
            return Err(GoError::new(Sentinel::BadRequest, "voice channel is full"));
        }
    }
    let response = issue(
        v,
        Issue {
            user,
            username,
            display,
            server: &admission.server_id,
            channel,
            url: &instance.url,
            key: &key,
            secret: &secret,
            permissions: admission.permissions,
        },
    )?;
    mark("issue");
    Ok(response)
}

/// GenerateScreenShareToken.
pub async fn screen_share(
    v: &Arc<Voice>,
    user: &str,
    username: &str,
    display: &str,
    channel: &str,
) -> Result<String, GoError> {
    let internal = |e: String| GoError::chain(Sentinel::Internal, e);
    let Some((server, kind, _)) = super::repo::channel(&v.pool, channel)
        .await
        .map_err(|e| internal(format!("failed to get channel: {e}", e = err_text(&e))))?
    else {
        return Err(GoError::bare(Sentinel::NotFound));
    };
    if kind != "voice" {
        return Err(GoError::new(Sentinel::BadRequest, "not a voice channel"));
    }
    if !server.is_empty() {
        let active = super::repo::timed_out(&v.pool, &server, user)
            .await
            .map_err(|e| internal(format!("check timeout: {e}", e = err_text(&e))))?;
        if active {
            return Err(GoError::new(
                Sentinel::Forbidden,
                "you are timed out on this server",
            ));
        }
    }
    if v.user_state(user).is_none_or(|s| s.channel_id != channel) {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "must be in the voice channel to screen share",
        ));
    }
    // currentVoicePermissions: Go returns the resolver's error as it is, so
    // the fence giving up is the bare ErrForbidden (403 "forbidden").
    let perms = super::repo::channel_perms_fresh(&v.pool, user, channel)
        .await
        .map_err(|e| match e {
            crate::permcache::FreshError::Superseded => GoError::bare(Sentinel::Forbidden),
            crate::permcache::FreshError::Read(text) => internal(text),
        })?;
    if !perm::has(perms, STREAM) {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "stream permission required",
        ));
    }
    let instance = match super::repo::instance_by_server(&v.pool, &server).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            return Err(GoError::chain(
                Sentinel::NotFound,
                format!("failed to get livekit instance for server {server}: not found"),
            ));
        }
        Err(e) => {
            return Err(internal(format!(
                "failed to get livekit instance for server {server}: {e}",
                e = err_text(&e)
            )));
        }
    };
    let (key, secret) = plain_credentials(v, &instance).map_err(internal)?;
    let room = format!("{server}:{channel}");
    let grant = VideoGrant {
        room_join: true,
        room: room.clone(),
        can_publish: Some(true),
        can_subscribe: Some(false),
        can_publish_data: Some(false),
        can_publish_sources: vec![livekit::SCREEN_SHARE, livekit::SCREEN_SHARE_AUDIO],
        ..VideoGrant::default()
    };
    let name = if display.is_empty() {
        format!("{username} (Screen)")
    } else {
        format!("{display} (Screen)")
    };
    let token = livekit::access_token(
        &key,
        &secret,
        &format!("{user}_ss"),
        &name,
        &grant,
        livekit::VOICE_TOKEN_TTL,
    )
    .map_err(|e| {
        internal(format!(
            "failed to generate screen share token: {e}",
            e = err_text(&e)
        ))
    })?;
    Ok(response(
        &token,
        &instance.url,
        channel,
        v.room_media_key(&room),
    ))
}

fn hmac_b64(key: &[u8], msg: &str) -> String {
    use base64::Engine;
    use hmac::{Hmac, KeyInit, Mac};
    let mut mac = <Hmac<sha2::Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    mac.update(msg.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
}

/// The token half of groupDMService.GenerateCallToken, after the
/// membership and configuration checks: room groupdm:<call room key>.
pub async fn group_call(v: &Arc<Voice>, group: &str, user: &str) -> Result<String, GoError> {
    let internal = |e: String| GoError::chain(Sentinel::Internal, e);
    let row: Option<(String, i64)> =
        sqlx::query_as("SELECT call_room_key, key_epoch FROM group_dm_channels WHERE id = $1")
            .bind(group)
            .fetch_optional(&v.pool)
            .await
            .map_err(|e| internal(err_text(&e)))?;
    let Some((room_key, epoch)) = row else {
        return Err(GoError::bare(Sentinel::NotFound));
    };
    let names: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT username, display_name FROM users WHERE id = $1")
            .bind(user)
            .fetch_optional(&v.pool)
            .await
            .map_err(|e| internal(err_text(&e)))?;
    let (username, display) = names.unwrap_or_default();
    let name = display.filter(|d| !d.is_empty()).unwrap_or(username);
    let grant = VideoGrant {
        room_join: true,
        room: format!("groupdm:{room_key}"),
        can_publish: Some(true),
        can_subscribe: Some(true),
        can_publish_data: Some(true),
        ..VideoGrant::default()
    };
    let token = livekit::access_token(
        &v.livekit_key,
        &v.livekit_secret,
        user,
        &name,
        &grant,
        livekit::VOICE_TOKEN_TTL,
    )
    .map_err(|e| {
        internal(format!(
            "failed to generate group call token: {e}",
            e = err_text(&e)
        ))
    })?;
    let passphrase = hmac_b64(&v.key, &format!("group-dm-media-v1:{group}:{epoch}"));
    let context = hmac_b64(
        &v.key,
        &format!("group-dm-media-context-v1:{group}:{room_key}"),
    );
    let epoch = epoch as u64;
    Ok(Obj::new()
        .str("token", &token)
        .str("url", &v.livekit_url)
        .str("channel_id", group)
        .str("e2ee_passphrase", &passphrase)
        .raw("e2ee_key_index", &(epoch % 256).to_string())
        .raw("e2ee_key_epoch", &epoch.to_string())
        .str("e2ee_key_context", &context)
        .finish())
}

/// group_call through the started voice service.
pub async fn group_call_for(group: &str, user: &str) -> Result<String, GoError> {
    match super::get() {
        Some(v) => group_call(&v, group, user).await,
        None => Err(GoError::new(
            Sentinel::Internal,
            "group calls are not configured",
        )),
    }
}
