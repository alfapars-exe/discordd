//! GET /api/users/me/recommendations (handlers/personalization.go,
//! services/personalization_service.go): off unless
//! `privacy.experiencePersonalization` is true; then the profile, server
//! and friend nudges that apply.

use crate::gojson::{Value, field_index, parse_document};
use crate::goresp::{self, GoError, Sentinel};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use std::sync::Arc;

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.personalization {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

/// json.Unmarshal into struct{Privacy struct{ExperiencePersonalization bool}}:
/// Err for a syntax or type error anywhere on that path.
fn experience_personalization(data: &[u8]) -> Result<bool, ()> {
    let doc = parse_document(data).ok_or(())?;
    let mut enabled = false;
    let mut type_error = false;
    match doc {
        Value::Null => {}
        Value::Object(root) => {
            for (k, v) in root {
                if field_index(&["privacy"], &k).is_none() {
                    continue;
                }
                match v {
                    Value::Null => {}
                    Value::Object(p) => {
                        for (k, v) in p {
                            if field_index(&["experiencePersonalization"], &k).is_none() {
                                continue;
                            }
                            match v {
                                Value::Null => {}
                                Value::Bool(b) => enabled = b,
                                _ => type_error = true,
                            }
                        }
                    }
                    _ => type_error = true,
                }
            }
        }
        _ => type_error = true,
    }
    if type_error { Err(()) } else { Ok(enabled) }
}

async fn recommendations(app: &App, user_id: &str) -> Result<String, GoError> {
    let pool = &app.notifications.pool;
    let row: Option<(Option<String>, Option<i64>)> = sqlx::query_as(concat!(
        "SELECT data, ",
        crate::epoch_micros!("updated_at"),
        " FROM user_preferences WHERE user_id = $1"
    ))
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|e| internal("read preferences", e))?;
    let data = match row {
        None => "{}".to_string(),
        Some((Some(d), Some(_))) => crate::users::prefs::filter(d.as_bytes())
            .ok_or_else(|| internal("read preferences", "invalid stored preferences"))?,
        Some(_) => return Err(internal("read preferences", "NULL column")),
    };
    let enabled = if data.is_empty() {
        false
    } else {
        experience_personalization(data.as_bytes())
            .map_err(|_| internal("decode preferences", "json"))?
    };
    if !enabled {
        return Ok("{\"enabled\":false,\"items\":[]}".into());
    }
    let mut conn = pool.acquire().await.map_err(|e| internal("acquire", e))?;
    let Some(user) = crate::auth::repo::user_by_id(&mut conn, user_id)
        .await
        .map_err(|e| internal("get user", e))?
    else {
        return Err(GoError::bare(Sentinel::NotFound));
    };
    let servers = crate::servers::repo::user_servers(&mut conn, user_id)
        .await
        .map_err(|e| internal("get servers", e))?;
    let friends = crate::social::repo::list_friends(&mut conn, user_id)
        .await
        .map_err(|e| internal("list friends", e))?
        .len();
    let mut items = Vec::new();
    if user.avatar_url.is_none() || user.bio.as_deref().unwrap_or("").is_empty() {
        items.push("\"complete_profile\"");
    }
    if servers.is_empty() {
        items.push("\"join_server\"");
    }
    if friends == 0 {
        items.push("\"add_friend\"");
    }
    Ok(format!(
        "{{\"enabled\":true,\"items\":[{}]}}",
        items.join(",")
    ))
}

/// Personalization.Recommendations.
pub fn handler(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().filter(|u| !u.is_bot) else {
            return goresp::error(&GoError::bare(Sentinel::Unauthorized), &ctx.request_id);
        };
        match recommendations(&app, &user.id).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_like_go() {
        assert_eq!(experience_personalization(b"{}"), Ok(false));
        assert_eq!(
            experience_personalization(b"{\"Privacy\":{\"EXPERIENCEPERSONALIZATION\":true}}"),
            Ok(true)
        );
        assert_eq!(experience_personalization(b"{\"privacy\":null}"), Ok(false));
        assert_eq!(experience_personalization(b"{\"privacy\":1}"), Err(()));
        assert_eq!(
            experience_personalization(b"{\"privacy\":{\"experiencePersonalization\":\"yes\"}}"),
            Err(())
        );
        assert_eq!(experience_personalization(b"[]"), Err(()));
    }
}
