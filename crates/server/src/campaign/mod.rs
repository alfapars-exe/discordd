//! The platform admin's e-mail campaigns: EmailCampaign.CreateDraft,
//! Preview and Publish (handlers/email_campaign.go,
//! services/email_campaign_service.go, models/email_campaign.go,
//! repository/sqlite_email_campaign.go on PostgreSQL).
//!
//! A draft is validated and stored; the preview renders the body and counts
//! the current audience; publishing freezes the audience in one transaction
//! and queues one delivery job per recipient (the e-mail worker sends them).
//! Times are bound in Go's text form with nine fraction digits, as the
//! delivery worker does, so PostgreSQL rounds them the same way.

use crate::email::delivery::campaign_time;
use crate::gojson::{self, Kind, Scan};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, json_string};
use crate::gotime::{now_nanos, parse_rfc3339, rfc3339_nanos};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use futures_util::StreamExt;
use sqlx::{Connection, PgConnection, Row};
use std::sync::Arc;

const REQUEST_MAX_BYTES: usize = 128 << 10;
const MAX_SUBJECT_RUNES: usize = 120;
const MAX_BODY_RUNES: usize = 10_000;
const MAX_RECIPIENTS: usize = 10_000;
const HOUR_NANOS: i128 = 3600 * 1_000_000_000;
const MIN_LIFETIME: i128 = HOUR_NANOS;
const MAX_LIFETIME: i128 = 30 * 24 * HOUR_NANOS;

/// models.EmailCampaign.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Campaign {
    id: String,
    category: String,
    subject: String,
    body: String,
    status: String,
    expires_at: String,
    created_by: String,
    created_at: String,
    published_by: Option<String>,
    published_at: Option<String>,
    recipient_count: i64,
}

impl Campaign {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("category", &self.category)
            .str("subject", &self.subject)
            .str("body", &self.body)
            .str("status", &self.status)
            .str("expires_at", &self.expires_at)
            .str("created_by", &self.created_by)
            .str("created_at", &self.created_at);
        if let Some(v) = &self.published_by {
            o = o.str("published_by", v);
        }
        if let Some(v) = &self.published_at {
            o = o.str("published_at", v);
        }
        o.raw("recipient_count", &self.recipient_count.to_string())
            .finish()
    }
}

/// Failures of the repository, as its sentinel errors.
#[derive(Debug)]
enum RepoError {
    NotFound,
    Expired,
    AudienceFull,
    /// Everything else: Go's service answers it with a fixed text and drops
    /// the cause.
    Db,
}

impl From<sqlx::Error> for RepoError {
    fn from(_: sqlx::Error) -> Self {
        RepoError::Db
    }
}

// ------------------------------------------------------------ validation

fn valid_category(c: &str) -> bool {
    matches!(c, "announcements" | "tips" | "recommendations")
}

/// hasCampaignControl.
fn has_control(value: &str, allow_newline: bool) -> bool {
    value.chars().any(|r| {
        if allow_newline && matches!(r, '\n' | '\r' | '\t') {
            return false;
        }
        (r as u32) < 0x20 || r as u32 == 0x7f
    })
}

/// Go's unicode.IsSpace, the set strings.TrimSpace trims.
fn go_space(c: char) -> bool {
    match c as u32 {
        0x09..=0x0d | 0x20 | 0x85 | 0xa0 => true,
        n if n < 0x100 => false,
        _ => c.is_whitespace(),
    }
}

fn trimmed(s: &str) -> bool {
    s.trim_matches(go_space) == s
}

/// CreateEmailCampaignRequest.Validate; the expiry in nanoseconds on success.
fn validate(category: &str, subject: &str, body: &str, expires: &str, now: i128) -> Option<i128> {
    if !valid_category(category) {
        return None;
    }
    if !trimmed(subject)
        || subject.is_empty()
        || subject.chars().count() > MAX_SUBJECT_RUNES
        || has_control(subject, false)
    {
        return None;
    }
    if !trimmed(body)
        || body.is_empty()
        || body.chars().count() > MAX_BODY_RUNES
        || has_control(body, true)
    {
        return None;
    }
    let at = parse_rfc3339(expires)?;
    if at < now + MIN_LIFETIME || at > now + MAX_LIFETIME {
        return None;
    }
    Some(at)
}

/// html.EscapeString.
fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            c => out.push(c),
        }
    }
    out
}

/// RenderEmailCampaignBody.
fn render_body(body: &str) -> String {
    let lines: Vec<String> = body
        .replace("\r\n", "\n")
        .split('\n')
        .map(escape_html)
        .collect();
    format!("<p>{}</p>", lines.join("<br>\n"))
}

/// validEmailCampaignID: "ec_" and 16 bytes of hex (either case).
fn valid_id(id: &str) -> bool {
    id.len() == 35 && id.starts_with("ec_") && id.as_bytes()[3..].iter().all(u8::is_ascii_hexdigit)
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

// ------------------------------------------------------------ times

/// parseEmailCampaignTime over PostgreSQL's text form of a timestamptz,
/// back to RFC3339Nano (emailCampaignTimeAPI); "" when it does not parse.
fn time_api(raw: &str) -> String {
    parse_db_time(raw).map(rfc3339_nanos).unwrap_or_default()
}

/// The layouts parseEmailCampaignTime tries, for the forms PostgreSQL and
/// RFC 3339 produce: `YYYY-MM-DD HH:MM:SS[.f…]` with an optional `±hh` or
/// `±hh:mm` zone, or RFC 3339.
fn parse_db_time(raw: &str) -> Option<i128> {
    if raw.contains('T') {
        return parse_rfc3339(raw);
    }
    let b = raw.as_bytes();
    if b.len() < 19 || b[10] != b' ' {
        return None;
    }
    let date_time = format!("{}T{}", &raw[..10], &raw[11..19]);
    let mut rest = &raw[19..];
    let mut frac = String::new();
    if let Some(r) = rest.strip_prefix('.') {
        let n = r.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 || n > 9 {
            return None;
        }
        frac = format!(".{}", &r[..n]);
        rest = &r[n..];
    }
    let zone = match rest.len() {
        0 => "Z".to_string(),
        3 => format!("{rest}:00"),
        6 if rest.as_bytes()[3] == b':' => rest.to_string(),
        _ => return None,
    };
    if !matches!(zone.as_bytes()[0], b'Z' | b'+' | b'-') {
        return None;
    }
    parse_rfc3339(&format!("{date_time}{frac}{zone}"))
}

// ------------------------------------------------------------ repository

const SELECT: &str = "SELECT id,category,subject,body_text,status,CAST(expires_at AS TEXT),created_by,\
     CAST(created_at AS TEXT),published_by,CAST(published_at AS TEXT),recipient_count FROM email_campaigns WHERE id=$1";

fn scan(row: &sqlx::postgres::PgRow) -> (Campaign, String) {
    let expires_raw: String = row.get(5);
    let published_at: Option<String> = row.get(9);
    let c = Campaign {
        id: row.get(0),
        category: row.get(1),
        subject: row.get(2),
        body: row.get(3),
        status: row.get(4),
        expires_at: time_api(&expires_raw),
        created_by: row.get(6),
        created_at: time_api(&row.get::<String, _>(7)),
        published_by: row.get(8),
        published_at: published_at.as_deref().map(time_api),
        recipient_count: i64::from(row.get::<i32, _>(10)),
    };
    (c, expires_raw)
}

async fn get(conn: &mut PgConnection, id: &str) -> Result<Campaign, RepoError> {
    let row = sqlx::query(SELECT)
        .bind(id)
        .fetch_optional(&mut *conn)
        .await?
        .ok_or(RepoError::NotFound)?;
    Ok(scan(&row).0)
}

const AUDIENCE: &str = "SELECT u.id,p.data FROM users u \
     LEFT JOIN user_preferences p ON p.user_id=u.id \
     WHERE u.email IS NOT NULL AND u.email<>'' AND u.email_verified_at IS NOT NULL \
     AND u.deleted_at IS NULL AND u.is_bot=0 \
     AND NOT EXISTS(SELECT 1 FROM account_lifecycle l WHERE l.user_id=u.id AND l.disabled_at IS NOT NULL) \
     ORDER BY u.id";

/// eligibleRecipients / CountEligible: the ids, stopping one past the cap.
async fn audience(conn: &mut PgConnection, category: &str) -> Result<Vec<String>, RepoError> {
    let mut rows = sqlx::query(AUDIENCE).fetch(&mut *conn);
    let mut out = Vec::new();
    while let Some(row) = rows.next().await {
        let row = row?;
        let prefs: Option<String> = row.try_get(1)?;
        if crate::email::category_allowed(prefs.as_deref(), category) {
            out.push(row.try_get::<String, _>(0)?);
            if out.len() > MAX_RECIPIENTS {
                return Err(RepoError::AudienceFull);
            }
        }
    }
    Ok(out)
}

/// The repository's Publish, inside its transaction.
async fn publish_tx(
    tx: &mut PgConnection,
    id: &str,
    admin: &str,
    now: i128,
) -> Result<Campaign, RepoError> {
    let now_db = campaign_time(now);
    sqlx::query(
        "UPDATE email_campaigns SET status=status WHERE id=$1 AND status='draft' AND expires_at>$2::timestamptz",
    )
    .bind(id)
    .bind(&now_db)
    .execute(&mut *tx)
    .await?;
    let row = sqlx::query(SELECT)
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(RepoError::NotFound)?;
    let (mut c, expires_raw) = scan(&row);
    if c.status == "published" {
        return Ok(c);
    }
    let not_expired = parse_db_time(&expires_raw).is_some_and(|t| t > now);
    if c.status != "draft" || !not_expired {
        return Err(RepoError::Expired);
    }
    let recipients = audience(tx, &c.category).await?;
    let changed = sqlx::query(
        "UPDATE email_campaigns SET status='published',published_by=$1,published_at=$2::timestamptz,recipient_count=$3 \
         WHERE id=$4 AND status='draft' AND expires_at>$5::timestamptz",
    )
    .bind(admin)
    .bind(&now_db)
    .bind(recipients.len() as i64)
    .bind(id)
    .bind(&now_db)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if changed == 0 {
        let row = sqlx::query(
            "SELECT status,published_by,CAST(published_at AS TEXT),recipient_count FROM email_campaigns WHERE id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(RepoError::Db)?;
        let status: String = row.get(0);
        let published_at: Option<String> = row.get(2);
        c.recipient_count = i64::from(row.get::<i32, _>(3));
        let Some(published_at) = published_at.filter(|_| status == "published") else {
            return Err(RepoError::Expired);
        };
        c.status = status;
        c.published_by = row.get(1);
        c.published_at = Some(time_api(&published_at));
        return Ok(c);
    }
    let body_html = render_body(&c.body);
    let expires_db = parse_db_time(&expires_raw)
        .map(campaign_time)
        .unwrap_or_default();
    for recipient in &recipients {
        sqlx::query(
            "INSERT INTO email_delivery_jobs (id,user_id,category,dedupe_key,subject,body_html,expires_at) \
             VALUES($1,$2,$3,$4,$5,$6,$7::timestamptz) ON CONFLICT(user_id,category,dedupe_key) DO NOTHING",
        )
        .bind(random_hex(8))
        .bind(recipient)
        .bind(&c.category)
        .bind(format!("campaign:{}", c.id))
        .bind(&c.subject)
        .bind(&body_html)
        .bind(&expires_db)
        .execute(&mut *tx)
        .await?;
    }
    c.status = "published".into();
    c.published_by = Some(admin.to_string());
    c.published_at = Some(time_api(&now_db));
    c.recipient_count = recipients.len() as i64;
    Ok(c)
}

// ------------------------------------------------------------ handlers

/// pkg.Error of a plain (non-sentinel) error: a 500.
fn internal(ctx: &Ctx, text: &str) -> Response<Body> {
    goresp::error(&GoError::chain(Sentinel::Internal, text), &ctx.request_id)
}

fn bad_request(ctx: &Ctx, detail: Option<&str>) -> Response<Body> {
    let err = match detail {
        Some(d) => GoError::new(Sentinel::BadRequest, d),
        None => GoError::bare(Sentinel::BadRequest),
    };
    goresp::error(&err, &ctx.request_id)
}

fn too_large() -> Response<Body> {
    error_code(
        StatusCode::PAYLOAD_TOO_LARGE,
        "campaign request is too large",
        "PAYLOAD_TOO_LARGE",
    )
}

/// The handler's actor check.
fn actor(ctx: &Ctx) -> Result<String, Response<Body>> {
    match ctx.user.as_ref() {
        Some(u) if !u.id.trim_matches(go_space).is_empty() => Ok(u.id.clone()),
        _ => Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        )),
    }
}

/// decodeEmailCampaignBody: Content-Length over the cap is refused before
/// reading; then a strict decode through a 128 KiB MaxBytesReader, which
/// answers 413 only when the reader ran out inside the first value.
async fn decode_body(ctx: &mut Ctx) -> Result<[String; 4], Response<Body>> {
    let declared = ctx
        .request
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    if declared.is_some_and(|n| n > REQUEST_MAX_BYTES as u64) {
        return Err(too_large());
    }
    let body = crate::auth::handlers::read_body(ctx, REQUEST_MAX_BYTES + 1).await;
    let spec = [
        ("category", Kind::Str),
        ("subject", Kind::Str),
        ("body", Kind::Str),
        ("expires_at", Kind::Str),
    ];
    if body.len() > REQUEST_MAX_BYTES {
        let within = &body[..REQUEST_MAX_BYTES];
        return Err(match gojson::scan_first(within) {
            Scan::Empty | Scan::Incomplete => too_large(),
            _ => bad_request(ctx, None),
        });
    }
    // The second Decode reads on to io.EOF: a body whose read failed
    // (the read deadline, a broken chunk) fails it.
    let (fields, ok) = gojson::decode_single(&body, &spec, true);
    if !ok || crate::linger::body_failed(&ctx.request) {
        return Err(bad_request(ctx, None));
    }
    Ok([
        fields[0].string(),
        fields[1].string(),
        fields[2].string(),
        fields[3].string(),
    ])
}

/// POST /api/admin/email-campaigns.
pub fn create_draft(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let admin = match actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let [category, subject, body, expires] = match decode_body(&mut ctx).await {
            Ok(f) => f,
            Err(res) => return res,
        };
        let now = now_nanos();
        let Some(expires_at) = validate(&category, &subject, &body, &expires, now) else {
            return bad_request(&ctx, Some("invalid campaign"));
        };
        let c = Campaign {
            id: format!("ec_{}", random_hex(16)),
            category,
            subject,
            body,
            status: "draft".into(),
            expires_at: rfc3339_nanos(expires_at),
            created_by: admin,
            created_at: rfc3339_nanos(now),
            ..Default::default()
        };
        let stored = sqlx::query(
            "INSERT INTO email_campaigns (id,category,subject,body_text,status,expires_at,created_by,created_at) \
             VALUES($1,$2,$3,$4,'draft',$5::timestamptz,$6,$7::timestamptz)",
        )
        .bind(&c.id)
        .bind(&c.category)
        .bind(&c.subject)
        .bind(&c.body)
        .bind(campaign_time(expires_at))
        .bind(&c.created_by)
        .bind(campaign_time(now))
        .execute(&app.email.pool)
        .await;
        if stored.is_err() {
            return internal(&ctx, "email campaign draft unavailable");
        }
        goresp::success(StatusCode::CREATED, &c.to_json())
    })
}

/// GET /api/admin/email-campaigns/{id}.
pub fn preview(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if let Err(res) = actor(&ctx) {
            return res;
        }
        let id = ctx.path_value("id");
        if !valid_id(&id) {
            return bad_request(&ctx, None);
        }
        let Ok(mut conn) = app.email.pool.acquire().await else {
            return internal(&ctx, "email campaign lookup failed");
        };
        let c = match get(&mut conn, &id).await {
            Ok(c) => c,
            Err(RepoError::NotFound) => {
                return goresp::error(&GoError::bare(Sentinel::NotFound), &ctx.request_id);
            }
            Err(_) => return internal(&ctx, "email campaign lookup failed"),
        };
        let mut count = c.recipient_count;
        if c.status == "draft" {
            count = match audience(&mut conn, &c.category).await {
                Ok(r) => r.len() as i64,
                Err(RepoError::AudienceFull) => {
                    return bad_request(&ctx, Some("eligible audience exceeds campaign limit"));
                }
                Err(_) => return internal(&ctx, "email campaign audience lookup failed"),
            };
        }
        let body = Obj::new()
            .raw("campaign", &c.to_json())
            .raw("body_html", &json_string(&render_body(&c.body)))
            .raw("eligible_recipients", &count.to_string())
            .finish();
        goresp::success(StatusCode::OK, &body)
    })
}

/// POST /api/admin/email-campaigns/{id}/publish.
pub fn publish(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let admin = match actor(&ctx) {
            Ok(a) => a,
            Err(res) => return res,
        };
        let id = ctx.path_value("id");
        if !valid_id(&id) {
            return bad_request(&ctx, None);
        }
        let now = now_nanos();
        let result = async {
            let mut conn = app.email.pool.acquire().await?;
            let mut tx = conn.begin().await?;
            let c = publish_tx(&mut tx, &id, &admin, now).await?;
            tx.commit().await?;
            Ok::<_, RepoError>(c)
        }
        .await;
        match result {
            Ok(c) => {
                let c = if c.published_at.is_none() {
                    let Ok(mut conn) = app.email.pool.acquire().await else {
                        return internal(&ctx, "email campaign publish failed");
                    };
                    match get(&mut conn, &id).await {
                        Ok(c) => c,
                        Err(_) => return internal(&ctx, "email campaign publish failed"),
                    }
                } else {
                    c
                };
                goresp::success(StatusCode::OK, &c.to_json())
            }
            Err(RepoError::NotFound) => {
                goresp::error(&GoError::bare(Sentinel::NotFound), &ctx.request_id)
            }
            Err(RepoError::Expired) => goresp::error(
                &GoError::new(
                    Sentinel::Conflict,
                    "campaign is expired or unavailable for publication",
                ),
                &ctx.request_id,
            ),
            Err(RepoError::AudienceFull) => {
                bad_request(&ctx, Some("eligible audience exceeds campaign limit"))
            }
            Err(RepoError::Db) => internal(&ctx, "email campaign publish failed"),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_like_go() {
        assert_eq!(
            render_body("a<b>&'\"\r\nline\rx\n"),
            "<p>a&lt;b&gt;&amp;&#39;&#34;<br>\nline\rx<br>\n</p>"
        );
    }

    #[test]
    fn ids_and_controls() {
        assert!(valid_id("ec_0123456789abcdefABCDEF0123456789"));
        assert!(!valid_id("ec_0123456789abcdefABCDEF012345678g"));
        assert!(!valid_id("ex_0123456789abcdef0123456789abcdef"));
        assert!(has_control("a\tb", false));
        assert!(!has_control("a\tb\r\n", true));
        assert!(has_control("a\u{7f}", true));
        assert!(!trimmed(" a"));
        assert!(!trimmed("a\u{a0}"));
        assert!(trimmed("a\u{200b}"));
    }

    #[test]
    fn db_times() {
        let t = parse_db_time("2030-01-02 03:04:05.123457+00").unwrap();
        assert_eq!(rfc3339_nanos(t), "2030-01-02T03:04:05.123457Z");
        let t = parse_db_time("2030-01-02 03:04:05+05:30").unwrap();
        assert_eq!(rfc3339_nanos(t), "2030-01-01T21:34:05Z");
        assert_eq!(time_api("garbage"), "");
        assert_eq!(
            time_api(&campaign_time(
                parse_rfc3339("2030-01-02T03:04:05.1Z").unwrap()
            )),
            "2030-01-02T03:04:05.1Z"
        );
    }
}
