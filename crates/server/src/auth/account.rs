//! Account security actions: the session list and revocation of
//! services/auth_sessions.go, services/auth_password.go, and the MFA setup,
//! recovery-code and disable paths of services/mfa_service.go.

use super::anonymize::AnonymizeError;
use super::repo::{self, MfaRecord, PasswordProof, UpdateEmailError};
use super::{
    AuthError, AuthResult, BCRYPT_COST, bare, bcrypt_verify, go, mfa_account_key, now_unix,
    recovery_hash,
};
use crate::goresp::{Obj, Sentinel, json_string};
use crate::hub::{Frame, publish};
use repo::AuthSession;

/// The reset-token lifetime in auth_password.go is not needed here: the
/// token rows are written by ForgotPassword, which needs the e-mail sender.
const MFA_SETUP_TTL: i64 = 10 * 60;

/// afterBoundSessionRevocation (auth_sessions.go:364), run once the durable
/// revocation committed: the cached identity, the sockets, then the voice
/// session.
///
/// Go's `voiceKit.DisconnectUser` returns with the voice state removed and
/// its leave handed to the voice fan-out (voice_state.go:936, leaveChannel).
/// `publish::disconnect_user` closes the sockets but only starts the voice
/// part in a task of its own, so the same call is awaited here. Whichever
/// of the two takes the voice lock first removes the state and queues the
/// leave under it; the other waits for that lock and finds nothing. When
/// this returns the session is gone, as in Go: a caller's next broadcast or
/// publication, and the next read of the voice states, come after it.
pub(crate) async fn after_bound_session_revocation(user_id: &str) {
    revoke_bound_sessions(crate::voice::get(), user_id).await;
}

/// The body of `after_bound_session_revocation`, with the voice service
/// given (the tests give their own).
async fn revoke_bound_sessions(voice: Option<std::sync::Arc<crate::voice::Voice>>, user_id: &str) {
    crate::permcache::invalidate_user(user_id);
    publish::disconnect_user(user_id);
    if let Some(voice) = voice {
        voice.disconnect_user(user_id).await;
    }
}

/// models.AuthSession as the session list sends it.
pub struct ListedSession {
    pub session: AuthSession,
    pub current: bool,
}

impl ListedSession {
    fn to_json(&self) -> String {
        let s = &self.session;
        Obj::new()
            .str("id", &s.id)
            .str("client_type", &s.client_type)
            .str("user_agent", &s.user_agent)
            .raw("created_at", &s.created_at.to_string())
            .raw("last_active_at", &s.last_active_at.to_string())
            .raw("expires_at", &s.expires_at.to_string())
            .bool("current", self.current)
            .finish()
    }
}

pub fn sessions_json(list: &[ListedSession], current: &str) -> String {
    let items: Vec<String> = list.iter().map(ListedSession::to_json).collect();
    Obj::new()
        .str("current_session_id", current)
        .raw("sessions", &format!("[{}]", items.join(",")))
        .finish()
}

/// models.MFASetup.
pub struct MfaSetup {
    pub setup_id: String,
    pub secret: String,
    pub uri: String,
    pub expires_at: i64,
}

impl MfaSetup {
    pub fn to_json(&self) -> String {
        Obj::new()
            .str("setup_id", &self.setup_id)
            .str("secret", &self.secret)
            .str("uri", &self.uri)
            .raw("expires_at", &self.expires_at.to_string())
            .finish()
    }
}

pub fn recovery_codes_json(codes: &[String]) -> String {
    let items: Vec<String> = codes.iter().map(|c| json_string(c)).collect();
    format!("{{\"recovery_codes\":[{}]}}", items.join(","))
}

/// base32.StdEncoding.WithPadding(NoPadding).
fn base32_nopad(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buffer, mut bits) = (0u32, 0u32);
    for &b in data {
        buffer = (buffer << 8) | u32::from(b);
        bits += 8;
        while bits >= 5 {
            out.push(ALPHABET[((buffer >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

/// newRecoveryCodes: ten codes of 16 random bytes as 8-8-8-8 hex.
fn new_recovery_codes(user_id: &str) -> (Vec<String>, Vec<String>) {
    let codes: Vec<String> = (0..10)
        .map(|_| {
            let h = repo::random_hex(16);
            format!("{}-{}-{}-{}", &h[..8], &h[8..16], &h[16..24], &h[24..])
        })
        .collect();
    let hashes = codes.iter().map(|c| recovery_hash(user_id, c)).collect();
    (codes, hashes)
}

async fn bcrypt_hash(password: &str) -> AuthResult<String> {
    let password = password.to_string();
    tokio::task::spawn_blocking(move || crate::bcrypt::hash(password.as_bytes(), BCRYPT_COST))
        .await
        .map_err(|e| e.to_string())
        .and_then(|hash| hash.map_err(|e| e.to_string()))
        .map_err(|e| {
            AuthError::Go(crate::goresp::GoError::chain(
                Sentinel::Internal,
                format!("failed to hash new password: {e}"),
            ))
        })
}

impl super::Auth {
    // ------------------------------------------------------------ sessions

    /// ListSessions with reportCurrentSessionActivity.
    pub async fn list_sessions(
        &self,
        user_id: &str,
        current: &str,
    ) -> AuthResult<Vec<ListedSession>> {
        if current.is_empty() {
            return Err(go(Sentinel::Unauthorized, "session upgrade required"));
        }
        let mut conn = self.pool.acquire().await?;
        let now = now_unix();
        let Some(active) = repo::active_auth_session(&mut conn, user_id, current, now).await?
        else {
            return Err(go(Sentinel::Unauthorized, "session revoked or expired"));
        };
        let mut list: Vec<ListedSession> = repo::list_active(&mut conn, user_id, now_unix())
            .await?
            .into_iter()
            .map(|session| {
                let current = session.id == current;
                ListedSession { session, current }
            })
            .collect();
        if let Some(i) = list.iter().position(|l| {
            l.session.id == active.id && l.session.last_active_at < active.last_active_at
        }) {
            list[i].session.last_active_at = active.last_active_at;
            let mut j = i;
            while j > 0 {
                let (prev, cur) = (&list[j - 1].session, &list[j].session);
                if prev.last_active_at > cur.last_active_at
                    || (prev.last_active_at == cur.last_active_at && prev.id < cur.id)
                {
                    break;
                }
                list.swap(j - 1, j);
                j -= 1;
            }
        }
        Ok(list)
    }

    /// RevokeSession.
    pub async fn revoke_session(
        &self,
        user_id: &str,
        current: &str,
        target: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<()> {
        self.verify_session_action(user_id, current, password, code)
            .await?;
        let mut conn = self.pool.acquire().await?;
        if !repo::revoke_auth_session_as(&mut conn, user_id, target, now_unix(), current).await? {
            return Err(bare(Sentinel::NotFound));
        }
        publish::disconnect_session(user_id, target);
        Ok(())
    }

    /// RevokeOtherSessions: the number of sessions ended.
    pub async fn revoke_other_sessions(
        &self,
        user_id: &str,
        current: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<usize> {
        self.verify_session_action(user_id, current, password, code)
            .await?;
        match repo::revoke_others(&self.pool, user_id, current, now_unix()).await? {
            Some(ids) => {
                for id in &ids {
                    publish::disconnect_session(user_id, id);
                }
                Ok(ids.len())
            }
            None => Err(bare(Sentinel::Unauthorized)),
        }
    }

    // ------------------------------------------------------------ password and e-mail

    /// ChangePassword.
    pub async fn change_password(
        &self,
        user_id: &str,
        current_password: &str,
        new_password: &str,
    ) -> AuthResult<()> {
        self.mfa_attempt(user_id).await?;
        super::validate::validate_new_password(new_password)
            .map_err(|m| go(Sentinel::BadRequest, m))?;
        if current_password.is_empty() {
            return Err(go(Sentinel::BadRequest, "current password is required"));
        }
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if !bcrypt_verify(user.password_hash.clone(), current_password.to_string()).await {
            super::auth_warn(
                user_id,
                "password change attempted with wrong current password",
                &[],
            );
            return Err(go(Sentinel::Unauthorized, "current password is incorrect"));
        }
        let new_hash = bcrypt_hash(new_password).await?;
        let proof = PasswordProof::Expected(&user.password_hash);
        if !repo::update_password_and_revoke(&self.pool, user_id, proof, &new_hash, now_unix())
            .await?
        {
            return Err(bare(Sentinel::Unauthorized));
        }
        after_bound_session_revocation(user_id).await;
        Ok(())
    }

    /// ChangeEmail.
    pub async fn change_email(
        &self,
        user_id: &str,
        password: &str,
        new_email: &str,
    ) -> AuthResult<()> {
        self.mfa_attempt(user_id).await?;
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if !bcrypt_verify(user.password_hash, password.to_string()).await {
            return Err(go(Sentinel::Unauthorized, "password is incorrect"));
        }
        let new_email = new_email.trim();
        if new_email.is_empty() {
            return Err(go(Sentinel::BadRequest, "email cannot be removed"));
        }
        if !super::validate::email_matches(new_email) {
            return Err(go(Sentinel::BadRequest, "invalid email format"));
        }
        if user.email.as_deref() == Some(new_email) {
            return Err(go(
                Sentinel::BadRequest,
                "new email is the same as current email",
            ));
        }
        let mut conn = self.pool.acquire().await?;
        match repo::update_email(&mut conn, user_id, new_email).await {
            Ok(()) => Ok(()),
            Err(UpdateEmailError::Taken) => {
                Err(go(Sentinel::AlreadyExists, "email already in use"))
            }
            Err(UpdateEmailError::NotFound) => Err(bare(Sentinel::NotFound)),
            Err(UpdateEmailError::Db(e)) => Err(e.into()),
        }
    }

    /// ForgotPassword up to the e-mail: without RESEND_API_KEY, RESEND_FROM
    /// and APP_URL Go refuses with ErrPasswordRecoveryUnavailable.
    pub fn forgot_password(&self) -> AuthResult<()> {
        if !self.email_configured {
            return Err(go(
                Sentinel::BadRequest,
                "password reset is not configured on this server",
            ));
        }
        Err(AuthError::NotPorted("password reset e-mail"))
    }

    /// ResetPassword.
    pub async fn reset_password(&self, token: &str, new_password: &str) -> AuthResult<()> {
        super::validate::validate_new_password(new_password)
            .map_err(|m| go(Sentinel::BadRequest, m))?;
        let token_hash = repo::hash_refresh_token(token);
        let mut conn = self.pool.acquire().await?;
        let Some(reset) = repo::reset_token_by_hash(&mut conn, &token_hash).await? else {
            return Err(go(Sentinel::BadRequest, "invalid or expired reset token"));
        };
        let now_micros = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_micros() as i64)
            .unwrap_or(0);
        if now_micros > reset.expires_at {
            if let Err(e) = repo::delete_reset_token(&mut conn, &reset.id).await {
                crate::logx::Rec::warn("auth", "failed to delete expired reset token")
                    .str("token_id", &reset.id)
                    .err("err", &crate::logx::err_text(&e))
                    .log();
            }
            return Err(go(Sentinel::BadRequest, "reset token has expired"));
        }
        drop(conn);
        let new_hash = bcrypt_hash(new_password).await?;
        let proof = PasswordProof::Reset(&token_hash);
        if !repo::update_password_and_revoke(
            &self.pool,
            &reset.user_id,
            proof,
            &new_hash,
            now_unix(),
        )
        .await?
        {
            return Err(bare(Sentinel::Unauthorized));
        }
        after_bound_session_revocation(&reset.user_id).await;
        crate::logx::Rec::info("auth", "password reset completed")
            .str("user_id", &reset.user_id)
            .log();
        Ok(())
    }

    // ------------------------------------------------------------ account lifecycle

    /// AccountStatusHandler's repository read; None body is pkg.ErrNotFound.
    pub async fn account_status(&self, user_id: &str, offset: i64) -> AuthResult<String> {
        let mut conn = self.pool.acquire().await?;
        repo::account_status(&mut conn, user_id, offset)
            .await?
            .ok_or_else(|| bare(Sentinel::NotFound))
    }

    /// AccountDeletionStatusHandler's repository read.
    pub async fn deletion_status(&self, user_id: &str, offset: i64) -> AuthResult<String> {
        let mut conn = self.pool.acquire().await?;
        repo::deletion_status(&mut conn, user_id, offset)
            .await?
            .ok_or_else(|| bare(Sentinel::NotFound))
    }

    /// DisableAccount.
    pub async fn disable_account(
        &self,
        user_id: &str,
        current: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<()> {
        self.verify_session_action(user_id, current, password, code)
            .await?;
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if !bcrypt_verify(user.password_hash.clone(), password.to_string()).await {
            return Err(bare(Sentinel::Unauthorized));
        }
        if !repo::disable_account(
            &self.pool,
            user_id,
            current,
            &user.password_hash,
            now_unix(),
        )
        .await?
        {
            return Err(bare(Sentinel::Unauthorized));
        }
        after_bound_session_revocation(user_id).await;
        Ok(())
    }

    /// DeleteAccount: the identity is retired, shared history is kept.
    pub async fn delete_account(
        &self,
        user_id: &str,
        current: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        let security = repo::mfa_record(&mut conn, user_id).await?;
        drop(conn);
        self.verify_session_action(user_id, current, password, code)
            .await?;
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if !bcrypt_verify(user.password_hash.clone(), password.to_string()).await {
            return Err(bare(Sentinel::Unauthorized));
        }
        let result = super::anonymize::anonymize(
            &self.pool,
            user_id,
            current,
            &user.password_hash,
            &security.secret,
            now_unix(),
        )
        .await;
        match result {
            Ok(()) => {
                // Durable revocation committed: drop the cached identity,
                // close the sockets and end the voice session; then every
                // client refreshes its group DMs.
                after_bound_session_revocation(user_id).await;
                publish::to_all(Frame {
                    op: "group_dm_refresh",
                    data: r#"{"reason":"membership_changed"}"#,
                    ..Frame::default()
                });
                // The privacy publication comes last and may wait (for an
                // older state read, or up to its own time limits): the
                // revocation above is complete by now, the voice session
                // included.
                super::music_retirement::anonymize_music_requester(user_id).await;
                Ok(())
            }
            Err(AnonymizeError::Unauthorized) => Err(bare(Sentinel::Unauthorized)),
            Err(AnonymizeError::Admin) => Err(AuthError::DeletionAdmin),
            Err(AnonymizeError::OwnsServers) => Err(AuthError::DeletionOwnsServers),
            Err(AnonymizeError::OwnsBots) => Err(AuthError::DeletionOwnsBots),
            Err(AnonymizeError::BadMusicQueue) => {
                Err(AuthError::Go(crate::goresp::GoError::chain(
                    Sentinel::Internal,
                    "anonymize music requester metadata: invalid queue JSON",
                )))
            }
            Err(AnonymizeError::Db(e)) => Err(e.into()),
        }
    }

    // ------------------------------------------------------------ MFA management

    /// MFAService.password.
    async fn mfa_password(&self, user_id: &str, password: &str) -> AuthResult<()> {
        let mut conn = self.pool.acquire().await?;
        let Some(user) = repo::user_by_id(&mut conn, user_id).await? else {
            return Err(bare(Sentinel::NotFound));
        };
        drop(conn);
        if user.is_bot {
            return Err(bare(Sentinel::Forbidden));
        }
        if !bcrypt_verify(user.password_hash, password.to_string()).await {
            return Err(go(Sentinel::Unauthorized, "current password is incorrect"));
        }
        Ok(())
    }

    /// MFAService.Status as JSON.
    pub async fn mfa_status(&self, user_id: &str) -> AuthResult<String> {
        let mut conn = self.pool.acquire().await?;
        let record = repo::mfa_record(&mut conn, user_id).await?;
        Ok(Obj::new()
            .bool("enabled", !record.secret.is_empty())
            .raw("recovery_remaining", &record.recovery_remaining.to_string())
            .finish())
    }

    /// MFAService.Cancel.
    pub async fn mfa_cancel(&self, user_id: &str, setup_id: &str) -> AuthResult<()> {
        if setup_id.is_empty() {
            return Err(AuthError::MfaInvalid);
        }
        let mut conn = self.pool.acquire().await?;
        if !repo::mfa_cancel_setup(&mut conn, user_id, setup_id).await? {
            return Err(AuthError::MfaInvalid);
        }
        Ok(())
    }

    /// MFAService.Begin.
    pub async fn mfa_begin(&self, user_id: &str, password: &str) -> AuthResult<MfaSetup> {
        self.mfa_attempt(user_id).await?;
        self.mfa_password(user_id, password).await?;
        let mut raw = [0u8; 20];
        getrandom::fill(&mut raw).map_err(|e| {
            AuthError::Go(crate::goresp::GoError::chain(
                Sentinel::Internal,
                e.to_string(),
            ))
        })?;
        let secret = base32_nopad(&raw);
        let encrypted = crate::gocrypto::encrypt(&secret, &mfa_account_key(&self.mfa_key, user_id));
        let setup_id = repo::random_hex(16);
        let expires_at = now_unix() + MFA_SETUP_TTL;
        let mut conn = self.pool.acquire().await?;
        if !repo::mfa_prepare(&mut conn, user_id, &encrypted, &setup_id, expires_at).await? {
            return Err(go(Sentinel::AlreadyExists, "MFA is already enabled"));
        }
        // url.PathEscape keeps ':' and the hex id; url.Values.Encode sorts keys.
        let uri = format!(
            "otpauth://totp/HiChat:{user_id}?algorithm=SHA1&digits=6&issuer=HiChat&period=30&secret={secret}"
        );
        Ok(MfaSetup {
            setup_id,
            secret,
            uri,
            expires_at,
        })
    }

    /// MFAService.Confirm: the new recovery codes.
    pub async fn mfa_confirm(
        &self,
        user_id: &str,
        setup_id: &str,
        code: &str,
    ) -> AuthResult<Vec<String>> {
        self.mfa_attempt(user_id).await?;
        let mut conn = self.pool.acquire().await?;
        let record = repo::mfa_record(&mut conn, user_id).await?;
        let now = now_unix();
        if !record.secret.is_empty()
            || record.pending_id != setup_id
            || setup_id.is_empty()
            || record.pending_expires <= now
        {
            return Err(AuthError::MfaInvalid);
        }
        let secret = crate::gocrypto::decrypt(
            &record.pending_secret,
            &mfa_account_key(&self.mfa_key, user_id),
        )
        .map_err(|_| super::mfa_secret_unavailable())?;
        let secret = String::from_utf8_lossy(&secret).into_owned();
        let Some(step) = crate::gocrypto::match_totp(&secret, code, now) else {
            return Err(AuthError::MfaInvalid);
        };
        let (codes, hashes) = new_recovery_codes(user_id);
        if !repo::mfa_enable(&mut conn, user_id, setup_id, now_unix(), step, &hashes).await? {
            return Err(AuthError::MfaInvalid);
        }
        Ok(codes)
    }

    /// MFAService.Regenerate: the replacement recovery codes.
    pub async fn mfa_regenerate(
        &self,
        user_id: &str,
        password: &str,
        code: &str,
    ) -> AuthResult<Vec<String>> {
        self.mfa_attempt(user_id).await?;
        self.mfa_password(user_id, password).await?;
        let record: MfaRecord = self.mfa_verify(user_id, code).await?;
        let (codes, hashes) = new_recovery_codes(user_id);
        let mut conn = self.pool.acquire().await?;
        if !repo::mfa_replace_recovery(
            &mut conn,
            user_id,
            &record.secret,
            record.recovery_version,
            &hashes,
        )
        .await?
        {
            return Err(AuthError::MfaInvalid);
        }
        Ok(codes)
    }

    /// MFAService.Disable.
    pub async fn mfa_disable(&self, user_id: &str, password: &str, code: &str) -> AuthResult<()> {
        self.mfa_attempt(user_id).await?;
        self.mfa_password(user_id, password).await?;
        let record = self.mfa_verify(user_id, code).await?;
        let mut conn = self.pool.acquire().await?;
        if !repo::mfa_disable(&mut conn, user_id, &record.secret).await? {
            return Err(AuthError::MfaInvalid);
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A voice service on a pool that never connects, with `user` seated in
    /// a channel.
    pub(crate) fn voice_with_seated(user: &str) -> std::sync::Arc<crate::voice::Voice> {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        let voice = std::sync::Arc::new(crate::voice::Voice::new(
            pool.clone(),
            [0; 32],
            String::new(),
            String::new(),
            String::new(),
            false,
            crate::audit::Audit::start(pool.clone()),
            crate::admin::applog::AppLog::start(pool),
        ));
        voice.lock().st.states.insert(
            user.to_string(),
            crate::voice::state::VoiceState {
                user_id: user.to_string(),
                channel_id: "c1".into(),
                server_id: "s1".into(),
                username: "u".into(),
                display_name: String::new(),
                avatar_url: String::new(),
                is_muted: false,
                is_deafened: false,
                is_streaming: false,
                is_server_muted: false,
                is_server_deafened: false,
                last_activity: std::time::Instant::now(),
                joined_at: std::time::SystemTime::now(),
                usage_session_id: String::new(),
                channel_generation: 0,
                livekit_instance_id: String::new(),
                livekit_is_cloud: false,
                force_moved: false,
                session: 1,
            },
        );
        voice
    }

    /// voiceKit.DisconnectUser returns with the voice state gone, and so
    /// does the revocation: on this one-thread runtime a disconnect left to
    /// a task of its own would not have run yet.
    #[tokio::test]
    async fn the_voice_session_is_gone_when_revocation_returns() {
        let voice = voice_with_seated("revoked-user");
        assert!(voice.user_state("revoked-user").is_some());
        revoke_bound_sessions(Some(voice.clone()), "revoked-user").await;
        assert!(voice.user_state("revoked-user").is_none());
    }

    #[test]
    fn base32_matches_go_nopad() {
        // base32.StdEncoding.WithPadding(NoPadding).EncodeToString
        assert_eq!(base32_nopad(b""), "");
        assert_eq!(base32_nopad(b"f"), "MY");
        assert_eq!(base32_nopad(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32_nopad(&[0xff; 20]).len(), 32);
    }

    #[test]
    fn recovery_codes_shape() {
        let (codes, hashes) = new_recovery_codes("u");
        assert_eq!(codes.len(), 10);
        assert!(
            codes
                .iter()
                .all(|c| c.len() == 35 && c.matches('-').count() == 3)
        );
        assert_eq!(hashes[0], recovery_hash("u", &codes[0]));
    }
}
