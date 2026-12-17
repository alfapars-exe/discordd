//! The auth cookies of server/handlers/auth.go, written as Go's
//! `http.Cookie.String()` writes them, plus the `X-HiChat-Client` rule that
//! picks SameSite for the refresh cookie.
#![cfg_attr(
    not(test),
    expect(dead_code, reason = "used when login, refresh and logout are ported")
)]

pub const REFRESH_COOKIE: &str = "hichat_refresh";
pub const MEDIA_COOKIE: &str = "hichat_media";
const REFRESH_PATH: &str = "/api/auth";
const MEDIA_PATH: &str = "/api/uploads";
const REFRESH_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;
const MEDIA_TTL_SECONDS: i64 = 7 * 24 * 60 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Strict,
    None,
}

/// isNativeClient: the trimmed, case-folded `X-HiChat-Client` hint is
/// "electron" or "capacitor". Native shells need SameSite=None for the
/// cross-scheme refresh; browsers get Strict.
pub fn refresh_same_site(client_hint: Option<&str>) -> SameSite {
    match client_hint.map(|h| h.trim().to_lowercase()).as_deref() {
        Some("electron" | "capacitor") => SameSite::None,
        _ => SameSite::Strict,
    }
}

/// http.Cookie.String for the attribute set HiChat uses. The values written
/// here are hex refresh tokens and JWTs, which Go passes through unquoted.
fn cookie(name: &str, value: &str, path: &str, max_age: i64, same_site: SameSite) -> String {
    debug_assert!(
        value
            .bytes()
            .all(|b| b.is_ascii_graphic() && !matches!(b, b'"' | b';' | b'\\' | b',')),
        "Go would quote or drop {value:?}"
    );
    let max_age = if max_age < 0 { 0 } else { max_age };
    let same_site = match same_site {
        SameSite::Strict => "Strict",
        SameSite::None => "None",
    };
    format!(
        "{name}={value}; Path={path}; Max-Age={max_age}; HttpOnly; Secure; SameSite={same_site}"
    )
}

/// setRefreshCookie
pub fn set_refresh(token: &str, client_hint: Option<&str>) -> String {
    cookie(
        REFRESH_COOKIE,
        token,
        REFRESH_PATH,
        REFRESH_TTL_SECONDS,
        refresh_same_site(client_hint),
    )
}

/// clearRefreshCookie: both SameSite variants, None first.
pub fn clear_refresh() -> [String; 2] {
    [
        cookie(REFRESH_COOKIE, "", REFRESH_PATH, -1, SameSite::None),
        cookie(REFRESH_COOKIE, "", REFRESH_PATH, -1, SameSite::Strict),
    ]
}

/// setMediaCookie
pub fn set_media(token: &str) -> String {
    cookie(
        MEDIA_COOKIE,
        token,
        MEDIA_PATH,
        MEDIA_TTL_SECONDS,
        SameSite::None,
    )
}

/// clearMediaCookie
pub fn clear_media() -> String {
    cookie(MEDIA_COOKIE, "", MEDIA_PATH, -1, SameSite::None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// http.Cookie.String() output from tools/cookie-vectors.go.
    const GO_VECTORS: &str = include_str!("../tests/cookie_go_vectors.txt");

    #[test]
    fn matches_go_set_cookie_values() {
        let go: Vec<&str> = GO_VECTORS.lines().filter(|l| !l.is_empty()).collect();
        let [clear_none, clear_strict] = clear_refresh();
        let ours = [
            set_refresh(
                "0f1e2d3c4b5a69788796a5b4c3d2e1f00f1e2d3c4b5a69788796a5b4c3d2e1f0",
                None,
            ),
            set_refresh("abc", Some(" Electron ")),
            clear_none,
            clear_strict,
            set_media("eyJhbGciOiJIUzI1NiJ9.e30.sig-_"),
            clear_media(),
        ];
        assert_eq!(go, ours);
    }

    #[test]
    fn only_native_shells_get_same_site_none() {
        assert_eq!(refresh_same_site(Some("capacitor")), SameSite::None);
        assert_eq!(refresh_same_site(Some("CAPACITOR\t")), SameSite::None);
        assert_eq!(refresh_same_site(Some("tauri")), SameSite::Strict);
        assert_eq!(refresh_same_site(Some("")), SameSite::Strict);
        assert_eq!(refresh_same_site(None), SameSite::Strict);
    }
}
