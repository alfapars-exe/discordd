//! Owner-confirmed handovers that need the full account proof (password,
//! the current session, the MFA code): Auth.RemoveApplication
//! (handlers/application_removal.go, services/auth_application_removal.go,
//! repository/sqlite_application_removal.go) and Auth.TransferServerOwnership
//! (handlers/server_ownership.go, services/auth_server_ownership.go,
//! repository/sqlite_server_ownership.go).
//!
//! The service checks the proofs first (verifySessionAction, then bcrypt);
//! the repository re-checks every one of them inside its transaction, in the
//! guarded UPDATE itself, so a session revoked or a password changed in
//! between makes the write a no-op (403).

use crate::auth::anonymize::{AnonymizeError, anonymize_identity};
use crate::auth::handlers::{auth_error, go_error, no_store, read_confirmation, session_actor};
use crate::auth::{AuthError, AuthResult, bare, bcrypt_verify, now_unix, repo};
use crate::gojson::Kind;
use crate::goresp::{self, Sentinel, error_code};
use crate::hub::{Frame, publish};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::{Connection, Row};
use std::sync::Arc;

/// Why the removal transaction refused.
enum RemoveError {
    Auth(AuthError),
    OwnsServers,
    OwnsApplications,
}

impl From<AuthError> for RemoveError {
    fn from(e: AuthError) -> Self {
        RemoveError::Auth(e)
    }
}

impl From<sqlx::Error> for RemoveError {
    fn from(e: sqlx::Error) -> Self {
        RemoveError::Auth(e.into())
    }
}

/// The proofs authService checks before either repository call: the MFA
/// record, verifySessionAction, the user and bcrypt. Returns the password
/// hash and the MFA secret the repository re-checks.
async fn verified(
    app: &App,
    actor: &str,
    sid: &str,
    password: &str,
    code: &str,
) -> AuthResult<(String, String)> {
    let auth = &app.auth;
    let mut conn = auth.pool.acquire().await?;
    let security = repo::mfa_record(&mut conn, actor).await?;
    drop(conn);
    auth.verify_session_action(actor, sid, password, code)
        .await?;
    let mut conn = auth.pool.acquire().await?;
    let Some(user) = repo::user_by_id(&mut conn, actor).await? else {
        return Err(bare(Sentinel::NotFound));
    };
    drop(conn);
    if !bcrypt_verify(user.password_hash.clone(), password.to_string()).await {
        return Err(bare(Sentinel::Unauthorized));
    }
    Ok((user.password_hash, security.secret))
}

/// sqliteApplicationRemovalRepo.Remove on PostgreSQL.
async fn remove_application_tx(
    app: &App,
    actor: &str,
    sid: &str,
    hash: &str,
    mfa: &str,
    bot: &str,
    now: i64,
) -> Result<(), RemoveError> {
    if actor.is_empty()
        || sid.is_empty()
        || hash.is_empty()
        || bot.is_empty()
        || actor == bot
        || now <= 0
    {
        return Err(bare(Sentinel::BadRequest).into());
    }
    let mut conn = app.auth.pool.acquire().await?;
    let mut tx = conn.begin().await?;
    // lockMusicIdentityTx.
    sqlx::query("SELECT pg_advisory_xact_lock(7341982002)")
        .execute(&mut *tx)
        .await?;
    let n = sqlx::query(
        "UPDATE users SET status=status WHERE id=$1 AND owner_user_id=$2 \
         AND is_bot=1 AND is_platform_admin=0 AND deleted_at IS NULL \
         AND EXISTS(SELECT 1 FROM users a JOIN auth_sessions x ON x.user_id=a.id \
          WHERE a.id=$2 AND a.is_bot=0 AND a.deleted_at IS NULL AND a.is_platform_banned=0 AND a.password_hash=$3 \
          AND x.id=$4 AND x.revoked_at IS NULL AND x.expires_at>$5 AND x.token_version=a.token_version \
          AND COALESCE((SELECT secret FROM account_mfa WHERE user_id=a.id),'')=$6 \
          AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=a.id AND l.disabled_at IS NOT NULL))",
    )
    .bind(bot)
    .bind(actor)
    .bind(hash)
    .bind(sid)
    .bind(now)
    .bind(mfa)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n != 1 {
        return Err(bare(Sentinel::Forbidden).into());
    }
    let row = sqlx::query(
        "SELECT password_hash,(SELECT COUNT(*) FROM servers WHERE owner_id=$1),\
         (SELECT COUNT(*) FROM users WHERE owner_user_id=$1) FROM users WHERE id=$1",
    )
    .bind(bot)
    .fetch_one(&mut *tx)
    .await?;
    let bot_hash: String = row.try_get(0)?;
    let servers: i64 = row.try_get(1)?;
    let children: i64 = row.try_get(2)?;
    if servers != 0 {
        return Err(RemoveError::OwnsServers);
    }
    if children != 0 {
        return Err(RemoveError::OwnsApplications);
    }
    match anonymize_identity(&mut tx, bot, &bot_hash, now).await {
        Ok(()) => {}
        Err(AnonymizeError::Db(e)) => return Err(e.into()),
        Err(AnonymizeError::BadMusicQueue) => {
            eprintln!("ERROR auth anonymize music requester metadata: bad queue JSON");
            return Err(bare(Sentinel::Internal).into());
        }
        Err(_) => return Err(bare(Sentinel::Internal).into()),
    }
    tx.commit().await?;
    Ok(())
}

/// POST /api/bots/{botID}/remove.
pub fn remove_application(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        let spec = [
            ("expected_user_id", Kind::Str),
            ("expected_application_id", Kind::Str),
            ("password", Kind::Str),
            ("code", Kind::Str),
            ("confirm", Kind::Bool),
            ("confirm_text", Kind::Str),
        ];
        let Some(f) = read_confirmation(&mut ctx, &spec, true).await else {
            return no_store(go_error(&ctx, Sentinel::BadRequest));
        };
        if f[0].string() != actor {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let bot = ctx.path_value("botID");
        if bot.is_empty() || f[1].string() != bot {
            return no_store(error_code(
                StatusCode::CONFLICT,
                "application changed; reload before removing",
                "APPLICATION_MISMATCH",
            ));
        }
        let password = f[2].string();
        if !f[4].boolean() || f[5].string() != "REMOVE" || password.is_empty() || bot == actor {
            return no_store(go_error(&ctx, Sentinel::BadRequest));
        }
        let sid = ctx.session_id.clone();
        let result = async {
            let (hash, secret) = verified(&app, &actor, &sid, &password, &f[3].string()).await?;
            remove_application_tx(&app, &actor, &sid, &hash, &secret, &bot, now_unix()).await
        }
        .await;
        match result {
            Ok(()) => {
                // The commit precedes the runtime effects, in Go's order
                // (auth_application_removal.go:43-46). None of them depends
                // on the client: the handler runs in its own task
                // (web::gate), as Go's does not stop between these calls.
                // ownershipInvalidator.InvalidateUser: the permission
                // caches and the voice access recheck.
                crate::voice::permissions_invalidated(&bot).await;
                // afterBoundSessionRevocation: the cached identity, the
                // sockets, and the voice session ended before the next step.
                crate::auth::account::after_bound_session_revocation(&bot).await;
                // musicRequesterRetirement.AnonymizeMusicRequester(botID).
                crate::auth::music_retirement::anonymize_music_requester(&bot).await;
                no_store(goresp::success(
                    StatusCode::OK,
                    r#"{"personal_asset_cleanup":"queued","removed":true,"shared_history":"retained"}"#,
                ))
            }
            Err(RemoveError::OwnsServers) => no_store(error_code(
                StatusCode::CONFLICT,
                "transfer application-owned servers first",
                "APPLICATION_OWNS_SERVERS",
            )),
            Err(RemoveError::OwnsApplications) => no_store(error_code(
                StatusCode::CONFLICT,
                "transfer or remove child applications first",
                "APPLICATION_OWNS_APPLICATIONS",
            )),
            Err(RemoveError::Auth(e)) => no_store(auth_error(e, &ctx)),
        }
    })
}

/// sqliteServerOwnershipRepo.Transfer on PostgreSQL: the server JSON after.
#[allow(clippy::too_many_arguments, reason = "mirrors the Go repository call")]
async fn transfer_tx(
    app: &App,
    actor: &str,
    sid: &str,
    hash: &str,
    mfa: &str,
    server: &str,
    target: &str,
    now: i64,
) -> AuthResult<String> {
    if actor.is_empty()
        || sid.is_empty()
        || hash.is_empty()
        || server.is_empty()
        || target.is_empty()
        || actor == target
        || now <= 0
    {
        return Err(bare(Sentinel::BadRequest));
    }
    let mut conn = app.auth.pool.acquire().await?;
    let mut tx = conn.begin().await?;
    let member =
        sqlx::query("SELECT 1 FROM server_members WHERE server_id=$1 AND user_id=$2 FOR KEY SHARE")
            .bind(server)
            .bind(target)
            .fetch_optional(&mut *tx)
            .await?;
    if member.is_none() {
        return Err(bare(Sentinel::Forbidden));
    }
    let n = sqlx::query(
        "UPDATE servers SET owner_id=$1 WHERE id=$2 AND owner_id=$3 \
         AND EXISTS(SELECT 1 FROM users a JOIN auth_sessions x ON x.user_id=a.id \
          WHERE a.id=$3 AND a.password_hash=$4 AND a.is_bot=0 AND a.deleted_at IS NULL AND a.is_platform_banned=0 \
          AND x.id=$5 AND x.revoked_at IS NULL AND x.expires_at>$6 AND x.token_version=a.token_version \
          AND COALESCE((SELECT secret FROM account_mfa WHERE user_id=a.id),'')=$7 \
          AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=a.id AND disabled_at IS NOT NULL)) \
         AND EXISTS(SELECT 1 FROM users t JOIN server_members sm ON sm.user_id=t.id \
          WHERE t.id=$1 AND sm.server_id=$2 AND t.is_bot=0 AND t.deleted_at IS NULL AND t.is_platform_banned=0 \
          AND NOT EXISTS(SELECT 1 FROM account_lifecycle WHERE user_id=t.id AND disabled_at IS NOT NULL) \
          AND NOT EXISTS(SELECT 1 FROM bans b WHERE b.user_id=t.id AND b.server_id=$2 AND (b.expires_at IS NULL OR b.expires_at>CURRENT_TIMESTAMP)) \
          AND (t.is_platform_admin=1 OR NOT EXISTS(SELECT 1 FROM livekit_instances li WHERE li.id=servers.livekit_instance_id AND li.is_platform_managed=1) \
          OR NOT EXISTS(SELECT 1 FROM servers other JOIN livekit_instances li ON li.id=other.livekit_instance_id WHERE other.owner_id=t.id AND other.id<>$2 AND li.is_platform_managed=1)))",
    )
    .bind(target)
    .bind(server)
    .bind(actor)
    .bind(hash)
    .bind(sid)
    .bind(now)
    .bind(mfa)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if n != 1 {
        return Err(bare(Sentinel::Forbidden));
    }
    let roles: Vec<String> =
        sqlx::query_scalar("SELECT id FROM roles WHERE server_id=$1 AND is_owner=1")
            .bind(server)
            .fetch_all(&mut *tx)
            .await?;
    let [owner_role] = roles.as_slice() else {
        eprintln!("ERROR auth ownership role invariant unavailable server_id={server}");
        return Err(AuthError::Go(goresp::GoError::chain(
            Sentinel::Internal,
            "ownership role invariant unavailable",
        )));
    };
    sqlx::query("DELETE FROM user_roles WHERE role_id=$1")
        .bind(owner_role)
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT INTO user_roles(user_id,role_id,server_id) VALUES($1,$2,$3)")
        .bind(target)
        .bind(owner_role)
        .bind(server)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO audit_logs(server_id,actor_user_id,target_user_id,event_type,metadata,actor_snapshot,target_snapshot) \
         VALUES($1,$2,$3,$4,hichat_json_object('old_owner_id',$2,'new_owner_id',$3), \
         (SELECT hichat_json_object('id',id,'username',username,'display_name',COALESCE(display_name,''),'avatar_url',COALESCE(avatar_url,'')) FROM users WHERE id=$2), \
         (SELECT hichat_json_object('id',id,'username',username,'display_name',COALESCE(display_name,''),'avatar_url',COALESCE(avatar_url,'')) FROM users WHERE id=$3))",
    )
    .bind(server)
    .bind(actor)
    .bind(target)
    .bind("server_ownership_transfer")
    .execute(&mut *tx)
    .await?;
    let row = crate::servers::repo::server_by_id(&mut tx, server)
        .await?
        .ok_or_else(|| bare(Sentinel::NotFound))?;
    tx.commit().await?;
    Ok(row.to_json())
}

/// POST /api/servers/{serverId}/transfer-ownership.
pub fn transfer_server_ownership(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let actor = match session_actor(&ctx) {
            Ok(id) => id,
            Err(res) => return no_store(res),
        };
        let spec = [
            ("expected_user_id", Kind::Str),
            ("expected_server_id", Kind::Str),
            ("target_user_id", Kind::Str),
            ("password", Kind::Str),
            ("code", Kind::Str),
            ("confirm", Kind::Bool),
            ("confirm_text", Kind::Str),
        ];
        let Some(f) = read_confirmation(&mut ctx, &spec, true).await else {
            return no_store(go_error(&ctx, Sentinel::BadRequest));
        };
        if f[0].string() != actor {
            return no_store(auth_error(AuthError::AccountMismatch, &ctx));
        }
        let server = ctx.path_value("serverId");
        if server.is_empty() || f[1].string() != server {
            return no_store(error_code(
                StatusCode::CONFLICT,
                "server changed; reload before transferring",
                "SERVER_MISMATCH",
            ));
        }
        let target = f[2].string();
        let password = f[3].string();
        if !f[5].boolean()
            || f[6].string() != "TRANSFER"
            || password.is_empty()
            || target.is_empty()
            || target == actor
        {
            return no_store(go_error(&ctx, Sentinel::BadRequest));
        }
        let sid = ctx.session_id.clone();
        let result = async {
            let (hash, secret) = verified(&app, &actor, &sid, &password, &f[4].string()).await?;
            transfer_tx(
                &app,
                &actor,
                &sid,
                &hash,
                &secret,
                &server,
                &target,
                now_unix(),
            )
            .await
        }
        .await;
        match result {
            Ok(json) => {
                // InvalidateAll: permissions are resolved per request here;
                // the voice access recheck remains.
                crate::voice::permissions_invalidated("").await;
                publish::to_server(
                    &server,
                    Frame {
                        op: "server_update",
                        data: &json,
                        ..Default::default()
                    },
                );
                no_store(goresp::success(StatusCode::OK, &json))
            }
            Err(e) => no_store(auth_error(e, &ctx)),
        }
    })
}
