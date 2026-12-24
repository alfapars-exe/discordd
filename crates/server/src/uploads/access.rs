//! services/media_access_service.go (MediaAccessService.Authorize) and the
//! caller resolution of handlers/upload_download.go (authUserID): who may
//! read /api/uploads/<name>.
//!
//! The ownership tables are checked in Go's order: channel attachments,
//! group DM attachments, DM attachments, report attachments, feedback
//! attachments, then the public asset columns and the public path prefixes.
//! The caller is resolved only once an attachment row is found.
use crate::logx::err_text;

use crate::db::Conn;
use crate::web::{App, Ctx};
use sqlx::Row;

pub enum Decision {
    Public,
    Allowed,
    Forbidden,
    NotFound,
    RequiresAuth,
}

pub enum Failure {
    /// A lookup failed: 500 "media access lookup failed".
    Db(String),
}

const MEDIA_COOKIE: &str = "hichat_media";
/// models.PermReadMessages.
const READ_MESSAGES: i64 = 1 << 11;

/// The request's credentials, taken before the first await.
pub struct Creds {
    authorization: String,
    cookies: Vec<String>,
}

impl Creds {
    pub fn of(ctx: &Ctx) -> Self {
        let h = ctx.request.headers();
        Creds {
            authorization: h
                .get("authorization")
                .map(|v| crate::gojson::go_lossy(v.as_bytes()))
                .unwrap_or_default(),
            cookies: h
                .get_all("cookie")
                .iter()
                .map(|v| crate::gojson::go_lossy(v.as_bytes()))
                .collect(),
        }
    }
}

/// http.Request.Cookie(name): the first well-formed cookie of that name.
fn cookie(creds: &Creds, name: &str) -> Option<String> {
    let lines: Vec<&str> = creds.cookies.iter().map(String::as_str).collect();
    let count: usize = lines.iter().map(|l| l.matches(';').count() + 1).sum();
    if count > 3000 {
        return None;
    }
    let trim = |s: &str| s.trim_matches([' ', '\t', '\n', '\r']).to_string();
    for line in lines {
        for part in trim(line).split(';') {
            let part = trim(part);
            if part.is_empty() {
                continue;
            }
            let (n, v) = part.split_once('=').unwrap_or((&part, ""));
            if trim(n) != name {
                continue;
            }
            let mut v = v;
            if v.len() > 1 && v.starts_with('"') && v.ends_with('"') {
                v = &v[1..v.len() - 1];
            }
            if v.bytes()
                .all(|b| (0x20..0x7f).contains(&b) && b != b'"' && b != b';' && b != b'\\')
            {
                return Some(v.to_string());
            }
        }
    }
    None
}

/// authUserID: the Bearer header wins over the media cookie; only an
/// unscoped or media-scoped token of a live session counts.
///
/// An `hb_` credential is a bot token. It counts only in the Authorization
/// header (never in the cookie), resolves to the bot's own user id through
/// BotService.ValidateBotToken, and a refused one does not fall back to the
/// cookie. The bot then passes the same access rules as any other caller.
///
/// The connection goes in and comes back with the user: the session check
/// reads on one of its own, and a caller that kept this one meanwhile would
/// hang the pool once as many files are asked for as it has connections.
async fn resolve_user(
    app: &App,
    mut conn: Conn,
    creds: &Creds,
) -> Result<Option<(String, Conn)>, Failure> {
    let (token, from_bearer) = match creds.authorization.strip_prefix("Bearer ") {
        Some(t) => (t.to_string(), true),
        None => (cookie(creds, MEDIA_COOKIE).unwrap_or_default(), false),
    };
    if token.is_empty() {
        return Ok(None);
    }
    if token.starts_with(crate::admin::bots::BOT_TOKEN_PREFIX) {
        if !from_bearer {
            return Ok(None);
        }
        // A failed lookup is "no caller", as Go drops ValidateBotToken's
        // error. An empty id cannot come back from the join.
        return Ok(crate::admin::bots::validate_bot_token_on(&mut conn, &token)
            .await
            .filter(|id| !id.is_empty())
            .map(|id| (id, conn)));
    }
    let Some(claims) = app.auth.parse_access_token(&token) else {
        return Ok(None);
    };
    if !claims.scope.is_empty() && claims.scope != "media" {
        return Ok(None);
    }
    drop(conn);
    let checked = app
        .auth
        .validate_session_conn(&claims.user_id, &claims.session_id)
        .await;
    Ok(checked.ok().map(|conn| (claims.user_id, conn)))
}

/// A one-column lookup: Some(value) for the first row.
async fn first(
    conn: &mut sqlx::PgConnection,
    sql: &'static str,
    arg: &str,
) -> Result<Option<Option<String>>, Failure> {
    let row = sqlx::query(sql)
        .bind(arg)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| Failure::Db(err_text(&e)))?;
    Ok(row.map(|r| r.try_get::<Option<String>, _>(0).ok().flatten()))
}

async fn is_platform_admin(conn: &mut sqlx::PgConnection, user: &str) -> bool {
    sqlx::query("SELECT is_platform_admin FROM users WHERE id = $1")
        .bind(user)
        .fetch_optional(&mut *conn)
        .await
        .ok()
        .flatten()
        .and_then(|r| r.try_get::<i64, _>(0).ok())
        .is_some_and(|v| v != 0)
}

/// MediaAccessService.Authorize.
pub async fn authorize(app: &App, creds: &Creds, file_url: &str) -> Result<Decision, Failure> {
    let mut conn = app
        .state
        .pool
        .acquire()
        .await
        .map_err(|e| Failure::Db(err_text(&e)))?;

    // Channel attachments: READ_MESSAGES in the message's channel.
    if let Some(message) = first(
        &mut conn,
        "SELECT message_id FROM attachments WHERE file_url = $1 LIMIT 1",
        file_url,
    )
    .await?
    {
        let Some((user, mut conn)) = resolve_user(app, conn, creds).await? else {
            return Ok(Decision::RequiresAuth);
        };
        let channel = first(
            &mut conn,
            "SELECT channel_id FROM messages WHERE id = $1",
            &message.unwrap_or_default(),
        )
        .await
        .ok()
        .flatten()
        .flatten();
        let Some(channel) = channel else {
            return Ok(Decision::NotFound);
        };
        let Ok(perms) = crate::permcache::channel(&mut conn, &user, &channel).await else {
            return Ok(Decision::NotFound);
        };
        return Ok(if crate::servers::perm::has(perms, READ_MESSAGES) {
            Decision::Allowed
        } else {
            Decision::Forbidden
        });
    }

    // Group DM attachments: group membership.
    if let Some(message) = first(
        &mut conn,
        "SELECT group_message_id FROM group_dm_attachments WHERE file_url = $1",
        file_url,
    )
    .await?
    {
        let Some((user, mut conn)) = resolve_user(app, conn, creds).await? else {
            return Ok(Decision::RequiresAuth);
        };
        let group = first(
            &mut conn,
            "SELECT group_id FROM group_dm_messages WHERE id = $1",
            &message.unwrap_or_default(),
        )
        .await
        .ok()
        .flatten()
        .flatten();
        let Some(group) = group else {
            return Ok(Decision::NotFound);
        };
        let n: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_dm_members WHERE group_id = $1 AND user_id = $2",
        )
        .bind(&group)
        .bind(&user)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| Failure::Db(err_text(&e)))?;
        return Ok(if n > 0 {
            Decision::Allowed
        } else {
            Decision::Forbidden
        });
    }

    // DM attachments: one of the two participants.
    if let Some(message) = first(
        &mut conn,
        "SELECT dm_message_id FROM dm_attachments WHERE file_url = $1 LIMIT 1",
        file_url,
    )
    .await?
    {
        let Some((user, mut conn)) = resolve_user(app, conn, creds).await? else {
            return Ok(Decision::RequiresAuth);
        };
        let channel = first(
            &mut conn,
            "SELECT dm_channel_id FROM dm_messages WHERE id = $1",
            &message.unwrap_or_default(),
        )
        .await
        .ok()
        .flatten()
        .flatten();
        let Some(channel) = channel else {
            return Ok(Decision::NotFound);
        };
        let row = sqlx::query("SELECT user1_id, user2_id FROM dm_channels WHERE id = $1")
            .bind(&channel)
            .fetch_optional(&mut *conn)
            .await
            .ok()
            .flatten();
        let Some(row) = row else {
            return Ok(Decision::NotFound);
        };
        let a: String = row.try_get(0).unwrap_or_default();
        let b: String = row.try_get(1).unwrap_or_default();
        return Ok(if a == user || b == user {
            Decision::Allowed
        } else {
            Decision::Forbidden
        });
    }

    // Report attachments: the reporter or a platform admin.
    if let Some(report) = first(
        &mut conn,
        "SELECT report_id FROM report_attachments WHERE file_url = $1 LIMIT 1",
        file_url,
    )
    .await?
    {
        let Some((user, mut conn)) = resolve_user(app, conn, creds).await? else {
            return Ok(Decision::RequiresAuth);
        };
        let Some(reporter) = first(
            &mut conn,
            "SELECT reporter_id FROM reports WHERE id = $1",
            &report.unwrap_or_default(),
        )
        .await?
        else {
            return Ok(Decision::NotFound);
        };
        if reporter.as_deref() == Some(user.as_str()) {
            return Ok(Decision::Allowed);
        }
        return Ok(if is_platform_admin(&mut conn, &user).await {
            Decision::Allowed
        } else {
            Decision::Forbidden
        });
    }

    // Feedback attachments: the ticket owner or a platform admin.
    if let Some(ticket) = first(
        &mut conn,
        "SELECT ticket_id FROM feedback_attachments WHERE file_url = $1 LIMIT 1",
        file_url,
    )
    .await?
    {
        let Some((user, mut conn)) = resolve_user(app, conn, creds).await? else {
            return Ok(Decision::RequiresAuth);
        };
        let owner = first(
            &mut conn,
            "SELECT t.user_id FROM feedback_tickets t JOIN users u ON u.id = t.user_id WHERE t.id = $1",
            &ticket.unwrap_or_default(),
        )
        .await
        .ok()
        .flatten();
        let Some(owner) = owner else {
            return Ok(Decision::NotFound);
        };
        if owner.as_deref() == Some(user.as_str()) {
            return Ok(Decision::Allowed);
        }
        return Ok(if is_platform_admin(&mut conn, &user).await {
            Decision::Allowed
        } else {
            Decision::Forbidden
        });
    }

    let public: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE avatar_url = $1 OR wallpaper_url = $1 OR avatar_animated_url = $1 OR banner_url = $1 OR banner_animated_url = $1) \
         OR EXISTS(SELECT 1 FROM servers WHERE icon_url = $1 OR banner_url = $1) \
         OR EXISTS(SELECT 1 FROM server_emojis WHERE file_url = $1 OR animated_url = $1) \
         OR EXISTS(SELECT 1 FROM server_stickers WHERE file_url = $1 OR animated_url = $1) \
         OR EXISTS(SELECT 1 FROM user_entrance_sounds WHERE file_url = $1)",
    )
    .bind(file_url)
    .fetch_one(&mut *conn)
    .await
    .map_err(|e| Failure::Db(err_text(&e)))?;
    if public {
        return Ok(Decision::Public);
    }
    let name = file_url.strip_prefix("/api/uploads/").unwrap_or(file_url);
    let rooted = format!("/{name}");
    if crate::mux::path_clean(&rooted) == rooted
        && (name.starts_with("soundboard/") || name.starts_with("badges/"))
    {
        return Ok(Decision::Public);
    }
    Ok(Decision::NotFound)
}
