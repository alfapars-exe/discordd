//! handlers/gif.go (GifHandler): GIF search through Klipy.
//!
//! Without KLIPY_API_KEY both routes answer 503. With a key, each request
//! becomes one call to `https://api.klipy.com/api/v1/{key}/gifs/...`
//! (klipy.rs) and the answer is Klipy's page reduced to GifResult. Every
//! upstream failure is a 502 with the route's own message; nothing is
//! cached and the routes have no limiter of their own, as in Go.

use super::klipy::{self, GifResult, Page, Transport};
use crate::auth::handlers::{go_atoi, query_all, query_get};
use crate::goresp::{self, Obj};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use std::sync::Arc;

/// pkg.ClampInt: the default for an empty or non-numeric value, else the
/// value held within [min, max].
fn clamp_int(s: &str, default: i64, min: i64, max: i64) -> i64 {
    if s.is_empty() {
        return default;
    }
    match go_atoi(s) {
        Some(v) => v.clamp(min, max),
        None => default,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Trending,
    Search,
}

/// What a request comes to before anything is sent upstream.
pub enum Plan {
    /// Answered here.
    Refuse(StatusCode, &'static str),
    /// One upstream call; `failure` is the 502 message.
    Fetch { url: String, failure: &'static str },
}

/// The handlers up to the upstream call, in Go's order of checks.
pub fn plan(api_key: &str, route: Route, raw_query: Option<&str>, user_id: Option<&str>) -> Plan {
    if api_key.is_empty() {
        return Plan::Refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "GIF service not configured",
        );
    }
    let no_user = Plan::Refuse(StatusCode::UNAUTHORIZED, "user not found in context");
    let page = |min_per_page| {
        (
            clamp_int(&query_get(raw_query, "per_page"), 24, min_per_page, 50),
            clamp_int(&query_get(raw_query, "page"), 1, 1, 100),
        )
    };
    let base = klipy::BASE_URL;
    match route {
        Route::Trending => {
            let Some(user) = user_id else {
                return no_user;
            };
            let (per_page, page) = page(1);
            Plan::Fetch {
                url: format!(
                    "{base}/api/v1/{api_key}/gifs/trending?per_page={per_page}&page={page}&customer_id={user}"
                ),
                failure: "failed to fetch trending GIFs",
            }
        }
        Route::Search => {
            // r.URL.Query().Get("q"), as the bytes the client sent.
            let query = query_all(raw_query, "q")
                .into_iter()
                .next()
                .unwrap_or_default();
            if query.is_empty() {
                return Plan::Refuse(StatusCode::BAD_REQUEST, "search query (q) is required");
            }
            let Some(user) = user_id else {
                return no_user;
            };
            let (per_page, page) = page(8);
            // url.QueryEscape: the text cannot add parameters of its own.
            let escaped = crate::msgextras::gourl::query_escape(&query);
            let escaped = String::from_utf8_lossy(&escaped);
            Plan::Fetch {
                url: format!(
                    "{base}/api/v1/{api_key}/gifs/search?q={escaped}&per_page={per_page}&page={page}&customer_id={user}"
                ),
                failure: "failed to search GIFs",
            }
        }
    }
}

fn result_json(r: &GifResult) -> String {
    Obj::new()
        .str("id", &r.id)
        .str("title", &r.title)
        .str("preview_url", &r.preview_url)
        .str("url", &r.url)
        .raw("width", &r.width.to_string())
        .raw("height", &r.height.to_string())
        .finish()
}

/// pkg.JSON of map[string]any{"results", "has_next"}: keys in sorted order,
/// an empty list as `[]`.
fn page_response((results, has_next): &Page) -> Response<Body> {
    let list: Vec<String> = results.iter().map(result_json).collect();
    let data = Obj::new()
        .bool("has_next", *has_next)
        .raw("results", &format!("[{}]", list.join(",")))
        .finish();
    goresp::success(StatusCode::OK, &data)
}

/// One request from its query string to its answer.
pub async fn respond(
    transport: &Arc<Transport>,
    api_key: &str,
    route: Route,
    raw_query: Option<&str>,
    user_id: Option<&str>,
) -> Response<Body> {
    match plan(api_key, route, raw_query, user_id) {
        Plan::Refuse(status, message) => goresp::error_message(status, message),
        Plan::Fetch { url, failure } => match klipy::fetch(transport, url).await {
            Ok(page) => page_response(&page),
            Err(_) => goresp::error_message(StatusCode::BAD_GATEWAY, failure),
        },
    }
}

fn handle(app: Arc<App>, ctx: Ctx, route: Route) -> HandlerFuture {
    Box::pin(async move {
        let user = ctx.user.as_ref().map(|u| u.id.clone());
        respond(
            &klipy::TRANSPORT,
            &app.uploads.klipy_api_key,
            route,
            ctx.request.uri().query(),
            user.as_deref(),
        )
        .await
    })
}

/// GifHandler.Trending.
pub fn trending(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    handle(app, ctx, Route::Trending)
}

/// GifHandler.Search.
pub fn search(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    handle(app, ctx, Route::Search)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_int_is_pkg_clamp_int() {
        assert_eq!(clamp_int("", 24, 1, 50), 24);
        assert_eq!(clamp_int("abc", 24, 1, 50), 24);
        assert_eq!(clamp_int("0", 24, 1, 50), 1);
        assert_eq!(clamp_int("-7", 24, 1, 50), 1);
        assert_eq!(clamp_int("+7", 24, 1, 50), 7);
        assert_eq!(clamp_int("51", 24, 1, 50), 50);
        assert_eq!(clamp_int("99999999999999999999", 24, 1, 50), 24);
        assert_eq!(clamp_int("3", 24, 8, 50), 8);
    }

    #[test]
    fn checks_run_in_go_order() {
        let status = |p: Plan| match p {
            Plan::Refuse(s, m) => (s.as_u16(), m),
            Plan::Fetch { .. } => (0, "fetch"),
        };
        // No key: 503 before anything else, on both routes.
        assert_eq!(
            status(plan("", Route::Search, None, None)),
            (503, "GIF service not configured")
        );
        assert_eq!(status(plan("", Route::Trending, None, None)).0, 503);
        // Search: the query is checked before the user.
        assert_eq!(
            status(plan("k", Route::Search, Some("q="), None)),
            (400, "search query (q) is required")
        );
        assert_eq!(
            status(plan("k", Route::Search, Some("q=x"), None)),
            (401, "user not found in context")
        );
        assert_eq!(status(plan("k", Route::Trending, None, None)).0, 401);
        assert_eq!(status(plan("k", Route::Trending, None, Some("u"))).0, 0);
    }
}
