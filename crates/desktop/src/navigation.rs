//! Which addresses the window may show, and which go to the default browser.
//! Port of electron/navigation-policy.ts, without its `file:` and Vite
//! entries: this shell loads the client from `app://hichat` only.
use url::Url;

pub const APP_SCHEME: &str = "app";
pub const APP_HOST: &str = "hichat";
pub const APP_START: &str = "app://hichat/index.html";

/// Compares parsed components. `Url::origin()` is opaque for `app:`, and a
/// prefix test would accept `app://hichat.evil.example`.
pub fn is_app_url(url: &Url) -> bool {
    url.scheme() == APP_SCHEME
        && url.host_str() == Some(APP_HOST)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

pub fn is_internal(target: &str) -> bool {
    Url::parse(target).is_ok_and(|url| is_app_url(&url))
}

/// Refused addresses that a person may still open, in their own browser.
pub fn opens_externally(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https") && url.host_str().is_some_and(|host| !host.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_app_origin() {
        for url in [
            "app://hichat/index.html",
            "app://hichat/",
            "app://hichat",
            "app://hichat/assets/main.js",
            "app://hichat/index.html?x=1#/channels",
        ] {
            assert!(is_internal(url), "{url}");
        }
    }

    #[test]
    fn blocks_everything_else() {
        for url in [
            "https://evil.example/phishing",
            "http://evil.example",
            "app://evil/index.html",
            "app://hichat.evil.example/x",
            "app://hichat-evil/x",
            "app://hichat:81/x",
            "app://user@hichat/x",
            "http://localhost:3030",
            "file:///C:/app/client/dist/index.html",
            "javascript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "about:blank",
            "",
            "not a url",
            "://",
        ] {
            assert!(!is_internal(url), "{url}");
        }
    }

    #[test]
    fn only_web_addresses_reach_the_browser() {
        let opens = |raw: &str| Url::parse(raw).is_ok_and(|url| opens_externally(&url));
        assert!(opens("https://example.com/a?b#c"));
        assert!(opens("http://example.com"));
        for url in [
            "app://evil/x",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
            "data:text/html,x",
            "ms-settings:privacy",
            "about:blank",
        ] {
            assert!(!opens(url), "{url}");
        }
    }
}
