//! E-mail (pkg/email, services/email_delivery.go, the e-mail repositories
//! and handlers): the Resend sender with Go's templates, the delivery queue
//! worker, unsubscribe links and pages, admin campaigns and the friend
//! anniversary job.
//!
//! The provider is configured exactly as configuredEmailProvider does it:
//! RESEND_API_KEY, RESEND_FROM and APP_URL all non-empty, else e-mail is
//! off. RESEND_BASE_URL (resend-go's own override) points the client at
//! another API root.

pub mod anniversary;
pub mod delivery;
mod godecode;
pub mod recovery;
pub mod resend;
#[rustfmt::skip] // generated from pkg/email (Go's raw string templates)
mod templates;
pub mod unsubscribe;

use crate::goresp::json_string;
use crate::ratelimit::LoginRateLimiter;
use resend::SendError;
use sqlx::PgPool;
use std::sync::Arc;
use std::time::Duration;

/// The e-mail domain the handlers and the auth flows reach.
pub struct Email {
    pub pool: PgPool,
    /// None when e-mail is not configured.
    pub sender: Option<Arc<Sender>>,
    /// limiters.EmailUnsubscribe: 20 per 5 minutes per IP.
    pub unsubscribe_limiter: LoginRateLimiter,
}

impl Email {
    pub fn new(pool: PgPool, sender: Option<Arc<Sender>>) -> Email {
        Email {
            pool,
            sender,
            unsubscribe_limiter: LoginRateLimiter::new(20, Duration::from_secs(300)),
        }
    }

    pub fn sweep(&self) {
        self.unsubscribe_limiter.cleanup();
    }
}

pub const CATEGORIES: [&str; 5] = [
    "communication",
    "social",
    "announcements",
    "tips",
    "recommendations",
];

pub fn valid_category(c: &str) -> bool {
    CATEGORIES.contains(&c)
}

/// The configured provider (resendSender).
pub struct Sender {
    client: resend::Client,
    from_email: String,
    app_url: String,
}

/// A prepared category e-mail (models.EmailDeliveryPayload).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Payload {
    pub from: String,
    pub to: String,
    pub subject: String,
    pub html: String,
}

impl Payload {
    /// json.Marshal(models.EmailDeliveryPayload).
    pub fn to_json(&self) -> String {
        format!(
            "{{\"from\":{},\"to\":{},\"subject\":{},\"html\":{}}}",
            json_string(&self.from),
            json_string(&self.to),
            json_string(&self.subject),
            json_string(&self.html)
        )
    }
}

/// A resend.SendEmailRequest as json.Encoder writes it.
fn request_json(from: &str, to: &str, subject: &str, html: &str, text: &str) -> String {
    let mut s = format!(
        "{{\"from\":{},\"to\":[{}],\"subject\":{}",
        json_string(from),
        json_string(to),
        json_string(subject)
    );
    if !html.is_empty() {
        s.push_str(",\"html\":");
        s.push_str(&json_string(html));
    }
    if !text.is_empty() {
        s.push_str(",\"text\":");
        s.push_str(&json_string(text));
    }
    s.push_str("}\n");
    s
}

impl Sender {
    /// configuredEmailProvider: None (e-mail off) unless all three are set.
    pub fn from_env(env: impl Fn(&str) -> Option<String>) -> Option<Sender> {
        let key = env("RESEND_API_KEY").unwrap_or_default();
        let from = env("RESEND_FROM").unwrap_or_default();
        let app = env("APP_URL").unwrap_or_default();
        if key.is_empty() || from.is_empty() || app.is_empty() {
            crate::logx::Rec::info(
                "boot",
                "email service disabled (RESEND_API_KEY, RESEND_FROM or APP_URL not set)",
            )
            .log();
            return None;
        }
        let base = env("RESEND_BASE_URL").unwrap_or_else(|| "https://api.resend.com/".into());
        crate::logx::Rec::info("boot", "email service enabled")
            .str("from", &from)
            .log();
        Some(Sender {
            client: resend::Client::new(&key, &base),
            from_email: from,
            app_url: app,
        })
    }

    pub fn app_url(&self) -> &str {
        &self.app_url
    }

    /// CategoryFrom.
    pub fn category_from(&self) -> String {
        format!("HiChat <{}>", self.from_email)
    }

    fn mqvi_from(&self) -> String {
        format!("mqvi <{}>", self.from_email)
    }

    /// SendPreparedCategoryEmail: the provider id, or an error when none came
    /// back.
    pub async fn send_prepared(
        &self,
        key: &str,
        p: &Payload,
        timeout: Duration,
    ) -> Result<String, SendError> {
        let body = request_json(&p.from, &p.to, &p.subject, &p.html, "");
        let id = self
            .client
            .send(body, Some(key.to_string()), timeout)
            .await?;
        if id.is_empty() {
            return Err(SendError::Failed("category delivery unconfirmed".into()));
        }
        Ok(id)
    }

    /// SendPasswordReset.
    pub async fn send_password_reset(&self, to: &str, token: &str) -> Result<(), SendError> {
        let link = html_escape(&format!(
            "{}/reset-password?token={}",
            self.app_url.trim_end_matches('/'),
            query_escape(token)
        ));
        let body = sprintf(templates::PASSWORD_RESET, &[&link, &link, &link]);
        let req = request_json(
            &self.mqvi_from(),
            to,
            "Reset Your Password — mqvi",
            &body,
            "",
        );
        let id = self.client.send(req, None, resend::CLIENT_TIMEOUT).await?;
        if id.is_empty() {
            return Err(SendError::Failed(
                "password reset email delivery was not confirmed".into(),
            ));
        }
        Ok(())
    }

    /// SendEmailVerification.
    pub async fn send_verification(&self, to: &str, token: &str) -> Result<(), SendError> {
        let link = verification_link(&self.app_url, token)
            .ok_or_else(|| SendError::Failed("invalid verification app URL".into()))?;
        let body = sprintf(templates::VERIFICATION, &[&html_escape(&link)]);
        let req = request_json(
            &self.category_from(),
            to,
            "Verify email / E-posta doğrulama — HiChat",
            &body,
            "",
        );
        let id = self.client.send(req, None, resend::CLIENT_TIMEOUT).await?;
        if id.is_empty() {
            return Err(SendError::Failed(
                "verification delivery was not confirmed".into(),
            ));
        }
        Ok(())
    }

    /// SendPlatformBanNotification (for the admin domain).
    pub async fn send_platform_ban(&self, to: &str, reason: &str) -> Result<(), SendError> {
        let body = sprintf(templates::PLATFORM_BAN, &[&html_escape(reason)]);
        let req = request_json(
            &self.mqvi_from(),
            to,
            "Your Account Has Been Suspended — mqvi",
            &body,
            "",
        );
        self.client
            .send(req, None, resend::CLIENT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(|e| wrap("failed to send platform ban notification", e))
    }

    /// SendAccountDeleteNotification (for the admin domain).
    #[allow(dead_code)]
    pub async fn send_account_delete(&self, to: &str, reason: &str) -> Result<(), SendError> {
        let body = sprintf(templates::ACCOUNT_DELETE, &[&html_escape(reason)]);
        let req = request_json(
            &self.mqvi_from(),
            to,
            "Your Account Has Been Deleted — mqvi",
            &body,
            "",
        );
        self.client
            .send(req, None, resend::CLIENT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(|e| wrap("failed to send account delete notification", e))
    }

    /// SendServerDeleteNotification (for the admin domain).
    #[allow(dead_code)]
    pub async fn send_server_delete(
        &self,
        to: &str,
        server_name: &str,
        reason: &str,
    ) -> Result<(), SendError> {
        let body = sprintf(
            templates::SERVER_DELETE,
            &[&html_escape(server_name), &html_escape(reason)],
        );
        let req = request_json(
            &self.mqvi_from(),
            to,
            "Your Server Has Been Deleted — mqvi",
            &body,
            "",
        );
        self.client
            .send(req, None, resend::CLIENT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(|e| wrap("failed to send server delete notification", e))
    }

    /// SendDiagnosticsReport (for the diagnostics domain): a text body and
    /// the bundle as resend-go writes an attachment (a JSON array of bytes).
    #[allow(dead_code)]
    /// SendDiagnosticsReport's error when the caller's context was
    /// cancelled under the send (DiagnosticsHandler.Stop).
    pub fn diagnostics_canceled_text(&self) -> String {
        format!(
            "failed to send diagnostics report: {}",
            self.client.canceled_text()
        )
    }

    pub async fn send_diagnostics(
        &self,
        to: &str,
        reporter: &str,
        description: &str,
        filename: &str,
        attachment: &[u8],
        deadline: std::time::Instant,
    ) -> Result<(), SendError> {
        let text = format!(
            "Yeni tanılama raporu.\n\nBildiren: {reporter}\n\nAçıklama:\n{description}\n\n(Log paketi ektedir.)\n"
        );
        let mut req = request_json(
            &self.category_from(),
            to,
            &format!("[HiChat Tanılama] {reporter}"),
            "",
            &text,
        );
        req.pop(); // "\n"
        req.pop(); // "}"
        let mut att = String::from("{");
        if !attachment.is_empty() {
            let bytes: Vec<String> = attachment.iter().map(|b| b.to_string()).collect();
            att.push_str(&format!("\"content\":[{}]", bytes.join(",")));
        }
        if !filename.is_empty() {
            if att.len() > 1 {
                att.push(',');
            }
            att.push_str(&format!("\"filename\":{}", json_string(filename)));
        }
        att.push('}');
        req.push_str(&format!(",\"attachments\":[{att}]}}\n"));
        self.client
            .send_until(req, None, Some(deadline))
            .await
            .map(|_| ())
            .map_err(|e| match e {
                SendError::Failed(t) => {
                    SendError::Failed(format!("failed to send diagnostics report: {t}"))
                }
                other => other,
            })
    }
}

/// `fmt.Errorf("<context>: %w", err)` around a send error, as the three
/// admin notices wrap what resend-go returns. The result is only ever
/// logged, so the immutable-payload sentinel is kept as its text.
fn wrap(context: &str, e: SendError) -> SendError {
    SendError::Failed(format!("{context}: {}", e.text()))
}

/// fmt.Sprintf for the templates: `%s` verbs in order, `%%` a percent sign.
fn sprintf(template: &str, args: &[&str]) -> String {
    let mut out = String::with_capacity(template.len() + 256);
    let mut args = args.iter();
    let mut rest = template;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        if let Some(t) = tail.strip_prefix('%') {
            out.push('%');
            rest = t;
        } else if let Some(t) = tail.strip_prefix('s') {
            out.push_str(args.next().copied().unwrap_or("%!s(MISSING)"));
            rest = t;
        } else {
            out.push('%');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

/// html.EscapeString.
pub fn html_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            _ => out.push(c),
        }
    }
    out
}

/// url.QueryEscape.
pub fn query_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// The parts of a net/url URL the e-mail code inspects.
#[derive(Debug, Default)]
struct Url {
    scheme: String,
    opaque: bool,
    user: bool,
    /// The authority host[:port] as written.
    host: String,
    path: String,
    raw_query: String,
    force_query: bool,
    fragment: Option<String>,
}

fn unhex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn unescape(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let h = unhex(*b.get(i + 1)?)?;
            let l = unhex(*b.get(i + 2)?)?;
            out.push(h << 4 | l);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// url.Parse for the absolute http(s) forms an operator writes in APP_URL.
fn parse_url(raw: &str) -> Option<Url> {
    if raw.bytes().any(|c| c < 0x20 || c == 0x7f) {
        return None;
    }
    let mut u = Url::default();
    let (rest, frag) = match raw.split_once('#') {
        Some((r, f)) => (r, Some(unescape(f)?)),
        None => (raw, None),
    };
    u.fragment = frag;
    // getScheme.
    let mut rest = rest;
    if let Some(i) = rest.find(':') {
        let s = &rest[..i];
        let ok = !s.is_empty()
            && s.as_bytes()[0].is_ascii_alphabetic()
            && s.bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'));
        if ok {
            u.scheme = s.to_ascii_lowercase();
            rest = &rest[i + 1..];
        } else if s
            .bytes()
            .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')))
        {
            // Not a scheme at all: a relative reference.
        } else {
            return None;
        }
    }
    if rest.ends_with('?') && rest.matches('?').count() == 1 {
        u.force_query = true;
        rest = &rest[..rest.len() - 1];
    } else if let Some((r, q)) = rest.split_once('?') {
        u.raw_query = q.to_string();
        rest = r;
    }
    if !rest.starts_with('/') && !u.scheme.is_empty() {
        u.opaque = true;
        return Some(u);
    }
    if let Some(auth) = rest.strip_prefix("//") {
        let end = auth.find('/').unwrap_or(auth.len());
        let authority = &auth[..end];
        let host = match authority.rfind('@') {
            Some(i) => {
                u.user = true;
                &authority[i + 1..]
            }
            None => authority,
        };
        u.host = unescape(host)?;
        rest = &auth[end..];
    }
    u.path = unescape(rest)?;
    Some(u)
}

/// URL.Hostname.
fn hostname(host: &str) -> &str {
    if let Some(v6) = host.strip_prefix('[') {
        return v6.split(']').next().unwrap_or("");
    }
    host.rsplit_once(':').map_or(host, |(h, _)| h)
}

/// The path as URL.EscapedPath writes it (no RawPath).
fn escape_path(p: &str) -> String {
    let mut out = String::new();
    for b in p.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_'
                    | b'.'
                    | b'~'
                    | b'$'
                    | b'&'
                    | b'+'
                    | b','
                    | b'/'
                    | b':'
                    | b';'
                    | b'='
                    | b'@'
            )
        {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// verificationLink: `<app>/verify-email#token=<token>`, https or loopback
/// http only.
pub fn verification_link(app_url: &str, token: &str) -> Option<String> {
    let u = parse_url(app_url)?;
    if u.host.is_empty()
        || u.user
        || !u.raw_query.is_empty()
        || u.fragment.as_deref().is_some_and(|f| !f.is_empty())
    {
        return None;
    }
    let h = hostname(&u.host);
    if u.scheme != "https"
        && (u.scheme != "http" || !matches!(h, "localhost" | "127.0.0.1" | "::1"))
    {
        return None;
    }
    let path = format!("{}/verify-email", u.path.trim_end_matches('/'));
    let mut out = format!("{}://{}{}", u.scheme, u.host, escape_path(&path));
    if u.force_query {
        out.push('?');
    }
    out.push_str("#token=");
    out.push_str(token);
    Some(out)
}

/// emailUnsubscribeBaseURL: the API root of APP_URL (any subpath dropped).
pub fn unsubscribe_base_url(app_url: &str) -> Option<String> {
    let u = parse_url(app_url.trim())?;
    if u.scheme.is_empty()
        || u.opaque
        || u.host.is_empty()
        || u.user
        || !u.raw_query.is_empty()
        || u.force_query
        || u.fragment.as_deref().is_some_and(|f| !f.is_empty())
    {
        return None;
    }
    match u.scheme.as_str() {
        "https" => {}
        "http" => {
            let host = hostname(&u.host);
            let loopback = host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback());
            if !host.trim_end_matches('.').eq_ignore_ascii_case("localhost") && !loopback {
                return None;
            }
        }
        _ => return None,
    }
    if hostname(&u.host).is_empty() {
        return None;
    }
    Some(format!("{}://{}/api/email/unsubscribe", u.scheme, u.host))
}

/// emailCategoryAllowed: missing preferences keep the enabled-by-default
/// rule; a present but malformed document refuses.
pub fn category_allowed(raw: Option<&str>, category: &str) -> bool {
    use crate::gojson::{Value, parse_document};
    use std::collections::HashMap;
    if !valid_category(category) {
        return false;
    }
    let Some(raw) = raw else {
        return category != "recommendations";
    };
    let Some(Value::Object(root)) = parse_document(raw.as_bytes()) else {
        return false;
    };
    let root: HashMap<String, Value> = root.into_iter().collect();
    let values: HashMap<String, Value> = match root.get("email_preferences") {
        None => HashMap::new(),
        Some(Value::Object(m)) => m.iter().cloned().collect(),
        Some(_) => return false,
    };
    if let Some(v) = values.get("marketingUnsubscribed")
        && !matches!(v, Value::Bool(false))
    {
        return false;
    }
    if let Some(v) = values.get(category)
        && !matches!(v, Value::Bool(true))
    {
        return false;
    }
    if category == "recommendations" {
        let Some(Value::Object(privacy)) = root.get("privacy") else {
            return false;
        };
        let privacy: HashMap<&String, &Value> = privacy.iter().map(|(k, v)| (k, v)).collect();
        let key = "experiencePersonalization".to_string();
        if !matches!(privacy.get(&key), Some(Value::Bool(true))) {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admin_notices_wrap_the_provider_error_as_go_does() {
        // fmt.Errorf("failed to send platform ban notification: %w", err).
        let e = wrap(
            "failed to send platform ban notification",
            SendError::Failed("[ERROR]: boom".into()),
        );
        assert_eq!(
            e.text(),
            "failed to send platform ban notification: [ERROR]: boom"
        );
        let e = wrap(
            "failed to send account delete notification",
            SendError::Immutable,
        );
        assert_eq!(
            e.text(),
            "failed to send account delete notification: provider rejected immutable email payload"
        );
    }

    #[test]
    fn templates_fill_like_sprintf() {
        let b = sprintf(templates::PLATFORM_BAN, &["r&amp;"]);
        assert!(b.contains("width=\"100%\""));
        assert!(b.contains(
            "<p style=\"color:#e2e8f0;font-size:15px;line-height:1.6;margin:0;\">r&amp;</p>"
        ));
        assert!(!b.contains("%s"));
    }

    #[test]
    fn links_like_go() {
        assert_eq!(
            verification_link("https://chat.example/app/", "ab").as_deref(),
            Some("https://chat.example/app/verify-email#token=ab")
        );
        assert_eq!(
            verification_link("http://localhost:3000", "ab").as_deref(),
            Some("http://localhost:3000/verify-email#token=ab")
        );
        assert_eq!(verification_link("http://example.com", "ab"), None);
        assert_eq!(verification_link("https://x/?a=1", "ab"), None);
        assert_eq!(
            unsubscribe_base_url(" http://127.0.0.1:8080/sub ").as_deref(),
            Some("http://127.0.0.1:8080/api/email/unsubscribe")
        );
        assert_eq!(unsubscribe_base_url("http://example.com"), None);
        assert_eq!(unsubscribe_base_url("https://u@h"), None);
        assert_eq!(html_escape("a<'\">&"), "a&lt;&#39;&#34;&gt;&amp;");
    }

    #[test]
    fn categories_like_go() {
        assert!(category_allowed(None, "social"));
        assert!(!category_allowed(None, "recommendations"));
        assert!(!category_allowed(Some("null"), "social"));
        assert!(!category_allowed(
            Some("{\"email_preferences\":null}"),
            "tips"
        ));
        assert!(category_allowed(
            Some("{\"email_preferences\":{\"Tips\":false}}"),
            "tips"
        ));
        assert!(!category_allowed(
            Some("{\"email_preferences\":{\"tips\":false}}"),
            "tips"
        ));
        assert!(!category_allowed(Some("{}"), "recommendations"));
        assert!(category_allowed(
            Some("{\"privacy\":{\"experiencePersonalization\":true}}"),
            "recommendations"
        ));
        assert!(!category_allowed(
            Some("{\"email_preferences\":{\"marketingUnsubscribed\":true}}"),
            "social"
        ));
    }
}
