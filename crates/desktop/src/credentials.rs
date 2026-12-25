//! "Remember me": one login, encrypted with DPAPI, and the sign-in with it.
//! Port of electron/credentials.ts, credential-login.ts and credential-ipc.ts.
//!
//! The page learns the name only. A long-lived password in the page would be
//! worth an account to any script injected there; this process sends it to the
//! server itself, and to no server but the one it was saved for.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;
use tauri::{State, WebviewWindow};
use url::Url;

use crate::commands::{Answer, trusted};
use crate::files::write_atomic;
use crate::relay::{Relay, Request, Response};
use crate::upstream::{ALLOW_LOOPBACK, UPSTREAM_HEADER, sanitize_origin};
use crate::window::MAIN;
use crate::{Shell, dpapi, validate, webview};

const PURPOSE: &[u8] = b"hichat desktop saved login v1";
const MAX_USERNAME: usize = 512;
const MAX_PASSWORD: usize = 4096;
const NONE_SAVED: &str = "no-saved-credentials";

/// Without Debug on purpose: no log line can contain it.
#[derive(Serialize, Deserialize)]
struct Credentials {
    username: String,
    password: String,
    origin: String,
}

fn check(
    username: &Value,
    password: &Value,
    origin: &Value,
    allow_loopback: bool,
) -> Answer<Credentials> {
    let username = validate::string(username, "username", MAX_USERNAME)?;
    let password = validate::string(password, "password", MAX_PASSWORD)?;
    let origin = origin
        .as_str()
        .and_then(|raw| sanitize_origin(raw, allow_loopback))
        .ok_or("Invalid credential origin")?;
    Ok(Credentials {
        username: username.into(),
        password: password.into(),
        origin,
    })
}

fn save(path: &Path, credentials: &Credentials) -> Answer<()> {
    let plain = serde_json::to_vec(credentials).map_err(|_| "The login could not be encrypted")?;
    let sealed = dpapi::protect(PURPOSE, &plain)
        .map_err(|e| format!("The login could not be encrypted: {e}"))?;
    write_atomic(path, &sealed).map_err(|e| format!("The login could not be saved: {e}"))
}

/// The login Electron remembered, checked like one from the page.
pub fn take_over(path: &Path, login: &Value) -> Answer<()> {
    let field = |name: &str| &login[name];
    let (name, password) = (field("username"), field("password"));
    save(
        path,
        &check(name, password, field("origin"), ALLOW_LOOPBACK)?,
    )
}

/// A missing, damaged or foreign file means that nothing is remembered.
fn load(path: &Path) -> Option<Credentials> {
    let sealed = std::fs::read(path).ok()?;
    let plain = dpapi::unprotect(PURPOSE, &sealed).ok()?;
    serde_json::from_slice(&plain).ok()
}

fn clear(path: &Path) -> Answer<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("The saved login could not be removed: {error}"))
        }
        _ => Ok(()),
    }
}

async fn login(
    relay: &Relay,
    saved: Option<Credentials>,
    upstream: &Value,
    allow_loopback: bool,
    user_agent: String,
) -> Answer<Response> {
    let saved = saved.ok_or(NONE_SAVED)?;
    let origin = upstream
        .as_str()
        .and_then(|raw| sanitize_origin(raw, allow_loopback))
        .filter(|origin| *origin == saved.origin)
        .ok_or(NONE_SAVED)?;
    let body = json!({ "username": saved.username, "password": saved.password });
    drop(saved);
    let request = Request {
        url: Url::parse("app://hichat/api/auth/login").map_err(|e| e.to_string())?,
        method: "POST".into(),
        // As the page's own sign-in is sent.
        headers: vec![
            (UPSTREAM_HEADER.into(), origin),
            ("content-type".into(), "application/json".into()),
            ("x-hichat-client".into(), "electron".into()),
            ("user-agent".into(), user_agent),
        ],
        body: body.to_string().into_bytes(),
    };
    relay.send(MAIN, request).await
}

/// All the page gets: an answer that is not JSON counts as a failed login.
fn outcome(response: &Response) -> Value {
    json!({
        "status": response.status,
        "body": serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null),
    })
}

#[tauri::command]
pub fn save_credentials(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    username: Value,
    password: Value,
    origin: Value,
) -> Answer<()> {
    trusted(&window)?;
    let credentials = check(&username, &password, &origin, ALLOW_LOOPBACK)?;
    save(&shell.identity.credentials, &credentials)
}

#[tauri::command]
pub fn load_credentials(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<Value> {
    trusted(&window)?;
    let saved = load(&shell.identity.credentials);
    Ok(saved.map_or(Value::Null, |saved| json!({ "username": saved.username })))
}

#[tauri::command]
pub async fn login_with_saved_credentials(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    origin: Value,
) -> Answer<Value> {
    trusted(&window)?;
    let user_agent = webview::user_agent(&window).await?;
    let saved = load(&shell.identity.credentials);
    let mut response = login(&shell.relay, saved, &origin, ALLOW_LOOPBACK, user_agent).await?;
    // First, so that the images the page asks for next have their cookie.
    let mirror = std::mem::take(&mut response.mirror);
    if let Err(error) = webview::mirror_cookies(&window, mirror).await {
        eprintln!("[credentials] the media cookie was not set: {error}");
    }
    Ok(outcome(&response))
}

#[tauri::command]
pub fn clear_credentials(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<()> {
    trusted(&window)?;
    clear(&shell.identity.credentials)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cookies::{Jar, Mirror};
    use crate::files::test_dir;
    use crate::leases::Leases;
    use std::sync::Arc;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    const PASSWORD: &str = "fixture-pass \"ğ\"";

    fn saved(origin: &str) -> Option<Credentials> {
        Some(Credentials {
            username: "ada".into(),
            password: PASSWORD.into(),
            origin: origin.into(),
        })
    }

    fn relay(dir: &Path) -> Relay {
        crate::relay::install_tls_provider();
        let jar = Arc::new(Jar::open(dir.join("session.bin")));
        Relay::new(jar, Leases::default(), true).expect("relay")
    }

    async fn server() -> (TcpListener, String) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let origin = format!("http://{}", listener.local_addr().expect("address"));
        (listener, origin)
    }

    /// Answers one request and returns it whole.
    async fn answer(listener: &TcpListener, response: &str) -> String {
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut seen = Vec::new();
        let mut buffer = [0; 4096];
        while !seen.ends_with(b"}") {
            let read = socket.read(&mut buffer).await.expect("read");
            assert!(read > 0, "connection closed early");
            seen.extend_from_slice(&buffer[..read]);
        }
        socket.write_all(response.as_bytes()).await.expect("write");
        String::from_utf8(seen).expect("text")
    }

    async fn nobody_connects(listener: &TcpListener) {
        let waited = tokio::time::timeout(Duration::from_millis(100), listener.accept()).await;
        assert!(waited.is_err(), "a request reached the server");
    }

    #[test]
    fn fields_are_bounded_and_the_origin_is_reduced() {
        let origin = json!("https://example.test");
        for (username, password, origin) in [
            (json!(null), json!("p"), &origin),
            (json!("u".repeat(513)), json!("p"), &origin),
            (json!("u"), json!({}), &origin),
            (json!("u"), json!("p".repeat(4097)), &origin),
            (json!("u"), json!("p"), &json!(null)),
            (
                json!("u"),
                json!("p"),
                &json!("https://user:pw@example.test"),
            ),
            (json!("u"), json!("p"), &json!("javascript:alert(1)")),
            (json!("u"), json!("p"), &json!("http://127.0.0.1:1")),
        ] {
            assert!(check(&username, &password, origin, false).is_err());
        }
        let ok = check(
            &json!("u".repeat(512)),
            &json!("p".repeat(4096)),
            &json!("https://EXAMPLE.test/path"),
            false,
        );
        let ok = ok.unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(ok.origin, "https://example.test");
        assert_eq!((ok.username.len(), ok.password.len()), (512, 4096));
    }

    #[test]
    fn the_file_is_encrypted_and_only_for_this_purpose() {
        let dir = test_dir("credentials");
        let path = dir.join("credentials.bin");
        assert!(load(&path).is_none());
        clear(&path).expect("nothing to clear is fine");
        save(&path, &saved("https://example.test").expect("saved")).expect("save");
        let sealed = std::fs::read(&path).expect("file");
        for secret in ["ada", "fixture-pass", "example.test"] {
            let found = sealed.windows(secret.len()).any(|w| w == secret.as_bytes());
            assert!(!found, "{secret} is readable");
        }
        let back = load(&path).expect("credentials");
        assert_eq!((&*back.username, &*back.password), ("ada", PASSWORD));
        assert_eq!(back.origin, "https://example.test");

        let foreign = dpapi::protect(b"something else", b"{}").expect("protect");
        for content in [&b"damaged"[..], &foreign] {
            std::fs::write(&path, content).expect("write");
            assert!(load(&path).is_none());
        }
        // A record without an origin needs one manual login.
        let old = dpapi::protect(PURPOSE, br#"{"username":"a","password":"b"}"#);
        std::fs::write(&path, old.expect("protect")).expect("write");
        assert!(load(&path).is_none());
        clear(&path).expect("clear");
        assert!(!path.exists());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[tokio::test]
    async fn the_password_goes_to_the_server_and_nowhere_else() {
        let dir = test_dir("credentials");
        let relay = relay(&dir);
        let (listener, origin) = server().await;
        let body = r#"{"success":true,"data":{"access_token":"a"}}"#;
        let reply = format!(
            "HTTP/1.1 200 OK\r\nSet-Cookie: hichat_media=m; Path=/api/uploads; Max-Age=60; Secure\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let upstream = json!(format!("{origin}/ignored?x=1"));
        let (response, seen) = tokio::join!(
            login(&relay, saved(&origin), &upstream, true, "agent".into()),
            answer(&listener, &reply)
        );
        let response = response.expect("response");
        assert!(
            seen.starts_with("POST /api/auth/login HTTP/1.1\r\n"),
            "{seen}"
        );
        assert!(seen.contains("x-hichat-client: electron") && seen.contains("user-agent: agent"));
        let (_, sent) = seen.split_once("\r\n\r\n").expect("body");
        let sent: Value = serde_json::from_str(sent).expect("json");
        assert_eq!(sent, json!({ "username": "ada", "password": PASSWORD }));
        assert!(matches!(&response.mirror[..], [Mirror::Set(c)] if c.value == "m"));
        let outcome = outcome(&response);
        assert_eq!(
            outcome,
            json!({ "status": 200, "body": { "success": true, "data": { "access_token": "a" } } })
        );
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[tokio::test]
    async fn only_the_saved_origin_may_be_used() {
        let dir = test_dir("credentials");
        let relay = relay(&dir);
        let (listener, origin) = server().await;
        let agent = String::new;
        let here = json!(origin);
        for (stored, upstream, loopback) in [
            (None, here.clone(), true),
            (saved("https://original.example"), here.clone(), true),
            (saved(&origin), here.clone(), false),
            (saved(&origin), json!("https://other.example"), true),
            (saved(&origin), json!("http://evil.test"), true),
            (saved(&origin), json!("not-a-url"), true),
            (saved(&origin), json!(""), true),
            (saved(&origin), json!(null), true),
        ] {
            let result = login(&relay, stored, &upstream, loopback, agent()).await;
            assert_eq!(result.map(|r| r.status).unwrap_err(), NONE_SAVED);
        }
        nobody_connects(&listener).await;
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[tokio::test]
    async fn a_redirect_does_not_carry_the_password_on() {
        let dir = test_dir("credentials");
        let relay = relay(&dir);
        let ((listener, origin), (second, elsewhere)) = (server().await, server().await);
        let reply = format!(
            "HTTP/1.1 307 Moved\r\nLocation: {elsewhere}/steal\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
        );
        let upstream = json!(origin);
        let (response, _) = tokio::join!(
            login(&relay, saved(&origin), &upstream, true, String::new()),
            answer(&listener, &reply)
        );
        assert_eq!(response.unwrap_err(), "redirect refused");
        nobody_connects(&second).await;
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn an_answer_that_is_not_json_is_a_failed_login() {
        let response = Response {
            status: 502,
            reason: String::new(),
            headers: Vec::new(),
            body: b"<html>502</html>".to_vec(),
            mirror: Vec::new(),
        };
        assert_eq!(outcome(&response), json!({ "status": 502, "body": null }));
    }
}
