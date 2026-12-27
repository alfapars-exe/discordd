//! The relay's cookie jar. It holds the login's refresh token, so it is
//! encrypted at rest with Windows DPAPI and its values are never logged.
//!
//! Host-only by design: the default server is a subdomain of `hf.space`,
//! shared with other people's apps, so a cookie for a parent domain is
//! refused. HiChat's server sets no Domain.
use cookie::{Cookie, Expiration};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use url::Url;

use crate::dpapi;
use crate::files::write_atomic;
use crate::upstream::is_loopback;

/// The one cookie the page's own `<img>` and `<video>` requests need: they go
/// straight to the server and cannot use this jar.
pub const MEDIA_COOKIE: &str = "hichat_media";
pub const MEDIA_PATH: &str = "/api/uploads";

const PURPOSE: &[u8] = b"hichat desktop cookie jar v1";
const MAX_COOKIES: usize = 300;
const MAX_COOKIE_BYTES: usize = 4096;

#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Stored {
    pub host: String,
    pub name: String,
    pub value: String,
    pub path: String,
    /// Unix seconds; None ends with the process, as in a browser.
    pub expires: Option<i64>,
    pub secure: bool,
}

/// Leaves the value out, so that no log line can contain it.
impl std::fmt::Debug for Stored {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "cookie {} for {}{}", self.name, self.host, self.path)
    }
}

/// What must happen to the browser's copy of the media cookie.
#[derive(Debug, Clone, PartialEq)]
pub enum Mirror {
    Set(Stored),
    Delete { host: String },
}

fn trustworthy(url: &Url) -> bool {
    url.scheme() == "https" || is_loopback(url)
}

/// RFC 6265 section 5.1.4.
fn default_path(url: &Url) -> String {
    match url.path().rfind('/') {
        Some(at) if at > 0 => url.path()[..at].into(),
        _ => "/".into(),
    }
}

fn path_matches(request: &str, cookie: &str) -> bool {
    request
        .strip_prefix(cookie)
        .is_some_and(|rest| rest.is_empty() || cookie.ends_with('/') || rest.starts_with('/'))
}

#[derive(Default)]
struct Contents(Vec<Stored>);

impl Contents {
    fn store(&mut self, url: &Url, header: &str, now: i64) -> Option<Vec<Mirror>> {
        let parsed = Cookie::parse(header).ok()?;
        let host = url.host_str()?;
        if parsed.name().is_empty()
            || parsed.name().len() + parsed.value().len() > MAX_COOKIE_BYTES
            || parsed
                .domain()
                .is_some_and(|d| !d.eq_ignore_ascii_case(host))
            || (parsed.secure() == Some(true) && !trustworthy(url))
        {
            return None;
        }
        let path = parsed
            .path()
            .filter(|path| path.starts_with('/'))
            .map_or_else(|| default_path(url), str::to_owned);
        // Max-Age wins over Expires.
        let expires = match (parsed.max_age(), parsed.expires()) {
            (Some(age), _) => Some(now.saturating_add(age.whole_seconds())),
            (None, Some(Expiration::DateTime(at))) => Some(at.unix_timestamp()),
            _ => None,
        };
        let cookie = Stored {
            host: host.into(),
            name: parsed.name().into(),
            value: parsed.value().into(),
            path,
            expires,
            secure: parsed.secure() == Some(true),
        };
        self.0.retain(|old| {
            (&old.host, &old.name, &old.path) != (&cookie.host, &cookie.name, &cookie.path)
        });
        let alive = expires.is_none_or(|at| at > now);
        let mut mirror = Vec::new();
        if cookie.name == MEDIA_COOKIE && cookie.path == MEDIA_PATH {
            mirror.push(if alive {
                Mirror::Set(cookie.clone())
            } else {
                Mirror::Delete {
                    host: cookie.host.clone(),
                }
            });
        }
        if alive {
            if self.0.len() >= MAX_COOKIES {
                self.0.remove(0);
            }
            self.0.push(cookie);
        }
        Some(mirror)
    }

    fn header(&self, url: &Url, now: i64) -> Option<String> {
        let host = url.host_str()?;
        let mut matching: Vec<&Stored> = self
            .0
            .iter()
            .filter(|c| {
                c.host == host
                    && c.expires.is_none_or(|at| at > now)
                    && path_matches(url.path(), &c.path)
                    && (!c.secure || trustworthy(url))
            })
            .collect();
        matching.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        let pairs: Vec<String> = matching
            .iter()
            .map(|c| format!("{}={}", c.name, c.value))
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}

pub struct Jar {
    path: PathBuf,
    contents: Mutex<Contents>,
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Jar {
    /// A file that cannot be read or decrypted (another Windows account, or
    /// damage) means signed out, never a failed start.
    pub fn open(path: PathBuf) -> Self {
        let contents = match read(&path) {
            Ok(contents) => contents,
            Err(error) => {
                eprintln!("[cookies] starting with an empty jar: {error}");
                Contents::default()
            }
        };
        Self {
            path,
            contents: Mutex::new(contents),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Contents> {
        self.contents.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn header(&self, url: &Url) -> Option<String> {
        self.lock().header(url, unix_now())
    }

    /// Stores a response's cookies and writes the file before returning: the
    /// server has already retired the token this one replaces.
    pub fn store<'a>(&self, url: &Url, headers: impl Iterator<Item = &'a str>) -> Vec<Mirror> {
        let now = unix_now();
        let mut contents = self.lock();
        let mut mirror = Vec::new();
        let mut changed = false;
        for header in headers {
            if let Some(more) = contents.store(url, header, now) {
                mirror.extend(more);
                changed = true;
            }
        }
        if changed && let Err(error) = write(&self.path, &contents, now) {
            eprintln!("[cookies] the login will not survive a restart: {error}");
        }
        mirror
    }

    /// The media cookies the browser should hold when the app starts.
    pub fn media(&self) -> Vec<Stored> {
        let now = unix_now();
        self.lock()
            .0
            .iter()
            .filter(|c| c.name == MEDIA_COOKIE && c.path == MEDIA_PATH)
            .filter(|c| c.expires.is_none_or(|at| at > now))
            .cloned()
            .collect()
    }

    pub fn flush(&self) -> Result<(), String> {
        write(&self.path, &self.lock(), unix_now())
    }
}

fn read(path: &Path) -> Result<Contents, String> {
    let sealed = match std::fs::read(path) {
        Ok(sealed) => sealed,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(Contents::default());
        }
        Err(error) => return Err(error.to_string()),
    };
    let plain = dpapi::unprotect(PURPOSE, &sealed)?;
    // Not the parser's message: it can quote the text.
    let cookies = serde_json::from_slice(&plain).map_err(|_| "unreadable content")?;
    Ok(Contents(cookies))
}

/// A jar with exactly these, for the first start after Electron.
pub fn write_new(path: &Path, cookies: Vec<Stored>) -> Result<(), String> {
    write(path, &Contents(cookies), unix_now())
}

fn write(path: &Path, contents: &Contents, now: i64) -> Result<(), String> {
    let lasting: Vec<&Stored> = contents
        .0
        .iter()
        .filter(|c| c.expires.is_some_and(|at| at > now))
        .collect();
    let plain = serde_json::to_vec(&lasting).map_err(|e| e.to_string())?;
    write_atomic(path, &dpapi::protect(PURPOSE, &plain)?).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    const NOW: i64 = 1_800_000_000;

    fn url(raw: &str) -> Url {
        Url::parse(raw).expect("url")
    }

    fn login() -> Url {
        url("https://a.hf.space/api/auth/login")
    }

    const REFRESH: &str =
        "hichat_refresh=secret; Path=/api/auth; Max-Age=2592000; HttpOnly; Secure; SameSite=None";

    #[test]
    fn a_cookie_goes_back_to_its_host_and_path_only() {
        let mut jar = Contents::default();
        jar.store(&login(), REFRESH, NOW).expect("stored");
        let sent = |raw: &str| jar.header(&url(raw), NOW);
        assert_eq!(
            sent("https://a.hf.space/api/auth/refresh").as_deref(),
            Some("hichat_refresh=secret")
        );
        assert_eq!(
            sent("https://a.hf.space/api/auth").as_deref(),
            Some("hichat_refresh=secret")
        );
        for raw in [
            "https://a.hf.space/api/authority",
            "https://a.hf.space/api/users/me",
            "https://b.hf.space/api/auth/refresh",
            "https://hf.space/api/auth/refresh",
            "https://x.a.hf.space/api/auth/refresh",
            "http://a.hf.space/api/auth/refresh",
        ] {
            assert_eq!(sent(raw), None, "{raw}");
        }
        assert_eq!(jar.header(&login(), NOW + 2_592_000), None);
    }

    #[test]
    fn a_parent_domain_is_refused() {
        let mut jar = Contents::default();
        for domain in ["hf.space", ".hf.space", "b.hf.space", "evil.example"] {
            let header = format!("x=1; Domain={domain}; Path=/; Max-Age=60");
            assert_eq!(jar.store(&login(), &header, NOW), None, "{domain}");
        }
        assert!(
            jar.store(&login(), "x=1; Domain=a.hf.space; Path=/", NOW)
                .is_some()
        );
    }

    #[test]
    fn rotation_replaces_and_logout_deletes() {
        let mut jar = Contents::default();
        jar.store(&login(), REFRESH, NOW);
        jar.store(&login(), &REFRESH.replace("secret", "second"), NOW);
        assert_eq!(
            jar.header(&login(), NOW).as_deref(),
            Some("hichat_refresh=second")
        );
        jar.store(
            &login(),
            "hichat_refresh=; Path=/api/auth; Max-Age=0; Secure",
            NOW,
        );
        assert_eq!(jar.header(&login(), NOW), None);
        jar.store(&login(), REFRESH, NOW);
        let gone = "hichat_refresh=; Path=/api/auth; Expires=Thu, 01 Jan 1970 00:00:00 GMT";
        jar.store(&login(), gone, NOW);
        assert!(jar.0.is_empty());
    }

    #[test]
    fn default_path_and_order() {
        let mut jar = Contents::default();
        jar.store(&login(), "a=1", NOW);
        jar.store(&login(), "b=2; Path=/api/auth/login", NOW);
        jar.store(&login(), "c=3; Path=/", NOW);
        assert_eq!(jar.0[0].path, "/api/auth");
        assert_eq!(jar.header(&login(), NOW).as_deref(), Some("b=2; a=1; c=3"));
    }

    #[test]
    fn a_secure_cookie_needs_https_or_loopback() {
        let mut jar = Contents::default();
        assert!(
            jar.store(&url("http://chat.example/api/auth"), REFRESH, NOW)
                .is_none()
        );
        assert!(
            jar.store(&url("http://127.0.0.1:9/api/auth/x"), REFRESH, NOW)
                .is_some()
        );
    }

    #[test]
    fn only_the_media_cookie_is_mirrored() {
        let mut jar = Contents::default();
        assert_eq!(jar.store(&login(), REFRESH, NOW), Some(vec![]));
        let media = "hichat_media=m; Path=/api/uploads; Max-Age=60; HttpOnly; Secure";
        assert_eq!(
            jar.store(&login(), media, NOW),
            Some(vec![Mirror::Set(Stored {
                host: "a.hf.space".into(),
                name: MEDIA_COOKIE.into(),
                value: "m".into(),
                path: MEDIA_PATH.into(),
                expires: Some(NOW + 60),
                secure: true,
            })])
        );
        let gone = "hichat_media=; Path=/api/uploads; Max-Age=0";
        assert_eq!(
            jar.store(&login(), gone, NOW),
            Some(vec![Mirror::Delete {
                host: "a.hf.space".into()
            }])
        );
        assert_eq!(
            jar.store(&login(), "hichat_media=m; Path=/", NOW),
            Some(vec![])
        );
    }

    #[test]
    fn the_file_is_encrypted_and_survives_a_restart() {
        let dir = test_dir("jar");
        let path = dir.join("session.bin");
        let jar = Jar::open(path.clone());
        jar.store(&login(), [REFRESH, "session_only=1; Path=/"].into_iter());
        let raw = std::fs::read(&path).expect("file");
        for needle in ["secret", "hichat_refresh", "hf.space"] {
            assert!(
                !raw.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{needle}"
            );
        }
        assert!(
            jar.header(&login())
                .is_some_and(|h| h.contains("session_only"))
        );
        let again = Jar::open(path.clone());
        assert_eq!(
            again.header(&login()).as_deref(),
            Some("hichat_refresh=secret")
        );

        std::fs::write(&path, b"damaged").expect("write");
        assert_eq!(Jar::open(path).header(&login()), None);
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn debug_output_has_no_value() {
        let mut jar = Contents::default();
        jar.store(&login(), REFRESH, NOW);
        assert!(!format!("{:?}", jar.0[0]).contains("secret"));
    }
}
