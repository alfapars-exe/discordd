//! Which requests are relayed and to which server.
//! Port of the policy half of electron/api-proxy.ts.
use url::Url;

use crate::navigation::is_app_url;

pub const DEFAULT_UPSTREAM: &str = "https://infinayazilim-discord.hf.space";
pub const UPSTREAM_HEADER: &str = "x-hichat-upstream";
pub const REQUEST_ID_HEADER: &str = "x-hichat-request-id";

/// Plain http is for a server on the developer's own machine. A release build
/// refuses it, so a compromised page cannot use the relay to reach services
/// that listen on the user's computer.
pub const ALLOW_LOOPBACK: bool = cfg!(debug_assertions);

pub fn is_api_url(url: &Url) -> bool {
    is_app_url(url) && (url.path() == "/api" || url.path().starts_with("/api/"))
}

pub fn is_loopback(url: &Url) -> bool {
    matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// The renderer names the server; only a bare, allowed origin survives.
pub fn sanitize_origin(raw: &str, allow_loopback: bool) -> Option<String> {
    let url = Url::parse(raw).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let allowed = match url.scheme() {
        "https" => true,
        "http" => allow_loopback && is_loopback(&url),
        _ => false,
    };
    allowed.then(|| url.origin().ascii_serialization())
}

pub fn origin_or_default(raw: Option<&str>, allow_loopback: bool) -> String {
    raw.and_then(|raw| sanitize_origin(raw, allow_loopback))
        .unwrap_or_else(|| DEFAULT_UPSTREAM.into())
}

/// `app://hichat/api/x?y=1` at `https://host` is `https://host/api/x?y=1`.
pub fn target(app_url: &Url, origin: &str) -> Result<Url, url::ParseError> {
    let query = app_url.query().map(|q| format!("?{q}")).unwrap_or_default();
    Url::parse(&format!("{origin}{}{query}", app_url.path()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(raw: &str) -> bool {
        Url::parse(raw).is_ok_and(|url| is_api_url(&url))
    }

    #[test]
    fn only_the_api_subtree_is_relayed() {
        assert!(api("app://hichat/api"));
        assert!(api("app://hichat/api/auth/login"));
        assert!(api("app://hichat/api/x?y=1"));
        for url in [
            "app://hichat/",
            "app://hichat/apifoo",
            "app://hichat/assets/api/x.js",
            "app://hichat/api/../index.html",
            "app://evil/api/x",
            "https://hichat/api/x",
            "not a url",
        ] {
            assert!(!api(url), "{url}");
        }
    }

    #[test]
    fn https_origins_are_reduced_to_the_origin() {
        for (raw, origin) in [
            ("https://chat.example", "https://chat.example"),
            (
                "https://chat.example/some/path?x=1#y",
                "https://chat.example",
            ),
            ("https://chat.example:8443/", "https://chat.example:8443"),
            ("https://chat.example:443/", "https://chat.example"),
        ] {
            assert_eq!(sanitize_origin(raw, false).as_deref(), Some(origin));
        }
    }

    #[test]
    fn plain_http_only_for_loopback_and_only_when_allowed() {
        for raw in [
            "http://localhost:9090",
            "http://127.0.0.1:9090",
            "http://[::1]:9090",
        ] {
            assert_eq!(sanitize_origin(raw, true).as_deref(), Some(raw));
            assert_eq!(sanitize_origin(raw, false), None);
            assert_eq!(origin_or_default(Some(raw), false), DEFAULT_UPSTREAM);
        }
        for raw in [
            "http://chat.example",
            "http://localhost.evil.example",
            "http://192.168.1.10:9090",
        ] {
            assert_eq!(sanitize_origin(raw, true), None, "{raw}");
        }
    }

    #[test]
    fn credentials_other_schemes_and_garbage_are_refused() {
        for raw in [
            "https://user:pass@chat.example",
            "https://user@chat.example",
            "https://:pass@chat.example",
            "ftp://chat.example",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "app://hichat",
            "",
            "chat.example",
        ] {
            assert_eq!(sanitize_origin(raw, true), None, "{raw}");
            assert_eq!(origin_or_default(Some(raw), true), DEFAULT_UPSTREAM);
        }
        assert_eq!(origin_or_default(None, true), DEFAULT_UPSTREAM);
    }

    #[test]
    fn path_and_query_are_kept() {
        let url = Url::parse("app://hichat/api/a%20b/c?x=1&y=%2F#frag").expect("url");
        let target = target(&url, "https://chat.example:8443").expect("target");
        assert_eq!(
            target.as_str(),
            "https://chat.example:8443/api/a%20b/c?x=1&y=%2F"
        );
    }
}
