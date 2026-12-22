//! Private media labels: handlers/media_label.go, services/media_label_service.go,
//! repository/sqlite_media_label.go, models/media_label.go and the
//! recipient-revision gate it shares with the spam inbox
//! (SpamInboxService.RecipientRevision / source).

use super::{Media, MediaResult, internal, query_raw};
use crate::epoch_micros;
use crate::gojson::{self, Field, Kind};
use crate::goresp::{self, GoError, Obj, Sentinel};
use crate::gotime;
use crate::servers::{perm, repo::channel_by_id};
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{HeaderValue, Response, StatusCode, header};
use sqlx::Row;
use std::sync::Arc;

/// models.MediaLabel (UserID is `json:"-"`).
#[derive(Debug, Clone, Default)]
pub struct MediaLabel {
    pub source_kind: String,
    pub channel_id: String,
    pub message_id: String,
    pub revision: String,
    pub fingerprint: String,
    pub label: String,
    pub version: String,
    pub expected_version: Option<String>,
}

impl MediaLabel {
    /// json.Marshal in struct order with the omitempty fields.
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("source_kind", &self.source_kind)
            .str("channel_id", &self.channel_id)
            .str("message_id", &self.message_id)
            .str("revision", &self.revision)
            .str("fingerprint", &self.fingerprint)
            .str("label", &self.label);
        if !self.version.is_empty() {
            o = o.str("version", &self.version);
        }
        if let Some(v) = &self.expected_version {
            o = o.str("expected_version", v);
        }
        o.finish()
    }

    /// MediaLabel.Validate, with SpamInboxEntry.Validate(false) first.
    fn validate(&self, require_label: bool) -> Result<(), &'static str> {
        if !matches!(self.source_kind.as_str(), "channel" | "dm" | "group") {
            return Err("invalid spam source");
        }
        for id in [&self.channel_id, &self.message_id] {
            if id.is_empty() || id.len() > 128 || trim_space(id) != id.as_str() {
                return Err("invalid spam reference");
            }
        }
        if self.revision != "original"
            && (self.revision.len() > 64 || gotime::parse_rfc3339(&self.revision).is_none())
        {
            return Err("invalid revision");
        }
        if self.fingerprint.len() != 64 || !lower_hex(&self.fingerprint) {
            return Err("invalid media fingerprint");
        }
        if (require_label || !self.label.is_empty())
            && !matches!(
                self.label.as_str(),
                "ordinary" | "sexual" | "disturbing" | "both"
            )
        {
            return Err("invalid user media label");
        }
        if let Some(v) = &self.expected_version
            && !v.is_empty()
            && v != "legacy"
            && (v.len() != 32 || !lower_hex(v))
        {
            return Err("invalid expected annotation version");
        }
        Ok(())
    }
}

/// hex.DecodeString(s) succeeding and re-encoding to s: lower-case hex digits
/// in pairs.
fn lower_hex(s: &str) -> bool {
    s.len().is_multiple_of(2) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// strings.TrimSpace.
fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

/// models.PermCanReadChannel.
fn can_read(p: i64) -> bool {
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

fn not_found(detail: Option<&str>) -> GoError {
    match detail {
        Some(d) => GoError::new(Sentinel::NotFound, d),
        None => GoError::bare(Sentinel::NotFound),
    }
}

impl Media {
    /// SpamInboxService.source: the reference's current revision, through
    /// the same read gate as the spam inbox.
    async fn recipient_revision(&self, user: &str, e: &MediaLabel) -> MediaResult<String> {
        let mut conn = self.pool.acquire().await.map_err(|e| internal("conn", e))?;
        let (edited, author): (Option<i64>, String) = match e.source_kind.as_str() {
            "channel" => {
                // messageRepo.GetByID, then the channel and the read check.
                let row = sqlx::query(concat!(
                    "SELECT channel_id, user_id, ",
                    epoch_micros!("edited_at"),
                    " FROM messages WHERE id = $1"
                ))
                .bind(&e.message_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|err| internal("get message", err))?
                .ok_or_else(|| not_found(None))?;
                let (channel, author, edited) = scan_message(&row)?;
                if channel != e.channel_id {
                    return Err(not_found(None));
                }
                channel_by_id(&mut conn, &e.channel_id)
                    .await
                    .map_err(|err| internal("get channel", err))?
                    .ok_or_else(|| not_found(None))?;
                let p = crate::permcache::channel(&mut conn, user, &e.channel_id)
                    .await
                    .map_err(|err| internal("resolve channel permissions", err))?;
                if !can_read(p) {
                    return Err(GoError::bare(Sentinel::Forbidden));
                }
                (edited, author)
            }
            "dm" => {
                let row = sqlx::query(concat!(
                    "SELECT dm_channel_id, user_id, ",
                    epoch_micros!("edited_at"),
                    " FROM dm_messages WHERE id = $1"
                ))
                .bind(&e.message_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|err| internal("get DM message", err))?
                .ok_or_else(|| not_found(Some("DM message not found")))?;
                let channel: String = row.try_get(0).map_err(|err| internal("scan", err))?;
                let author: Option<String> = row.try_get(1).map_err(|err| internal("scan", err))?;
                let edited: Option<i64> = row.try_get(2).map_err(|err| internal("scan", err))?;
                let author = author.ok_or_else(|| internal("scan", "NULL user_id"))?;
                if channel != e.channel_id {
                    return Err(not_found(None));
                }
                let row = sqlx::query("SELECT user1_id, user2_id FROM dm_channels WHERE id = $1")
                    .bind(&e.channel_id)
                    .fetch_optional(&mut *conn)
                    .await
                    .map_err(|err| internal("get DM channel", err))?
                    .ok_or_else(|| not_found(Some("DM channel not found")))?;
                let u1: String = row.try_get(0).map_err(|err| internal("scan", err))?;
                let u2: String = row.try_get(1).map_err(|err| internal("scan", err))?;
                if u1 != user && u2 != user {
                    return Err(not_found(None));
                }
                (edited, author)
            }
            "group" => {
                let n: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM group_dm_members WHERE group_id = $1 AND user_id = $2",
                )
                .bind(&e.channel_id)
                .bind(user)
                .fetch_one(&mut *conn)
                .await
                .map_err(|err| internal("group membership", err))?;
                if n == 0 {
                    return Err(not_found(None));
                }
                let row = sqlx::query(concat!(
                    "SELECT user_id, ",
                    epoch_micros!("edited_at"),
                    " FROM group_dm_messages WHERE id = $1 AND group_id = $2"
                ))
                .bind(&e.message_id)
                .bind(&e.channel_id)
                .fetch_optional(&mut *conn)
                .await
                .map_err(|err| internal("get group message", err))?
                .ok_or_else(|| not_found(None))?;
                let author: Option<String> = row.try_get(0).map_err(|err| internal("scan", err))?;
                let edited: Option<i64> = row.try_get(1).map_err(|err| internal("scan", err))?;
                let author = author.ok_or_else(|| internal("scan", "NULL user_id"))?;
                (edited, author)
            }
            _ => {
                return Err(GoError::new(Sentinel::BadRequest, "invalid spam source"));
            }
        };
        if author == user {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "own message cannot be quarantined",
            ));
        }
        Ok(match edited {
            None => "original".to_string(),
            Some(m) => gotime::rfc3339_nano(m),
        })
    }

    /// MediaLabelService.reference.
    async fn label_reference(
        &self,
        user: &str,
        input: &MediaLabel,
        write: bool,
    ) -> MediaResult<()> {
        if let Err(msg) = input.validate(write) {
            return Err(GoError::new(Sentinel::BadRequest, msg));
        }
        let revision = self.recipient_revision(user, input).await?;
        if revision != input.revision {
            return Err(GoError::new(Sentinel::Conflict, "stale media reference"));
        }
        Ok(())
    }

    /// MediaLabelService.Get: the annotation, or None.
    pub async fn get_label(
        &self,
        user: &str,
        input: &MediaLabel,
    ) -> MediaResult<Option<MediaLabel>> {
        self.label_reference(user, input, false).await?;
        self.stored_label(user, input).await
    }

    /// MediaLabelRepository.Get (its own Validate always passes here).
    async fn stored_label(&self, user: &str, e: &MediaLabel) -> MediaResult<Option<MediaLabel>> {
        let row = sqlx::query(
            "SELECT label, version FROM private_media_labels WHERE user_id = $1 AND source_kind = $2 \
             AND channel_id = $3 AND message_id = $4 AND revision = $5 AND fingerprint = $6",
        )
        .bind(user)
        .bind(&e.source_kind)
        .bind(&e.channel_id)
        .bind(&e.message_id)
        .bind(&e.revision)
        .bind(&e.fingerprint)
        .fetch_optional(&self.pool)
        .await
        .map_err(|err| internal("get media label", err))?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut out = e.clone();
        out.expected_version = None;
        out.label = row.try_get(0).map_err(|err| internal("scan", err))?;
        out.version = row.try_get(1).map_err(|err| internal("scan", err))?;
        Ok(Some(out))
    }

    /// MediaLabelService.Set and MediaLabelRepository.Set.
    pub async fn set_label(&self, user: &str, input: &MediaLabel) -> MediaResult<()> {
        self.label_reference(user, input, true).await?;
        let version = random_hex(16);
        let e = input;
        let result = match e.expected_version.as_deref() {
            // The handler always sends a version; the nil path is internal.
            None | Some("") => {
                sqlx::query(
                    "INSERT INTO private_media_labels(user_id,source_kind,channel_id,message_id,revision,fingerprint,label,version) \
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8) ON CONFLICT(user_id,source_kind,message_id,fingerprint) DO NOTHING",
                )
                .bind(user)
                .bind(&e.source_kind)
                .bind(&e.channel_id)
                .bind(&e.message_id)
                .bind(&e.revision)
                .bind(&e.fingerprint)
                .bind(&e.label)
                .bind(&version)
                .execute(&self.pool)
                .await
            }
            Some(expected) => {
                sqlx::query(
                    "UPDATE private_media_labels SET label=$1,version=$2,updated_at=CURRENT_TIMESTAMP \
                     WHERE user_id=$3 AND source_kind=$4 AND channel_id=$5 AND message_id=$6 AND revision=$7 \
                     AND fingerprint=$8 AND version=$9",
                )
                .bind(&e.label)
                .bind(&version)
                .bind(user)
                .bind(&e.source_kind)
                .bind(&e.channel_id)
                .bind(&e.message_id)
                .bind(&e.revision)
                .bind(&e.fingerprint)
                .bind(expected)
                .execute(&self.pool)
                .await
            }
        };
        let done = match result {
            Ok(done) => done,
            Err(err) if err.to_string().contains("media_label_limit") => {
                return Err(GoError::new(Sentinel::BadRequest, "media_label_limit"));
            }
            Err(err) => return Err(internal("set media label", err)),
        };
        if done.rows_affected() == 0 {
            return Err(GoError::bare(Sentinel::Conflict));
        }
        label_changed(user, e);
        Ok(())
    }

    /// MediaLabelService.Delete: no access check, so losing the source
    /// never strands an annotation.
    pub async fn delete_label(&self, user: &str, e: &MediaLabel) -> MediaResult<()> {
        if e.validate(false).is_err() {
            return Err(GoError::bare(Sentinel::BadRequest));
        }
        if e.expected_version.as_deref() == Some("") {
            if self.stored_label(user, e).await?.is_some() {
                return Err(GoError::bare(Sentinel::Conflict));
            }
        } else {
            let mut sql = String::from(
                "DELETE FROM private_media_labels WHERE user_id=$1 AND source_kind=$2 AND channel_id=$3 \
                 AND message_id=$4 AND revision=$5 AND fingerprint=$6",
            );
            if e.expected_version.is_some() {
                sql.push_str(" AND version=$7");
            }
            let mut q = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(user)
                .bind(&e.source_kind)
                .bind(&e.channel_id)
                .bind(&e.message_id)
                .bind(&e.revision)
                .bind(&e.fingerprint);
            if let Some(v) = &e.expected_version {
                q = q.bind(v);
            }
            let done = q
                .execute(&self.pool)
                .await
                .map_err(|err| internal("delete media label", err))?;
            if e.expected_version.is_some() && done.rows_affected() == 0 {
                return Err(GoError::bare(Sentinel::Conflict));
            }
        }
        label_changed(user, e);
        Ok(())
    }
}

/// MediaLabelService.changed: the owner's sessions re-read the label.
fn label_changed(user: &str, e: &MediaLabel) {
    let data = goresp::Obj::new()
        .str("channel_id", &e.channel_id)
        .str("fingerprint", &e.fingerprint)
        .str("message_id", &e.message_id)
        .str("revision", &e.revision)
        .str("source_kind", &e.source_kind)
        .str("user_id", user)
        .finish();
    crate::hub::publish::to_user(
        user,
        crate::hub::Frame {
            op: "media_label_changed",
            data: &data,
            ..crate::hub::Frame::default()
        },
    );
}

/// messageRepo.GetByID's scan of the columns this needs: a NULL author
/// fails it, as database/sql fails the whole row.
fn scan_message(row: &sqlx::postgres::PgRow) -> MediaResult<(String, String, Option<i64>)> {
    let channel: String = row.try_get(0).map_err(|e| internal("scan", e))?;
    let author: Option<String> = row.try_get(1).map_err(|e| internal("scan", e))?;
    let edited: Option<i64> = row.try_get(2).map_err(|e| internal("scan", e))?;
    match author {
        Some(a) => Ok((channel, a, edited)),
        None => Err(internal("failed to get message by id", "NULL user_id")),
    }
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).expect("random");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn no_store(mut res: Response<Body>) -> Response<Body> {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// spamUser: a missing or bot user is pkg.ErrUnauthorized.
fn spam_user(ctx: &Ctx) -> Result<String, Response<Body>> {
    match &ctx.user {
        Some(u) if !u.is_bot => Ok(u.id.clone()),
        _ => Err(goresp::error(
            &GoError::bare(Sentinel::Unauthorized),
            &ctx.request_id,
        )),
    }
}

/// GET /api/users/me/media-label.
pub fn get(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let user = match spam_user(&ctx) {
            Ok(u) => u,
            Err(res) => return no_store(res),
        };
        let entry = MediaLabel {
            source_kind: query_raw(&ctx, "source_kind"),
            channel_id: query_raw(&ctx, "channel_id"),
            message_id: query_raw(&ctx, "message_id"),
            revision: query_raw(&ctx, "revision"),
            fingerprint: query_raw(&ctx, "fingerprint"),
            ..Default::default()
        };
        no_store(match app.media.get_label(&user, &entry).await {
            Ok(label) => {
                let data = Obj::new()
                    .raw(
                        "annotation",
                        &label.map_or_else(|| "null".to_string(), |l| l.to_json()),
                    )
                    .finish();
                goresp::success(StatusCode::OK, &data)
            }
            Err(e) => goresp::error(&e, &ctx.request_id),
        })
    })
}

/// PUT /api/users/me/media-label.
pub fn set(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    write(app, ctx, false)
}

/// DELETE /api/users/me/media-label.
pub fn delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    write(app, ctx, true)
}

const LABEL_FIELDS: [(&str, Kind); 8] = [
    ("source_kind", Kind::Str),
    ("channel_id", Kind::Str),
    ("message_id", Kind::Str),
    ("revision", Kind::Str),
    ("fingerprint", Kind::Str),
    ("label", Kind::Str),
    ("version", Kind::Str),
    ("expected_version", Kind::OptStr),
];

fn write(app: Arc<App>, mut ctx: Ctx, remove: bool) -> HandlerFuture {
    Box::pin(async move {
        let user = match spam_user(&ctx) {
            Ok(u) => u,
            Err(res) => return no_store(res),
        };
        let rid = ctx.request_id.clone();
        let bad = || goresp::error(&GoError::bare(Sentinel::BadRequest), &rid);
        // A strict decoder over a 4 KiB MaxBytesReader, then a second Decode
        // that must reach io.EOF: anything past 4096 bytes fails one of them.
        let body = crate::auth::handlers::read_body(&mut ctx, 4097).await;
        if body.len() > 4096 {
            return no_store(bad());
        }
        // The second Decode fails on a body whose read failed.
        let (fields, ok) = gojson::decode_single(&body, &LABEL_FIELDS, true);
        if !ok || crate::linger::body_failed(&ctx.request) {
            return no_store(bad());
        }
        let s = |i: usize| fields[i].string();
        let entry = MediaLabel {
            source_kind: s(0),
            channel_id: s(1),
            message_id: s(2),
            revision: s(3),
            fingerprint: s(4),
            label: s(5),
            version: s(6),
            expected_version: match &fields[7] {
                Field::Str(v) => Some(v.clone()),
                _ => None,
            },
        };
        // Every HTTP mutation compares the version the caller observed.
        if entry.expected_version.is_none() {
            return no_store(bad());
        }
        let result = if remove {
            app.media.delete_label(&user, &entry).await
        } else {
            app.media.set_label(&user, &entry).await
        };
        no_store(match result {
            Ok(()) => goresp::success(StatusCode::OK, "{\"success\":true}"),
            Err(e) => goresp::error(&e, &ctx.request_id),
        })
    })
}
