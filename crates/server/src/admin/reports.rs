//! handlers/report.go CreateReport and handlers/admin.go ListReports and
//! UpdateReportStatus, over services/report_service.go,
//! report_upload_service.go and repository/sqlite_report.go. A report comes
//! as JSON or as a multipart form whose "files" are stored as image
//! evidence; its source message is read through the channel, DM or group
//! reader of the reporter, whichever the source kind names.
use crate::logx::err_text;

use super::forms::{self, MAX_FILES, form_value};
use super::internal;
use crate::auth::handlers::{body_limit, go_atoi, query_get, read_body};
use crate::epoch_micros;
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, error_message};
use crate::gotime;
use crate::web::{App, Ctx, HandlerFuture};
use axum::http::StatusCode;
use sqlx::Row;
use sqlx::postgres::PgRow;
use std::sync::Arc;

const REASONS: [&str; 5] = [
    "spam",
    "harassment",
    "inappropriate_content",
    "impersonation",
    "other",
];
const STATUSES: [&str; 4] = ["pending", "reviewed", "resolved", "dismissed"];
const MAX_MESSAGE_LENGTH: usize = 999;

#[derive(Debug, Default)]
struct CreateRequest {
    reason: String,
    /// The reason as the error text prints it, when it differs (a form
    /// value that is not UTF-8).
    reason_shown: Option<String>,
    description: String,
    source_kind: String,
    source_server_id: String,
    source_channel_id: String,
    source_message_id: String,
    evidence_content: Option<String>,
    evidence_consent: bool,
}

impl CreateRequest {
    /// models.CreateReportRequest.Validate.
    fn validate(&mut self) -> Result<(), String> {
        self.description = self.description.trim().to_string();
        if !REASONS.contains(&self.reason.as_str()) {
            return Err(format!(
                "invalid report reason: {}",
                self.reason_shown.as_deref().unwrap_or(&self.reason)
            ));
        }
        let n = self.description.chars().count();
        if n < 10 {
            return Err("description must be at least 10 characters".into());
        }
        if n > 1000 {
            return Err("description must be at most 1000 characters".into());
        }
        let has_source = !self.source_kind.is_empty()
            || !self.source_server_id.is_empty()
            || !self.source_channel_id.is_empty()
            || !self.source_message_id.is_empty();
        if has_source {
            if !["channel", "dm", "group"].contains(&self.source_kind.as_str()) {
                return Err("invalid source kind".into());
            }
            if self.source_channel_id.is_empty() || self.source_message_id.is_empty() {
                return Err("source channel and message are required".into());
            }
            if self.source_kind == "channel" && self.source_server_id.is_empty() {
                return Err("source server is required".into());
            }
            if self.source_kind != "channel" && !self.source_server_id.is_empty() {
                return Err("private source cannot include a server".into());
            }
        }
        if let Some(e) = &self.evidence_content {
            let trimmed = e.trim().to_string();
            self.evidence_content = Some(trimmed.clone());
            if !has_source || !self.evidence_consent {
                return Err("explicit evidence consent is required".into());
            }
            if trimmed.chars().count() > MAX_MESSAGE_LENGTH {
                return Err("evidence content is too long".into());
            }
        }
        Ok(())
    }
}

/// models.Report (and its ReportWithUsers extension) as JSON, in struct
/// order. `users` holds the four joined user fields.
struct Report {
    id: String,
    reporter_id: String,
    reported_user_id: String,
    reason: String,
    description: String,
    status: String,
    resolved_by: Option<String>,
    resolved_at: Option<i64>,
    created_at: Option<i64>,
    source_kind: Option<String>,
    source_server_id: Option<String>,
    source_channel_id: Option<String>,
    source_message_id: Option<String>,
    evidence_content: Option<String>,
    evidence_shared: bool,
    attachments: String,
    users: Option<(String, Option<String>, String, Option<String>)>,
}

impl Report {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("reporter_id", &self.reporter_id)
            .str("reported_user_id", &self.reported_user_id)
            .str("reason", &self.reason)
            .str("description", &self.description)
            .str("status", &self.status)
            .opt_str("resolved_by", self.resolved_by.as_deref())
            .opt_str(
                "resolved_at",
                self.resolved_at.map(gotime::rfc3339_nano).as_deref(),
            )
            // A failed read-back leaves created_at "".
            .str(
                "created_at",
                &self
                    .created_at
                    .map(gotime::rfc3339_nano)
                    .unwrap_or_default(),
            );
        for (k, v) in [
            ("source_kind", &self.source_kind),
            ("source_server_id", &self.source_server_id),
            ("source_channel_id", &self.source_channel_id),
            ("source_message_id", &self.source_message_id),
            ("evidence_content", &self.evidence_content),
        ] {
            if let Some(v) = v {
                o = o.str(k, v);
            }
        }
        o = o
            .bool("evidence_shared", self.evidence_shared)
            .raw("attachments", &self.attachments);
        if let Some((ru, rd, tu, td)) = &self.users {
            o = o
                .str("reporter_username", ru)
                .opt_str("reporter_display_name", rd.as_deref())
                .str("reported_username", tu)
                .opt_str("reported_display_name", td.as_deref());
        }
        o.finish()
    }
}

fn go_bool(v: i64) -> Result<bool, sqlx::Error> {
    crate::auth::user::go_bool(v)
}

/// scanReport.
fn scan_listed(row: &PgRow) -> Result<Report, sqlx::Error> {
    Ok(Report {
        id: row.try_get(0)?,
        reporter_id: row.try_get(1)?,
        reported_user_id: row.try_get(2)?,
        reason: row.try_get(3)?,
        description: row.try_get(4)?,
        status: row.try_get(5)?,
        resolved_by: row.try_get(6)?,
        resolved_at: row.try_get(7)?,
        created_at: Some(row.try_get(8)?),
        source_kind: row.try_get(9)?,
        source_server_id: row.try_get(10)?,
        source_channel_id: row.try_get(11)?,
        source_message_id: row.try_get(12)?,
        evidence_content: row.try_get(13)?,
        evidence_shared: go_bool(row.try_get(14)?)?,
        attachments: "[]".into(),
        users: Some((
            row.try_get(15)?,
            row.try_get(16)?,
            row.try_get(17)?,
            row.try_get(18)?,
        )),
    })
}

/// POST /api/users/{userId}/report.
pub fn create(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return super::unauthorized_in_context();
        };
        let target = ctx.path_value("userId");
        if target.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "userId is required");
        }
        let multipart = ctx
            .request
            .headers()
            .get("content-type")
            .is_some_and(|v| v.as_bytes().starts_with(b"multipart/form-data"));
        let (mut req, files) = if multipart {
            let max = crate::media::limits::upload_max_size();
            let Ok(mut form) =
                crate::uploads::multipart::parse_limited_n_spooled(&mut ctx, max, MAX_FILES).await
            else {
                return error_message(StatusCode::BAD_REQUEST, "failed to parse multipart form");
            };
            let value = |key: &str| form_value(&ctx, &form, key);
            let reason = value("reason");
            let evidence = value("evidence_content");
            let req = CreateRequest {
                reason: reason.text(),
                reason_shown: Some(reason.shown()),
                description: value("description").text(),
                source_kind: value("source_kind").text(),
                source_server_id: value("source_server_id").text(),
                source_channel_id: value("source_channel_id").text(),
                source_message_id: value("source_message_id").text(),
                evidence_content: (!evidence.as_bytes().is_empty()).then(|| evidence.text()),
                evidence_consent: value("evidence_consent").as_bytes() == b"true",
            };
            (req, form.files.remove("files").unwrap_or_default())
        } else {
            let limit = body_limit(&ctx);
            let body = read_body(&mut ctx, limit).await;
            let (f, res) = gojson::decode(
                &body,
                &[
                    ("reason", Kind::Str),
                    ("description", Kind::Str),
                    ("source_kind", Kind::Str),
                    ("source_server_id", Kind::Str),
                    ("source_channel_id", Kind::Str),
                    ("source_message_id", Kind::Str),
                    ("evidence_content", Kind::OptStr),
                    ("evidence_consent", Kind::Bool),
                ],
            );
            if res.is_err() {
                return error_message(StatusCode::BAD_REQUEST, "invalid request body");
            }
            let req = CreateRequest {
                reason: f[0].string(),
                reason_shown: None,
                description: f[1].string(),
                source_kind: f[2].string(),
                source_server_id: f[3].string(),
                source_channel_id: f[4].string(),
                source_message_id: f[5].string(),
                evidence_content: match &f[6] {
                    Field::Str(s) => Some(s.clone()),
                    _ => None,
                },
                evidence_consent: f[7].boolean(),
            };
            (req, Vec::new())
        };
        let mut report = match create_report(&app, &user_id, &target, &mut req).await {
            Ok(r) => r,
            Err(e) => return goresp::error(&e, &ctx.request_id),
        };
        // Evidence files are optional: one that fails is left out, silently.
        let mut attachments = Vec::new();
        for part in files {
            if let Ok(json) = upload(&app, &report.id, part).await {
                attachments.push(json);
            }
        }
        report.attachments = format!("[{}]", attachments.join(","));
        goresp::success(StatusCode::CREATED, &report.to_json())
    })
}

/// `fileHeader.Open()` and ReportUploadService.Upload: the image on disk
/// and its row, as the ReportAttachment JSON of the response. The handler
/// skips a file that fails, whatever failed.
async fn upload(
    app: &App,
    report_id: &str,
    part: crate::uploads::multipart::SpooledFile,
) -> Result<String, forms::StoreError> {
    let (image, file) = forms::store_image(
        &app.admin.upload_dir,
        part,
        crate::media::limits::upload_max_size(),
        "only images are allowed for report evidence",
    )
    .await?;
    let pool = &app.admin.pool;
    // CreateAttachment. The file is kept the moment the row is written,
    // before the read-back below, and removed when it is not written.
    let id = file
        .record(async {
            // generateID: 8 random bytes in hex.
            let mut raw = [0u8; 8];
            getrandom::fill(&mut raw).map_err(|e| {
                internal(
                    "failed to create report attachment record",
                    format!("failed to create report attachment: failed to generate id: {e}", e = err_text(&e)),
                )
            })?;
            let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            sqlx::query(
                "INSERT INTO report_attachments (id, report_id, filename, file_url, file_size, mime_type)
		VALUES ($1, $2, $3, $4, $5, $6)",
            )
            .bind(&id)
            .bind(report_id)
            .bind(&image.filename)
            .bind(&image.file_url)
            .bind(image.file_size)
            .bind(&image.mime_type)
            .execute(pool)
            .await
            .map_err(|e| {
                internal(
                    "failed to create report attachment record",
                    format!("failed to create report attachment: {e}", e = err_text(&e)),
                )
            })?;
            Ok(id)
        })
        .await
        .map_err(forms::StoreError::Upload)?;
    // Best-effort read-back of the default created_at: "" when it fails.
    let created_at = sqlx::query_scalar::<_, i64>(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM report_attachments WHERE id = $1"
    ))
    .bind(&id)
    .fetch_one(pool)
    .await
    .ok();
    let json = Obj::new()
        .str("id", &id)
        .str("report_id", report_id)
        .str("filename", &image.filename)
        .str("file_url", &image.file_url)
        .raw("file_size", &image.file_size.to_string())
        .str("mime_type", &image.mime_type)
        .str(
            "created_at",
            &created_at.map(gotime::rfc3339_nano).unwrap_or_default(),
        )
        .finish();
    Ok(json)
}

async fn create_report(
    app: &App,
    reporter: &str,
    target: &str,
    req: &mut CreateRequest,
) -> Result<Report, GoError> {
    if let Err(e) = req.validate() {
        return Err(GoError::new(
            Sentinel::BadRequest,
            crate::redact::redact_secrets(&e),
        ));
    }
    if reporter == target {
        return Err(GoError::new(Sentinel::BadRequest, "cannot report yourself"));
    }
    let pool = &app.admin.pool;
    let found = match pool.acquire().await {
        Ok(mut conn) => crate::auth::repo::user_by_id(&mut conn, target).await,
        Err(e) => Err(e),
    };
    if !matches!(found, Ok(Some(_))) {
        return Err(GoError::new(Sentinel::NotFound, "user not found"));
    }
    if !req.source_message_id.is_empty() {
        let unavailable = || GoError::new(Sentinel::Forbidden, "message is unavailable");
        let author = match req.source_kind.as_str() {
            "channel" => {
                let page = app
                    .messages
                    .list(
                        &req.source_server_id,
                        &req.source_channel_id,
                        reporter,
                        crate::messages::service::Cursor::Around(req.source_message_id.clone()),
                        1,
                    )
                    .await
                    .map_err(|_| unavailable())?;
                let v: serde_json::Value =
                    serde_json::from_str(&page).map_err(|_| unavailable())?;
                let msgs = v["messages"].as_array().cloned().unwrap_or_default();
                if msgs.len() != 1 || msgs[0]["id"] != req.source_message_id.as_str() {
                    return Err(unavailable());
                }
                msgs[0]["user_id"].as_str().unwrap_or_default().to_string()
            }
            "dm" => app
                .dms
                .report_source_author(reporter, &req.source_channel_id, &req.source_message_id)
                .await
                .ok_or_else(unavailable)?,
            "group" => app
                .groups
                .report_source_author(reporter, &req.source_channel_id, &req.source_message_id)
                .await
                .ok_or_else(unavailable)?,
            // Validate admits the three kinds only; Go's switch leaves the
            // author empty for anything else.
            _ => String::new(),
        };
        if author != target {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "reported user did not author this message",
            ));
        }
    }
    let pending: Result<bool, sqlx::Error> = if !req.source_message_id.is_empty() {
        sqlx::query_scalar(
            "SELECT EXISTS(
		SELECT 1 FROM reports
		WHERE reporter_id = $1 AND source_message_id = $2 AND status = 'pending'
	)",
        )
        .bind(reporter)
        .bind(&req.source_message_id)
        .fetch_one(pool)
        .await
    } else {
        sqlx::query_scalar(
            "SELECT EXISTS(
			SELECT 1 FROM reports
			WHERE reporter_id = $1 AND reported_user_id = $2 AND status = 'pending'
		)",
        )
        .bind(reporter)
        .bind(target)
        .fetch_one(pool)
        .await
    };
    match pending {
        Ok(true) => {
            return Err(GoError::new(
                Sentinel::AlreadyExists,
                "you already have a pending report for this user",
            ));
        }
        Ok(false) => {}
        Err(e) => return Err(internal("failed to check pending report", e)),
    }
    let mut report = Report {
        id: uuid::Uuid::new_v4().to_string(),
        reporter_id: reporter.to_string(),
        reported_user_id: target.to_string(),
        reason: req.reason.clone(),
        description: req.description.clone(),
        status: "pending".into(),
        resolved_by: None,
        resolved_at: None,
        created_at: None,
        source_kind: None,
        source_server_id: None,
        source_channel_id: None,
        source_message_id: None,
        evidence_content: None,
        evidence_shared: req.evidence_consent,
        attachments: "[]".into(),
        users: None,
    };
    if !req.source_message_id.is_empty() {
        report.source_kind = Some(req.source_kind.clone());
        report.source_channel_id = Some(req.source_channel_id.clone());
        report.source_message_id = Some(req.source_message_id.clone());
        if !req.source_server_id.is_empty() {
            report.source_server_id = Some(req.source_server_id.clone());
        }
        if req.evidence_consent {
            report.evidence_content = req.evidence_content.clone();
        }
    }
    sqlx::query(
        "INSERT INTO reports (
			id, reporter_id, reported_user_id, reason, description,
			source_kind, source_server_id, source_channel_id, source_message_id,
			evidence_content, evidence_shared
		)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)",
    )
    .bind(&report.id)
    .bind(&report.reporter_id)
    .bind(&report.reported_user_id)
    .bind(&report.reason)
    .bind(&report.description)
    .bind(&report.source_kind)
    .bind(&report.source_server_id)
    .bind(&report.source_channel_id)
    .bind(&report.source_message_id)
    .bind(&report.evidence_content)
    .bind(i64::from(report.evidence_shared))
    .execute(pool)
    .await
    .map_err(|e| internal("failed to create report", e))?;
    report.created_at = sqlx::query_scalar::<_, i64>(concat!(
        "SELECT ",
        epoch_micros!("created_at"),
        " FROM reports WHERE id = $1"
    ))
    .bind(&report.id)
    .fetch_one(pool)
    .await
    .ok();
    Ok(report)
}

/// GET /api/admin/reports.
pub fn list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let raw = ctx.request.uri().query();
        let status = query_get(raw, "status");
        let mut limit = 100;
        let l = query_get(raw, "limit");
        if !l.is_empty()
            && let Some(n) = go_atoi(&l)
            && n > 0
        {
            limit = n;
        }
        if limit <= 0 || limit > 500 {
            limit = 50;
        }
        let mut offset = 0;
        let o = query_get(raw, "offset");
        if !o.is_empty()
            && let Some(n) = go_atoi(&o)
            && n >= 0
        {
            offset = n;
        }
        match list_reports(&app, &status, limit, offset).await {
            Ok((items, total)) => goresp::success(
                StatusCode::OK,
                &format!("{{\"reports\":[{}],\"total\":{total}}}", items.join(",")),
            ),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

async fn list_reports(
    app: &App,
    status: &str,
    limit: i64,
    offset: i64,
) -> Result<(Vec<String>, i64), GoError> {
    let pool = &app.admin.pool;
    let pending = status == "pending";
    let wrap = |e: String| internal("failed to list reports", e);
    let limit = if limit <= 0 || limit > 100 { 25 } else { limit };
    let offset = offset.max(0);
    let total: i64 = if pending {
        sqlx::query_scalar("SELECT COUNT(*) FROM reports WHERE status = $1")
            .bind("pending")
            .fetch_one(pool)
            .await
    } else {
        sqlx::query_scalar("SELECT COUNT(*) FROM reports")
            .fetch_one(pool)
            .await
    }
    .map_err(|e| wrap(format!("failed to count reports: {e}", e = err_text(&e))))?;
    if total == 0 {
        return Ok((Vec::new(), 0));
    }
    let base = concat!(
        "SELECT r.id, r.reporter_id, r.reported_user_id, r.reason, r.description,
		       r.status, r.resolved_by, ",
        epoch_micros!("r.resolved_at"),
        ", ",
        epoch_micros!("r.created_at"),
        ",
		       r.source_kind, r.source_server_id, r.source_channel_id, r.source_message_id,
		       r.evidence_content, r.evidence_shared,
		       reporter.username, reporter.display_name,
		       reported.username, reported.display_name
		FROM reports r
		JOIN users reporter ON reporter.id = r.reporter_id
		JOIN users reported ON reported.id = r.reported_user_id"
    );
    let rows = if pending {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "{base} WHERE r.status = $1 ORDER BY r.created_at DESC LIMIT $2 OFFSET $3"
        )))
        .bind("pending")
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    } else {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "{base} ORDER BY r.created_at DESC LIMIT $1 OFFSET $2"
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await
    }
    .map_err(|e| wrap(format!("failed to list reports: {e}", e = err_text(&e))))?;
    let mut reports = Vec::with_capacity(rows.len());
    for row in &rows {
        reports.push(
            scan_listed(row)
                .map_err(|e| wrap(format!("failed to scan report row: {e}", e = err_text(&e))))?,
        );
    }
    let mut out = Vec::with_capacity(reports.len());
    for mut r in reports {
        r.attachments = attachments_json(pool, &r.id)
            .await
            .unwrap_or_else(|_| "[]".into());
        out.push(r.to_json());
    }
    Ok((out, total))
}

/// GetAttachmentsByReportID: `[]` when there are none.
async fn attachments_json(pool: &sqlx::PgPool, report_id: &str) -> Result<String, sqlx::Error> {
    let rows = sqlx::query(concat!(
        "SELECT id, report_id, filename, file_url, file_size, mime_type, ",
        epoch_micros!("created_at"),
        " FROM report_attachments WHERE report_id = $1 ORDER BY created_at"
    ))
    .bind(report_id)
    .fetch_all(pool)
    .await?;
    let mut items = Vec::with_capacity(rows.len());
    for row in rows {
        let size: Option<i64> = row.try_get(4)?;
        let created: i64 = row.try_get(6)?;
        items.push(
            Obj::new()
                .str("id", &row.try_get::<String, _>(0)?)
                .str("report_id", &row.try_get::<String, _>(1)?)
                .str("filename", &row.try_get::<String, _>(2)?)
                .str("file_url", &row.try_get::<String, _>(3)?)
                .raw("file_size", &size.map_or("null".into(), |n| n.to_string()))
                .opt_str("mime_type", row.try_get::<Option<String>, _>(5)?.as_deref())
                .str("created_at", &gotime::rfc3339_nano(created))
                .finish(),
        );
    }
    Ok(format!("[{}]", items.join(",")))
}

/// PATCH /api/admin/reports/{id}/status.
pub fn update_status(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(admin_id) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return error_message(StatusCode::UNAUTHORIZED, "unauthorized");
        };
        let id = ctx.path_value("id");
        if id.is_empty() {
            return error_message(StatusCode::BAD_REQUEST, "report id is required");
        }
        let limit = body_limit(&ctx);
        let body = read_body(&mut ctx, limit).await;
        let (f, res) = gojson::decode(&body, &[("status", Kind::Str)]);
        if res.is_err() {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        let status = f[0].string();
        if !STATUSES.contains(&status.as_str()) {
            return error_code(
                StatusCode::BAD_REQUEST,
                "invalid report status",
                "VALIDATION_FAILED",
            );
        }
        let res = sqlx::query(
            "UPDATE reports
		SET status = $1, resolved_by = $2, resolved_at = CURRENT_TIMESTAMP
		WHERE id = $3",
        )
        .bind(&status)
        .bind(&admin_id)
        .bind(&id)
        .execute(&app.admin.pool)
        .await;
        let err = match res {
            Ok(r) if r.rows_affected() > 0 => {
                return goresp::success(StatusCode::OK, "{\"message\":\"report status updated\"}");
            }
            Ok(_) => GoError::chain(
                Sentinel::NotFound,
                format!("failed to update report status: not found: report {id}"),
            ),
            Err(e) => internal(
                "failed to update report status",
                format!("failed to update report status: {e}", e = err_text(&e)),
            ),
        };
        goresp::error(&err, &ctx.request_id)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validation_order() {
        let mut r = CreateRequest {
            reason: "bad".into(),
            ..Default::default()
        };
        assert_eq!(r.validate().unwrap_err(), "invalid report reason: bad");
        let mut r = CreateRequest {
            reason: "spam".into(),
            description: "  short  ".into(),
            ..Default::default()
        };
        assert_eq!(
            r.validate().unwrap_err(),
            "description must be at least 10 characters"
        );
        let mut r = CreateRequest {
            reason: "spam".into(),
            description: "long enough text".into(),
            source_kind: "dm".into(),
            source_channel_id: "c".into(),
            source_message_id: "m".into(),
            source_server_id: "s".into(),
            ..Default::default()
        };
        assert_eq!(
            r.validate().unwrap_err(),
            "private source cannot include a server"
        );
        let mut r = CreateRequest {
            reason: "spam".into(),
            description: "long enough text".into(),
            evidence_content: Some(" x ".into()),
            ..Default::default()
        };
        assert_eq!(
            r.validate().unwrap_err(),
            "explicit evidence consent is required"
        );
    }
}
