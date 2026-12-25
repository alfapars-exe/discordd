//! handlers/feedback.go over services/feedback_service.go,
//! feedback_upload_service.go and repository/sqlite_feedback.go. A ticket
//! or a reply comes as JSON or as a multipart form with up to five files
//! in all; the "files" ones are stored as image attachments, and one that
//! fails is logged to the app log and left out without failing the
//! request.
use crate::logx::err_text;

use super::forms::{self, MAX_FILES, StoreError, form_value};
use super::internal;
use crate::admin::applog::Level;
use crate::auth::handlers::{body_limit, go_atoi, query_get, read_body, with_retry_after};
use crate::epoch_micros;
use crate::gojson::{self, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_message};
use crate::gotime;
use crate::ratelimit::format_retry_message;
use crate::uploads::multipart::{SpooledFile, parse_limited_n_spooled};
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::{StatusCode, header};
use sqlx::postgres::PgRow;
use sqlx::{PgPool, Row};
use std::sync::Arc;

const TICKET_COLS: &str = concat!(
    "t.id, t.user_id, t.type, t.subject, t.content, t.status, ",
    epoch_micros!("t.created_at"),
    ", ",
    epoch_micros!("t.updated_at"),
    ", u.username, u.display_name, (SELECT COUNT(*) FROM feedback_replies WHERE ticket_id = t.id) AS reply_count"
);

/// strings.HasPrefix(r.Header.Get("Content-Type"), "multipart/").
fn is_multipart(ctx: &Ctx) -> bool {
    ctx.request
        .headers()
        .get(header::CONTENT_TYPE)
        .is_some_and(|v| v.as_bytes().starts_with(b"multipart/"))
}

/// `fh.Open()` and FeedbackUploadService.Upload: the image on disk and its
/// row, as the FeedbackAttachment JSON of the response (created_at is not
/// read back).
async fn upload(
    app: &App,
    ticket_id: &str,
    reply_id: Option<&str>,
    part: SpooledFile,
) -> Result<String, StoreError> {
    let (image, file) = forms::store_image(
        &app.admin.upload_dir,
        part,
        crate::media::limits::upload_max_size(),
        "only images are allowed",
    )
    .await?;
    let id = crate::social::repo::new_uuid();
    // The file is kept the moment the row is written, and removed when it
    // is not.
    file.record(async {
        sqlx::query(
            "INSERT INTO feedback_attachments (id, ticket_id, reply_id, filename, file_url, file_size, mime_type) VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(&id)
        .bind(ticket_id)
        .bind(reply_id)
        .bind(&image.filename)
        .bind(&image.file_url)
        .bind(image.file_size)
        .bind(&image.mime_type)
        .execute(&app.admin.pool)
        .await
        .map(|_| ())
        .map_err(|e| {
            internal(
                "failed to create feedback attachment record",
                format!("failed to create feedback attachment: {e}", e = err_text(&e)),
            )
        })
    })
    .await
    .map_err(StoreError::Upload)?;
    let mut o = Obj::new().str("id", &id).str("ticket_id", ticket_id);
    if let Some(rid) = reply_id {
        o = o.str("reply_id", rid);
    }
    let json = o
        .str("filename", &image.filename)
        .str("file_url", &image.file_url)
        .raw("file_size", &image.file_size.to_string())
        .str("mime_type", &image.mime_type)
        .str("created_at", "")
        .finish();
    Ok(json)
}

/// Which file loop: the ticket's or a reply's. Each has its own log texts.
#[derive(Clone, Copy)]
enum Files<'a> {
    Ticket,
    Reply(&'a str),
}

/// The app-log text of a file that was left out, for its sanitized name.
/// pkg.ErrText of the error is its text with the secrets masked.
fn failure_text(files: Files<'_>, ticket_id: &str, name: &str, error: &StoreError) -> String {
    let redact = crate::redact::redact_secrets;
    match (files, error) {
        (Files::Ticket, StoreError::Open(text)) => {
            format!("failed to open uploaded file {name}: {}", redact(text))
        }
        (Files::Ticket, StoreError::Upload(e)) => format!(
            "failed to upload file {name} for ticket {ticket_id}: {}",
            redact(&e.message())
        ),
        (Files::Reply(_), StoreError::Open(text)) => {
            format!("failed to open reply attachment {name}: {}", redact(text))
        }
        (Files::Reply(_), StoreError::Upload(e)) => format!(
            "failed to upload reply attachment {name}: {}",
            redact(&e.message())
        ),
    }
}

/// The file loop of CreateTicket and parseAndCreateReply: each "files"
/// part opened and stored in turn. A failure is an error row in the app
/// log and the file is left out.
async fn upload_all(
    app: &App,
    request_id: &str,
    user_id: &str,
    ticket_id: &str,
    files: Files<'_>,
    parts: Vec<SpooledFile>,
) -> Vec<String> {
    let reply_id = match files {
        Files::Ticket => None,
        Files::Reply(id) => Some(id),
    };
    let mut attachments = Vec::new();
    for part in parts {
        let name = crate::uploads::sniff::sanitize_filename(&part.filename);
        match upload(app, ticket_id, reply_id, part).await {
            Ok(json) => attachments.push(json),
            Err(e) => app.admin.app_log.log(
                Level::Error,
                "feedback",
                Some(user_id),
                None,
                &failure_text(files, ticket_id, &name, &e),
                &std::collections::BTreeMap::new(),
                request_id,
            ),
        }
    }
    attachments
}

struct Ticket {
    id: String,
    user_id: String,
    /// The FeedbackTicket fields after id and user_id, without attachments.
    fields: Obj,
    username: String,
    display_name: Option<String>,
    reply_count: i64,
}

fn scan_ticket(r: &PgRow) -> Result<Ticket, sqlx::Error> {
    let id: String = r.try_get(0)?;
    let user_id: String = r.try_get(1)?;
    let fields = Obj::new()
        .str("id", &id)
        .str("user_id", &user_id)
        .str("type", &r.try_get::<String, _>(2)?)
        .str("subject", &r.try_get::<String, _>(3)?)
        .str("content", &r.try_get::<String, _>(4)?)
        .str("status", &r.try_get::<String, _>(5)?)
        .str("created_at", &gotime::rfc3339_nano(r.try_get(6)?))
        .str("updated_at", &gotime::rfc3339_nano(r.try_get(7)?));
    Ok(Ticket {
        id,
        user_id,
        fields,
        username: r.try_get(8)?,
        display_name: r.try_get(9)?,
        reply_count: r.try_get(10)?,
    })
}

impl Ticket {
    /// FeedbackTicketWithUser: attachments (omitempty), then the user fields.
    fn with_user(self, attachments: &[String]) -> String {
        let mut o = self.fields;
        if !attachments.is_empty() {
            o = o.raw("attachments", &format!("[{}]", attachments.join(",")));
        }
        o = o.str("username", &self.username);
        if let Some(d) = &self.display_name {
            o = o.str("display_name", d);
        }
        o.raw("reply_count", &self.reply_count.to_string()).finish()
    }
}

/// GetTicketByID: a missing ticket is a plain error (sql.ErrNoRows), so 500.
async fn ticket_by_id(pool: &PgPool, id: &str) -> Result<Ticket, GoError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TICKET_COLS} FROM feedback_tickets t JOIN users u ON u.id = t.user_id WHERE t.id = $1"
    )))
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| internal("failed to get feedback ticket", e))?;
    match row {
        None => Err(internal(
            "failed to get feedback ticket",
            "sql: no rows in result set",
        )),
        Some(r) => scan_ticket(&r).map_err(|e| internal("failed to get feedback ticket", e)),
    }
}

/// The shared limiter (2 a minute, then a 30 s cooldown).
fn limited(app: &App, user_id: &str, what: &str) -> Option<axum::response::Response> {
    let limiter = &app.admin.feedback_limiter;
    if limiter.allow(user_id) {
        return None;
    }
    let retry = limiter.cooldown_seconds(user_id);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!("{what}, please wait {}", format_retry_message(retry)),
        ),
        retry,
    ))
}

/// pkg.ClampPagination(r, 20, 100).
fn pagination(ctx: &Ctx) -> (i64, i64) {
    let raw = ctx.request.uri().query();
    let mut limit = 20;
    if let Some(v) = go_atoi(&query_get(raw, "limit")).filter(|v| *v > 0) {
        limit = v.min(100);
    }
    let offset = go_atoi(&query_get(raw, "offset")).map_or(0, |v| v.max(0));
    (limit, offset)
}

/// ListByUser and ListAll: {"tickets":[...]|null,"total":n}.
async fn list_tickets(
    pool: &PgPool,
    filter: &[(&str, String)],
    limit: i64,
    offset: i64,
    count_error: &str,
) -> Result<String, GoError> {
    let mut wh = String::new();
    for (i, (col, _)) in filter.iter().enumerate() {
        wh.push_str(&format!(" AND {col} = ${}", i + 1));
    }
    let mut count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM feedback_tickets t WHERE 1=1{wh}"
    )));
    for (_, v) in filter {
        count = count.bind(v);
    }
    let total = count
        .fetch_one(pool)
        .await
        .map_err(|e| internal(count_error, e))?;
    let n = filter.len();
    let mut q = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {TICKET_COLS} FROM feedback_tickets t JOIN users u ON u.id = t.user_id WHERE 1=1{wh} ORDER BY t.created_at DESC LIMIT ${} OFFSET ${}",
        n + 1,
        n + 2
    )));
    for (_, v) in filter {
        q = q.bind(v);
    }
    let rows = q
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
        .map_err(|e| internal("failed to list feedback", e))?;
    let mut items = Vec::with_capacity(rows.len());
    for r in &rows {
        let t = scan_ticket(r).map_err(|e| internal("failed to scan feedback ticket", e))?;
        items.push(t.with_user(&[]));
    }
    let tickets = if items.is_empty() {
        "null".to_owned()
    } else {
        format!("[{}]", items.join(","))
    };
    Ok(format!("{{\"tickets\":{tickets},\"total\":{total}}}"))
}

fn attachment_json(r: &PgRow) -> Result<(Option<String>, String), sqlx::Error> {
    let reply_id: Option<String> = r.try_get(2)?;
    let mut o = Obj::new()
        .str("id", &r.try_get::<String, _>(0)?)
        .str("ticket_id", &r.try_get::<String, _>(1)?);
    if let Some(rid) = &reply_id {
        o = o.str("reply_id", rid);
    }
    o = o
        .str("filename", &r.try_get::<String, _>(3)?)
        .str("file_url", &r.try_get::<String, _>(4)?);
    if let Some(size) = r.try_get::<Option<i64>, _>(5)? {
        o = o.raw("file_size", &size.to_string());
    }
    if let Some(m) = r.try_get::<Option<String>, _>(6)? {
        o = o.str("mime_type", &m);
    }
    o = o.str("created_at", &gotime::rfc3339_nano(r.try_get(7)?));
    Ok((reply_id, o.finish()))
}

/// GetTicketByID with replies and attachments: {"replies":...,"ticket":...}.
async fn ticket_detail(pool: &PgPool, id: &str, viewer: Option<&str>) -> Result<String, GoError> {
    let ticket = ticket_by_id(pool, id).await?;
    if let Some(v) = viewer
        && ticket.user_id != v
    {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "you can only view your own feedback",
        ));
    }
    let rows = sqlx::query(concat!(
        "SELECT r.id, r.ticket_id, r.user_id, r.is_admin <> 0, r.content, ",
        epoch_micros!("r.created_at"),
        ", u.username, u.display_name FROM feedback_replies r JOIN users u ON u.id = r.user_id WHERE r.ticket_id = $1 ORDER BY r.created_at ASC"
    ))
    .bind(id)
    .fetch_all(pool)
    .await
    .map_err(|e| internal("failed to get feedback replies", e))?;
    struct Reply {
        id: String,
        head: Obj,
        username: String,
        display_name: Option<String>,
        attachments: Vec<String>,
    }
    let mut replies = Vec::with_capacity(rows.len());
    for r in &rows {
        let one = || -> Result<Reply, sqlx::Error> {
            let id: String = r.try_get(0)?;
            Ok(Reply {
                head: Obj::new()
                    .str("id", &id)
                    .str("ticket_id", &r.try_get::<String, _>(1)?)
                    .str("user_id", &r.try_get::<String, _>(2)?)
                    .bool("is_admin", r.try_get(3)?)
                    .str("content", &r.try_get::<String, _>(4)?)
                    .str("created_at", &gotime::rfc3339_nano(r.try_get(5)?)),
                id,
                username: r.try_get(6)?,
                display_name: r.try_get(7)?,
                attachments: Vec::new(),
            })
        };
        replies.push(one().map_err(|e| internal("failed to scan feedback reply", e))?);
    }
    // Attachment errors are ignored, as in Go.
    let atts = sqlx::query(concat!(
        "SELECT id, ticket_id, reply_id, filename, file_url, file_size, mime_type, ",
        epoch_micros!("created_at"),
        " FROM feedback_attachments WHERE ticket_id = $1 ORDER BY created_at ASC"
    ))
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut ticket_atts = Vec::new();
    for r in &atts {
        let Ok((reply_id, json)) = attachment_json(r) else {
            break;
        };
        match reply_id {
            None => ticket_atts.push(json),
            Some(rid) => {
                if let Some(reply) = replies.iter_mut().find(|x| x.id == rid) {
                    reply.attachments.push(json);
                }
            }
        }
    }
    let replies_json = if replies.is_empty() {
        "null".to_owned()
    } else {
        let items: Vec<String> = replies
            .into_iter()
            .map(|r| {
                let mut o = r.head;
                if !r.attachments.is_empty() {
                    o = o.raw("attachments", &format!("[{}]", r.attachments.join(",")));
                }
                o = o.str("username", &r.username);
                if let Some(d) = &r.display_name {
                    o = o.str("display_name", d);
                }
                o.finish()
            })
            .collect();
        format!("[{}]", items.join(","))
    };
    Ok(format!(
        "{{\"replies\":{replies_json},\"ticket\":{}}}",
        ticket.with_user(&ticket_atts)
    ))
}

/// models.CreateFeedbackRequest.Validate through the service's
/// pkg.ErrText; `kind_shown` is the type as the error text prints it.
fn validate_ticket(
    kind: &str,
    kind_shown: &str,
    subject: &str,
    content: &str,
) -> Result<(), GoError> {
    if !matches!(kind, "bug" | "suggestion" | "question" | "other") {
        return Err(GoError::new(
            Sentinel::BadRequest,
            crate::redact::redact_secrets(&format!("invalid feedback type: {kind_shown}")),
        ));
    }
    if subject.len() < 3 || subject.len() > 200 {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "subject must be 3-200 characters",
        ));
    }
    if content.len() < 10 || content.len() > 5000 {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "content must be 10-5000 characters",
        ));
    }
    Ok(())
}

/// POST /api/feedback.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        if let Some(resp) = limited(&app, &user_id, "too many feedback submissions") {
            return resp;
        }
        let (kind, kind_shown, subject, content, files) = if is_multipart(&ctx) {
            let max = crate::media::limits::upload_max_size();
            let Ok(mut form) = parse_limited_n_spooled(&mut ctx, max, MAX_FILES).await else {
                return error_message(StatusCode::BAD_REQUEST, "invalid multipart form");
            };
            let kind = form_value(&ctx, &form, "type");
            (
                kind.text(),
                kind.shown(),
                form_value(&ctx, &form, "subject").text(),
                form_value(&ctx, &form, "content").text(),
                form.files.remove("files").unwrap_or_default(),
            )
        } else {
            let limit = body_limit(&ctx);
            let body = read_body(&mut ctx, limit).await;
            let (f, res) = gojson::decode(
                &body,
                &[
                    ("type", Kind::Str),
                    ("subject", Kind::Str),
                    ("content", Kind::Str),
                ],
            );
            if res.is_err() {
                return error_message(StatusCode::BAD_REQUEST, "invalid request body");
            }
            let kind = f[0].string();
            (kind.clone(), kind, f[1].string(), f[2].string(), Vec::new())
        };
        let pool = &app.admin.pool;
        let result = async {
            validate_ticket(&kind, &kind_shown, &subject, &content)?;
            let id = crate::social::repo::new_uuid();
            sqlx::query(
                "INSERT INTO feedback_tickets (id, user_id, type, subject, content, status) VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&id)
            .bind(&user_id)
            .bind(&kind)
            .bind(&subject)
            .bind(&content)
            .bind("open")
            .execute(pool)
            .await
            .map_err(|e| internal("failed to create feedback ticket", e))?;
            ticket_by_id(pool, &id).await
        }
        .await;
        let created = match result {
            Ok(t) => t,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        // File uploads are optional: a failure never fails the ticket.
        let attachments = upload_all(
            &app,
            &ctx.request_id,
            &user_id,
            &created.id,
            Files::Ticket,
            files,
        )
        .await;
        // FeedbackTicket: the fields without the user ones.
        let mut o = created.fields;
        if !attachments.is_empty() {
            o = o.raw("attachments", &format!("[{}]", attachments.join(",")));
        }
        goresp::success(StatusCode::CREATED, &o.finish())
    })
}

/// GET /api/feedback.
pub fn list_mine(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let (mut limit, offset) = pagination(&ctx);
        if limit > 50 {
            limit = 20;
        }
        let filter = [("t.user_id", user_id)];
        match list_tickets(
            &app.admin.pool,
            &filter,
            limit,
            offset,
            "failed to count user feedback",
        )
        .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/feedback/{id}.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let id = ctx.path_value("id");
        match ticket_detail(&app.admin.pool, &id, Some(&user_id)).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// parseAndCreateReply: the body, the service's AddReply, then the files.
async fn reply(app: &App, ctx: &mut Ctx, user_id: &str, is_admin: bool) -> Result<String, GoError> {
    let ticket_id = ctx.path_value("id");
    let (content, files) = if is_multipart(ctx) {
        let max = crate::media::limits::upload_max_size();
        let Ok(mut form) = parse_limited_n_spooled(ctx, max, MAX_FILES).await else {
            return Err(GoError::new(Sentinel::BadRequest, "invalid multipart form"));
        };
        (
            form_value(ctx, &form, "content").text(),
            form.files.remove("files").unwrap_or_default(),
        )
    } else {
        let limit = body_limit(ctx);
        let body = read_body(ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("content", Kind::Str)]);
        if res.is_err() {
            return Err(GoError::new(Sentinel::BadRequest, "invalid request body"));
        }
        (f[0].string(), Vec::new())
    };
    if content.is_empty() || content.len() > 5000 {
        return Err(GoError::new(
            Sentinel::BadRequest,
            "reply content must be 1-5000 characters",
        ));
    }
    let pool = &app.admin.pool;
    let ticket = ticket_by_id(pool, &ticket_id).await?;
    if !is_admin && ticket.user_id != user_id {
        return Err(GoError::new(
            Sentinel::Forbidden,
            "you can only reply to your own feedback",
        ));
    }
    let id = crate::social::repo::new_uuid();
    sqlx::query(
        "INSERT INTO feedback_replies (id, ticket_id, user_id, is_admin, content) VALUES ($1, $2, $3, $4, $5)",
    )
    .bind(&id)
    .bind(&ticket.id)
    .bind(user_id)
    .bind(i64::from(is_admin))
    .bind(&content)
    .execute(pool)
    .await
    .map_err(|e| internal("failed to create feedback reply", e))?;
    let created_at: Option<i64> = sqlx::query_scalar(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM feedback_replies WHERE id = $1"
    ))
    .bind(&id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let _ = sqlx::query("UPDATE feedback_tickets SET updated_at = CURRENT_TIMESTAMP WHERE id = $1")
        .bind(&ticket.id)
        .execute(pool)
        .await;
    let attachments = upload_all(
        app,
        &ctx.request_id,
        user_id,
        &ticket_id,
        Files::Reply(&id),
        files,
    )
    .await;
    let mut o = Obj::new()
        .str("id", &id)
        .str("ticket_id", &ticket_id)
        .str("user_id", user_id)
        .bool("is_admin", is_admin)
        .str("content", &content)
        .str(
            "created_at",
            &created_at.map(gotime::rfc3339_nano).unwrap_or_default(),
        );
    if !attachments.is_empty() {
        o = o.raw("attachments", &format!("[{}]", attachments.join(",")));
    }
    Ok(o.finish())
}

/// POST /api/feedback/{id}/reply.
pub fn add_reply(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        if let Some(resp) = limited(&app, &user_id, "too many replies") {
            return resp;
        }
        match reply(&app, &mut ctx, &user_id, false).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// DELETE /api/feedback/{id}.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let id = ctx.path_value("id");
        let pool = &app.admin.pool;
        let result = async {
            let ticket = ticket_by_id(pool, &id).await?;
            if ticket.user_id != user_id {
                return Err(GoError::new(
                    Sentinel::Forbidden,
                    "you can only delete your own feedback",
                ));
            }
            let files: Vec<String> = sqlx::query_scalar(
                "SELECT file_url FROM feedback_attachments WHERE ticket_id = $1",
            )
            .bind(&id)
            .fetch_all(pool)
            .await
            .unwrap_or_default();
            let r = sqlx::query("DELETE FROM feedback_tickets WHERE id = $1")
                .bind(&id)
                .execute(pool)
                .await
                .map_err(|e| internal("failed to delete feedback ticket", e))?;
            if r.rows_affected() == 0 {
                return Err(internal("delete", "feedback ticket not found"));
            }
            crate::uploads::remove_files_by_url(&app.admin.upload_dir, &files).await;
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"feedback deleted\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/admin/feedback.
pub fn admin_list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let raw = ctx.request.uri().query();
        let mut filter = Vec::new();
        let status = query_get(raw, "status");
        if !status.is_empty() {
            filter.push(("t.status", status));
        }
        let kind = query_get(raw, "type");
        if !kind.is_empty() {
            filter.push(("t.type", kind));
        }
        let (limit, offset) = pagination(&ctx);
        match list_tickets(
            &app.admin.pool,
            &filter,
            limit,
            offset,
            "failed to count feedback",
        )
        .await
        {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// GET /api/admin/feedback/{id}.
pub fn admin_get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        match ticket_detail(&app.admin.pool, &id, None).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// POST /api/admin/feedback/{id}/reply.
pub fn admin_reply(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(admin_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "admin not found in context");
        };
        match reply(&app, &mut ctx, &admin_id, true).await {
            Ok(json) => goresp::success(StatusCode::CREATED, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PATCH /api/admin/feedback/{id}/status.
pub fn admin_status(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let id = ctx.path_value("id");
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("status", Kind::Str)]);
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let status = f[0].string();
        let result = async {
            if !matches!(
                status.as_str(),
                "open" | "in_progress" | "resolved" | "closed"
            ) {
                // The service's pkg.ErrText of the validation error.
                return Err(GoError::new(
                    Sentinel::BadRequest,
                    crate::redact::redact_secrets(&format!("invalid feedback status: {status}")),
                ));
            }
            let r = sqlx::query(
                "UPDATE feedback_tickets SET status = $1, updated_at = CURRENT_TIMESTAMP WHERE id = $2",
            )
            .bind(&status)
            .bind(&id)
            .execute(&app.admin.pool)
            .await
            .map_err(|e| internal("failed to update feedback status", e))?;
            if r.rows_affected() == 0 {
                return Err(internal("", "feedback ticket not found"));
            }
            Ok(())
        }
        .await;
        match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"message\":\"feedback status updated\"}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The four log texts of handlers/feedback.go, with the error through
    /// pkg.ErrText and the name as it is.
    #[test]
    fn a_left_out_file_has_gos_log_text() {
        let open = StoreError::Open("open T\\multipart-1: gone token=abc".into());
        let refused = StoreError::Upload(GoError::new(
            Sentinel::BadRequest,
            "only images are allowed (got: text/plain)",
        ));
        let failed = StoreError::Upload(GoError::chain(
            Sentinel::Internal,
            "failed to finalize file: close U\\a_b.png: password=x y",
        ));
        let text = |files, e| failure_text(files, "t1", "token=n.png", e);
        assert_eq!(
            text(Files::Ticket, &open),
            "failed to open uploaded file token=n.png: open T\\multipart-1: gone token=***"
        );
        assert_eq!(
            text(Files::Reply("r1"), &open),
            "failed to open reply attachment token=n.png: open T\\multipart-1: gone token=***"
        );
        assert_eq!(
            text(Files::Ticket, &refused),
            "failed to upload file token=n.png for ticket t1: bad request: only images are allowed (got: text/plain)"
        );
        assert_eq!(
            text(Files::Reply("r1"), &refused),
            "failed to upload reply attachment token=n.png: bad request: only images are allowed (got: text/plain)"
        );
        assert_eq!(
            text(Files::Ticket, &failed),
            "failed to upload file token=n.png for ticket t1: failed to finalize file: close U\\a_b.png: password=*** y"
        );
    }
}
