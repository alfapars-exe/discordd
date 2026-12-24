//! Server emojis and stickers: handlers/emoji.go, sticker.go and
//! expression_clone.go, services/emoji_service.go, sticker_service.go,
//! expression_clone_service.go and expression_files.go, the repositories
//! (sqlite_emoji.go, sqlite_sticker.go) and the request rules of
//! models/expression.go, sticker.go and expression_clone.go.
use crate::logx::err_text;

use super::image::{self, ImageError, Profile};
use crate::auth::handlers::{read_body, with_retry_after};
use crate::gojson::{self, Value};
use crate::goresp::{self, GoError, Obj, Sentinel, error_code, error_message};
use crate::hub::Hub;
use crate::ratelimit::format_retry_message;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
// The dynamic SQL below only splices the fixed table and column lists of
// `Kind`; every value is a bind parameter.
use sqlx::{AssertSqlSafe, PgConnection, Row};
use std::sync::Arc;

const MAX_STATIC_EMOJIS: i64 = 100;
const MAX_ANIMATED_EMOJIS: i64 = 50;
const MAX_STICKERS: i64 = 30;
/// models.ExpressionMaxUploadBytes.
const MAX_UPLOAD: i64 = 512 << 10;
/// models.ExpressionStoredFileMaxBytes.
const STORED_FILE_MAX: u64 = 1 << 20;
const PATCH_MAX: usize = 4 << 10;
const CLONE_MAX: usize = 1 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Emoji,
    Sticker,
}

impl Kind {
    fn table(self) -> &'static str {
        match self {
            Kind::Emoji => "server_emojis",
            Kind::Sticker => "server_stickers",
        }
    }
    fn word(self) -> &'static str {
        match self {
            Kind::Emoji => "emoji",
            Kind::Sticker => "sticker",
        }
    }
    /// The ws ops of the create, update and delete broadcasts.
    fn ops(self) -> [&'static str; 3] {
        match self {
            Kind::Emoji => [
                "server_emoji_create",
                "server_emoji_update",
                "server_emoji_delete",
            ],
            Kind::Sticker => [
                "server_sticker_create",
                "server_sticker_update",
                "server_sticker_delete",
            ],
        }
    }
    fn subdir(self) -> &'static str {
        match self {
            Kind::Emoji => "emojis",
            Kind::Sticker => "stickers",
        }
    }
    fn columns(self) -> &'static str {
        match self {
            Kind::Emoji => {
                "e.id, e.server_id, e.name, e.display_name, e.animated, e.file_url, e.animated_url, e.copyable, e.cloned_from, e.created_by, (EXTRACT(EPOCH FROM e.created_at) * 1000000)::bigint, '', '[]'"
            }
            Kind::Sticker => {
                "e.id, e.server_id, e.name, e.display_name, e.animated, e.file_url, e.animated_url, e.copyable, e.cloned_from, e.created_by, (EXTRACT(EPOCH FROM e.created_at) * 1000000)::bigint, e.description, e.tags"
            }
        }
    }
}

/// models.ServerEmoji / models.ServerSticker.
#[derive(Clone)]
pub struct Expr {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub animated: bool,
    pub url: String,
    pub animated_url: Option<String>,
    pub copyable: bool,
    pub cloned_from: Option<String>,
    pub created_by: Option<String>,
    pub created_at: String,
}

fn tags_json(tags: &[String]) -> String {
    let items: Vec<String> = tags.iter().map(|t| goresp::json_string(t)).collect();
    format!("[{}]", items.join(","))
}

impl Expr {
    /// The JSON field order of each model.
    fn json(&self, kind: Kind) -> String {
        let o = Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("name", &self.name)
            .str("display_name", &self.display_name);
        match kind {
            Kind::Emoji => o
                .bool("animated", self.animated)
                .str("url", &self.url)
                .opt_str("animated_url", self.animated_url.as_deref())
                .bool("copyable", self.copyable)
                .opt_str("created_by", self.created_by.as_deref())
                .opt_str("cloned_from", self.cloned_from.as_deref())
                .str("created_at", &self.created_at)
                .finish(),
            Kind::Sticker => o
                .str("description", &self.description)
                .raw("tags", &tags_json(&self.tags))
                .bool("animated", self.animated)
                .str("url", &self.url)
                .opt_str("animated_url", self.animated_url.as_deref())
                .bool("copyable", self.copyable)
                .opt_str("cloned_from", self.cloned_from.as_deref())
                .opt_str("created_by", self.created_by.as_deref())
                .str("created_at", &self.created_at)
                .finish(),
        }
    }
}

// ---------------------------------------------------------------- errors

/// The errors the expression handlers map to their own texts.
#[derive(Debug)]
pub enum ExprError {
    NameInvalid,
    DisplayNameInvalid,
    DescriptionInvalid,
    TagsInvalid,
    NameTaken,
    LimitReached,
    LicenseCreatorOnly,
    LicenseLocked,
    SourceInvalid,
    NotFound,
    NotCopyable,
    SameServer,
    Busy,
    Go(GoError),
}

fn internal(text: impl Into<String>) -> ExprError {
    ExprError::Go(GoError::chain(Sentinel::Internal, text))
}

fn db(e: sqlx::Error) -> ExprError {
    internal(err_text(&e))
}

/// writeEmojiError / writeStickerError, behind writeCloneError's table.
fn write_error(kind: Kind, err: &ExprError, request_id: &str) -> Response<Body> {
    let w = kind.word();
    let code = |status: StatusCode, msg: &str, code: &str| error_code(status, msg, code);
    match err {
        ExprError::SourceInvalid => {
            code(StatusCode::BAD_REQUEST, "invalid source_id", "BAD_REQUEST")
        }
        ExprError::NotFound => code(
            StatusCode::NOT_FOUND,
            "expression not found",
            "EXPRESSION_NOT_FOUND",
        ),
        ExprError::NotCopyable => code(
            StatusCode::FORBIDDEN,
            "this expression is not copyable",
            "EXPRESSION_NOT_COPYABLE",
        ),
        ExprError::SameServer => code(
            StatusCode::BAD_REQUEST,
            "the expression already belongs to this server",
            "EXPRESSION_CLONE_SAME_SERVER",
        ),
        ExprError::NameInvalid => code(
            StatusCode::BAD_REQUEST,
            &format!("{w} name must be 2-32 characters of a-z, 0-9 and _"),
            "EXPRESSION_NAME_INVALID",
        ),
        ExprError::DisplayNameInvalid => code(
            StatusCode::BAD_REQUEST,
            "display name must be 1-32 characters without control or formatting characters",
            "EXPRESSION_DISPLAY_NAME_INVALID",
        ),
        ExprError::DescriptionInvalid if kind == Kind::Sticker => code(
            StatusCode::BAD_REQUEST,
            "description must be at most 100 characters on one line without control or formatting characters",
            "EXPRESSION_DESCRIPTION_INVALID",
        ),
        ExprError::TagsInvalid if kind == Kind::Sticker => code(
            StatusCode::BAD_REQUEST,
            "at most 5 tags of 1-20 characters, without commas, control or formatting characters",
            "EXPRESSION_TAGS_INVALID",
        ),
        ExprError::DescriptionInvalid => goresp::error(
            &GoError::new(
                Sentinel::BadRequest,
                "description must be at most 100 characters on one line without control or formatting characters",
            ),
            request_id,
        ),
        ExprError::TagsInvalid => goresp::error(
            &GoError::new(
                Sentinel::BadRequest,
                "at most 5 tags of 1-20 characters, without commas, control or formatting characters",
            ),
            request_id,
        ),
        ExprError::NameTaken => code(
            StatusCode::CONFLICT,
            &format!(
                "{} {w} with this name already exists in this server",
                if kind == Kind::Emoji { "an" } else { "a" }
            ),
            "EXPRESSION_NAME_TAKEN",
        ),
        ExprError::LimitReached => code(
            StatusCode::BAD_REQUEST,
            &format!("this server has reached its {w} limit"),
            "EXPRESSION_LIMIT_REACHED",
        ),
        ExprError::LicenseCreatorOnly => code(
            StatusCode::FORBIDDEN,
            &format!("only the {w}'s creator can change whether it is copyable"),
            "EXPRESSION_LICENSE_CREATOR_ONLY",
        ),
        ExprError::LicenseLocked => code(
            StatusCode::FORBIDDEN,
            &format!("this {w} is a copy; its licence cannot be changed"),
            "EXPRESSION_LICENSE_LOCKED",
        ),
        ExprError::Busy => busy(),
        ExprError::Go(e) => {
            if e.sentinel == Sentinel::Internal {
                eprintln!(
                    "ERROR server error request_id={request_id} err={}",
                    e.message()
                );
            }
            goresp::error(e, request_id)
        }
    }
}

/// writeUploadError's ErrImageBusy branch.
pub fn busy() -> Response<Body> {
    let mut res = error_message(
        StatusCode::SERVICE_UNAVAILABLE,
        "image processing is busy, please retry",
    );
    if let Ok(v) = axum::http::HeaderValue::from_str("5") {
        res.headers_mut().insert("retry-after", v);
    }
    res
}

/// imagePipelineError: the image errors a client can act on keep their
/// text, everything else is "only image files are allowed".
pub fn pipeline_error(err: ImageError) -> ExprError {
    match err {
        ImageError::Busy => ExprError::Busy,
        ImageError::Invalid => ExprError::Go(GoError::new(
            Sentinel::BadRequest,
            "only image files are allowed (jpeg, png, gif, webp)",
        )),
        other => ExprError::Go(GoError::new(Sentinel::BadRequest, other.text())),
    }
}

// ---------------------------------------------------------------- request rules

fn steering(s: &str) -> bool {
    crate::auth::validate::contains_steering_chars(s)
}

/// models.ValidExpressionSlug: ^[a-z0-9_]{2,32}$.
pub fn valid_slug(s: &str) -> bool {
    (2..=32).contains(&s.len())
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// models.SlugifyExpressionName.
pub fn slugify(s: &str) -> Option<String> {
    let mut b = String::new();
    let mut last_underscore = false;
    for c in s.chars() {
        let mut r = match c {
            'ç' | 'Ç' => 'c',
            'ğ' | 'Ğ' => 'g',
            'ı' | 'İ' | 'î' => 'i',
            'ö' | 'Ö' => 'o',
            'ş' | 'Ş' => 's',
            'ü' | 'Ü' | 'û' => 'u',
            'â' => 'a',
            c => c,
        };
        r = r.to_ascii_lowercase();
        if matches!(r, ' ' | '\t' | '\r' | '\n' | '-' | '.') {
            r = '_';
        }
        if r == '_' {
            if last_underscore {
                continue;
            }
            last_underscore = true;
        } else if r.is_ascii_lowercase() || r.is_ascii_digit() {
            last_underscore = false;
        } else {
            continue;
        }
        b.push(r);
    }
    let mut out = b.trim_matches('_').to_string();
    if out.len() > 32 {
        out = out[..32].trim_end_matches('_').to_string();
    }
    (out.len() >= 2).then_some(out)
}

fn display_name(s: &str) -> Result<String, ExprError> {
    let s = s.trim();
    let n = s.chars().count();
    if !(1..=32).contains(&n) || steering(s) {
        return Err(ExprError::DisplayNameInvalid);
    }
    Ok(s.to_string())
}

fn description(s: &str) -> Result<String, ExprError> {
    let s = s.trim();
    if s.chars().count() > 100 || steering(s) {
        return Err(ExprError::DescriptionInvalid);
    }
    Ok(s.to_string())
}

/// models.NormalizeStickerTags.
fn normalize_tags(input: &[String]) -> Result<Vec<String>, ExprError> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in input {
        let tag = raw.trim();
        if tag.is_empty() {
            continue;
        }
        if tag.contains(',') || tag.chars().count() > 20 || steering(tag) {
            return Err(ExprError::TagsInvalid);
        }
        let key = tag.to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(tag.to_string());
    }
    if out.len() > 5 {
        return Err(ExprError::TagsInvalid);
    }
    Ok(out)
}

/// CreateEmojiRequest / CreateStickerRequest.
pub struct CreateRequest {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub tags: Vec<String>,
    pub copyable: bool,
    pub cloned_from: String,
}

impl CreateRequest {
    fn validate(&mut self, kind: Kind) -> Result<(), ExprError> {
        let dn = display_name(&self.display_name)?;
        self.display_name = dn.clone();
        let name = self.name.trim();
        self.name = if name.is_empty() {
            slugify(&dn).ok_or(ExprError::NameInvalid)?
        } else if valid_slug(name) {
            name.to_string()
        } else {
            return Err(ExprError::NameInvalid);
        };
        if kind == Kind::Sticker {
            self.description = description(&self.description)?;
            self.tags = normalize_tags(&self.tags)?;
        }
        Ok(())
    }
}

/// UpdateEmojiRequest / UpdateStickerRequest.
#[derive(Default)]
struct UpdateRequest {
    name: Option<String>,
    display_name: Option<String>,
    description: Option<String>,
    tags: Option<Vec<String>>,
    copyable: Option<bool>,
}

impl UpdateRequest {
    fn validate(&mut self, kind: Kind) -> Result<(), ExprError> {
        let sticker_fields =
            kind == Kind::Sticker && (self.description.is_some() || self.tags.is_some());
        if self.name.is_none()
            && self.display_name.is_none()
            && self.copyable.is_none()
            && !sticker_fields
        {
            return Err(ExprError::Go(GoError::new(
                Sentinel::BadRequest,
                "at least one field is required",
            )));
        }
        if let Some(n) = &self.name {
            let n = n.trim();
            if !valid_slug(n) {
                return Err(ExprError::NameInvalid);
            }
            self.name = Some(n.to_string());
        }
        if let Some(d) = &self.display_name {
            self.display_name = Some(display_name(d)?);
        }
        if kind == Kind::Sticker {
            if let Some(d) = &self.description {
                self.description = Some(description(d)?);
            }
            if let Some(t) = &self.tags {
                self.tags = Some(normalize_tags(t)?);
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------- JSON bodies

/// One struct field as encoding/json fills it.
enum Slot<'a> {
    OptStr(&'a mut Option<String>),
    Str(&'a mut String),
    OptBool(&'a mut Option<bool>),
    OptStrList(&'a mut Option<Vec<String>>),
}

/// json.NewDecoder(MaxBytesReader(body, max)).Decode(&req): the first value
/// within the cap, into the named fields (keys matched as Go matches them);
/// false for any decode or type error.
fn decode_into(body: &[u8], max: usize, names: &[&str], slots: &mut [Slot]) -> bool {
    let body = &body[..body.len().min(max)];
    let Ok(value) = gojson::first_value(body) else {
        return false;
    };
    let members = match value {
        Value::Null => return true,
        Value::Object(m) => m,
        _ => return false,
    };
    let mut ok = true;
    for (key, v) in members {
        let Some(i) = gojson::field_index(names, &key) else {
            continue;
        };
        match (&mut slots[i], v) {
            (Slot::OptStr(s), Value::Null) => **s = None,
            (Slot::OptStr(s), Value::Str(v)) => **s = Some(v),
            (Slot::Str(_), Value::Null) => {}
            (Slot::Str(s), Value::Str(v)) => **s = v,
            (Slot::OptBool(s), Value::Null) => **s = None,
            (Slot::OptBool(s), Value::Bool(v)) => **s = Some(v),
            (Slot::OptStrList(s), Value::Null) => **s = None,
            (Slot::OptStrList(s), Value::Array(items)) => {
                let mut list = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        Value::Str(t) => list.push(t),
                        Value::Null => list.push(String::new()),
                        _ => ok = false,
                    }
                }
                **s = Some(list);
            }
            _ => ok = false,
        }
    }
    ok
}

// ---------------------------------------------------------------- repository

fn go_bool(v: i64) -> Result<bool, ExprError> {
    // database/sql converts the integer through strconv.ParseBool.
    match v {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(internal(format!(
            "sql: Scan error: converting driver.Value type int64 (\"{v}\") to a bool: invalid syntax"
        ))),
    }
}

fn scan(row: &sqlx::postgres::PgRow) -> Result<Expr, ExprError> {
    let tags_raw: String = row.try_get(12).map_err(db)?;
    // decodeStickerTags: unreadable or null text is no tags.
    let tags = match gojson::parse_document(tags_raw.as_bytes()) {
        Some(Value::Array(items)) => {
            let mut out = Vec::new();
            let mut good = true;
            for item in items {
                match item {
                    Value::Str(s) => out.push(s),
                    Value::Null => out.push(String::new()),
                    _ => good = false,
                }
            }
            if good { out } else { Vec::new() }
        }
        _ => Vec::new(),
    };
    Ok(Expr {
        id: row.try_get(0).map_err(db)?,
        server_id: row.try_get(1).map_err(db)?,
        name: row.try_get(2).map_err(db)?,
        display_name: row.try_get(3).map_err(db)?,
        animated: go_bool(row.try_get(4).map_err(db)?)?,
        url: row.try_get(5).map_err(db)?,
        animated_url: row.try_get(6).map_err(db)?,
        copyable: go_bool(row.try_get(7).map_err(db)?)?,
        cloned_from: row.try_get(8).map_err(db)?,
        created_by: row.try_get(9).map_err(db)?,
        created_at: crate::gotime::rfc3339_nano(row.try_get(10).map_err(db)?),
        description: row.try_get(11).map_err(db)?,
        tags,
    })
}

async fn get_one(
    conn: &mut PgConnection,
    kind: Kind,
    id: &str,
    server: Option<&str>,
) -> Result<Expr, ExprError> {
    let mut sql = format!(
        "SELECT {} FROM {} e WHERE e.id = $1",
        kind.columns(),
        kind.table()
    );
    if server.is_some() {
        sql.push_str(" AND e.server_id = $2");
    }
    let mut q = sqlx::query(AssertSqlSafe(sql)).bind(id);
    if let Some(s) = server {
        q = q.bind(s);
    }
    match q.fetch_optional(&mut *conn).await.map_err(db)? {
        Some(row) => scan(&row),
        None => Err(ExprError::Go(GoError::new(
            Sentinel::NotFound,
            format!("{} not found", kind.word()),
        ))),
    }
}

async fn list(conn: &mut PgConnection, kind: Kind, server: &str) -> Result<Vec<Expr>, ExprError> {
    let sql = format!(
        "SELECT {} FROM {} e WHERE e.server_id = $1 ORDER BY e.name",
        kind.columns(),
        kind.table()
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(server)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    rows.iter().map(scan).collect()
}

async fn list_for_user(
    conn: &mut PgConnection,
    kind: Kind,
    user: &str,
) -> Result<Vec<Expr>, ExprError> {
    let sql = format!(
        "SELECT {} FROM {} e JOIN server_members m ON m.server_id = e.server_id WHERE m.user_id = $1 ORDER BY e.server_id, e.name",
        kind.columns(),
        kind.table()
    );
    let rows = sqlx::query(AssertSqlSafe(sql))
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(db)?;
    rows.iter().map(scan).collect()
}

fn unique(e: &sqlx::Error) -> bool {
    matches!(e, sqlx::Error::Database(d) if d.code().as_deref() == Some("23505"))
}

fn tags_text(tags: &[String]) -> String {
    tags_json(tags)
}

async fn insert_with_cap(
    conn: &mut PgConnection,
    kind: Kind,
    e: &mut Expr,
    cap: i64,
) -> Result<(), ExprError> {
    let done = match kind {
        Kind::Emoji => sqlx::query(
            "INSERT INTO server_emojis (id, server_id, name, display_name, animated, file_url, animated_url, copyable, cloned_from, created_by) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10 \
             WHERE (SELECT COUNT(*) FROM server_emojis WHERE server_id = $2 AND animated = $5) < $11",
        )
        .bind(&e.id)
        .bind(&e.server_id)
        .bind(&e.name)
        .bind(&e.display_name)
        .bind(i64::from(e.animated))
        .bind(&e.url)
        .bind(&e.animated_url)
        .bind(i64::from(e.copyable))
        .bind(&e.cloned_from)
        .bind(&e.created_by)
        .bind(cap)
        .execute(&mut *conn)
        .await,
        Kind::Sticker => sqlx::query(
            "INSERT INTO server_stickers (id, server_id, name, display_name, description, tags, animated, file_url, animated_url, copyable, cloned_from, created_by) \
             SELECT $1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12 \
             WHERE (SELECT COUNT(*) FROM server_stickers WHERE server_id = $2) < $13",
        )
        .bind(&e.id)
        .bind(&e.server_id)
        .bind(&e.name)
        .bind(&e.display_name)
        .bind(&e.description)
        .bind(tags_text(&e.tags))
        .bind(i64::from(e.animated))
        .bind(&e.url)
        .bind(&e.animated_url)
        .bind(i64::from(e.copyable))
        .bind(&e.cloned_from)
        .bind(&e.created_by)
        .bind(cap)
        .execute(&mut *conn)
        .await,
    };
    let done = match done {
        Ok(d) => d,
        Err(err) if unique(&err) => return Err(ExprError::NameTaken),
        Err(err) => {
            return Err(internal(format!(
                "failed to create {}: {err}",
                kind.word(),
                err = err_text(&err)
            )));
        }
    };
    if done.rows_affected() == 0 {
        return Err(ExprError::LimitReached);
    }
    let sql = format!(
        "SELECT (EXTRACT(EPOCH FROM created_at) * 1000000)::bigint FROM {} WHERE id = $1",
        kind.table()
    );
    if let Ok(micros) = sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql))
        .bind(&e.id)
        .fetch_one(&mut *conn)
        .await
    {
        e.created_at = crate::gotime::rfc3339_nano(micros);
    }
    Ok(())
}

// ---------------------------------------------------------------- service

fn random_id() -> String {
    let mut b = [0u8; 8];
    let _ = getrandom::fill(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The step of a temp-file publish that failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PublishStep {
    /// os.CreateTemp.
    Create,
    /// The write, and the fsync where the caller asks for one. A close error
    /// is seen only through that fsync: std drops the handle without reporting.
    Write,
    /// os.Rename.
    Rename,
}

/// The exclusive create of `tmp`, the write, the close and the rename onto
/// `dest`, as one unit on the blocking pool: std::fs reports a failed write
/// (a tokio File only buffers it), and a request dropped while this runs
/// cannot stop between the steps, so `tmp` is always renamed or removed.
/// The handle is closed before the rename or remove; Windows refuses both
/// on an open one.
pub(crate) async fn publish_atomic(
    tmp: std::path::PathBuf,
    dest: std::path::PathBuf,
    data: Vec<u8>,
    sync: bool,
) -> Result<(), (PublishStep, std::io::Error)> {
    let job = tokio::task::spawn_blocking(move || {
        publish_blocking(&tmp, &dest, |f| {
            std::io::Write::write_all(f, &data)?;
            if sync { f.sync_all() } else { Ok(()) }
        })
    });
    match job.await {
        Ok(done) => done,
        Err(e) => Err((PublishStep::Write, std::io::Error::other(e))),
    }
}

/// publish_atomic's steps; `write` fills the new file.
fn publish_blocking(
    tmp: &std::path::Path,
    dest: &std::path::Path,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), (PublishStep, std::io::Error)> {
    let mut f = crate::gofs::private_file()
        .create_new(true)
        .open(tmp)
        .map_err(|e| (PublishStep::Create, e))?;
    let written = write(&mut f);
    drop(f);
    if let Err(e) = written {
        let _ = std::fs::remove_file(tmp);
        return Err((PublishStep::Write, e));
    }
    if let Err(e) = std::fs::rename(tmp, dest) {
        let _ = std::fs::remove_file(tmp);
        return Err((PublishStep::Rename, e));
    }
    Ok(())
}

/// publishExpressionFile: a temp file in the directory, renamed into place.
async fn publish_file(
    dir: &std::path::Path,
    subdir: &str,
    name: &str,
    data: &[u8],
) -> Result<String, ExprError> {
    let dest = dir.join(name);
    let tmp = dir.join(format!(".upload-{}", random_id()));
    publish_atomic(tmp, dest, data.to_vec(), false)
        .await
        .map_err(|(step, e)| {
            let what = match step {
                PublishStep::Create => "create",
                PublishStep::Write => "write",
                PublishStep::Rename => "publish",
            };
            internal(format!(
                "failed to {what} expression file: {e}",
                e = err_text(&e)
            ))
        })?;
    Ok(format!("/api/uploads/{subdir}/{name}"))
}

/// EmojiService.PrecheckCreate / StickerService.PrecheckCreate.
async fn precheck(
    conn: &mut PgConnection,
    kind: Kind,
    server: &str,
    req: &CreateRequest,
) -> Result<(), ExprError> {
    if kind == Kind::Emoji {
        let row = sqlx::query(
            "SELECT COALESCE(SUM(CASE WHEN animated = 0 THEN 1 ELSE 0 END), 0)::bigint, \
                    COALESCE(SUM(CASE WHEN animated = 0 THEN 0 ELSE 1 END), 0)::bigint \
             FROM server_emojis WHERE server_id = $1",
        )
        .bind(server)
        .fetch_one(&mut *conn)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to count server emojis: {e}",
                e = err_text(&e)
            ))
        })?;
        let s: i64 = row.try_get(0).map_err(db)?;
        let a: i64 = row.try_get(1).map_err(db)?;
        if s >= MAX_STATIC_EMOJIS && a >= MAX_ANIMATED_EMOJIS {
            return Err(ExprError::LimitReached);
        }
    }
    let existing = list(conn, kind, server).await?;
    if kind == Kind::Sticker && existing.len() as i64 >= MAX_STICKERS {
        return Err(ExprError::LimitReached);
    }
    if existing.iter().any(|e| e.name == req.name) {
        return Err(ExprError::NameTaken);
    }
    Ok(())
}

/// EmojiService.Create / StickerService.Create.
#[allow(clippy::too_many_arguments)]
async fn create(
    app: &App,
    conn: &mut PgConnection,
    kind: Kind,
    server: &str,
    user: &str,
    req: &CreateRequest,
    static_png: &[u8],
    animated: Option<&[u8]>,
) -> Result<Expr, ExprError> {
    let upload_dir = &app.uploads.upload_dir;
    if upload_dir.is_empty() {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            format!("{} upload directory not configured", kind.word()),
        )));
    }
    if static_png.is_empty() {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            format!("static {} image missing", kind.word()),
        )));
    }
    let id = random_id();
    let dir = std::path::Path::new(upload_dir).join(kind.subdir());
    crate::gofs::mkdir_all_async(&dir, 0o750)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to create {} directory: {e}",
                kind.word(),
                e = err_text(&e)
            ))
        })?;
    let mut e = Expr {
        id: id.clone(),
        server_id: server.to_string(),
        name: req.name.clone(),
        display_name: req.display_name.clone(),
        description: req.description.clone(),
        tags: req.tags.clone(),
        animated: animated.is_some(),
        url: String::new(),
        animated_url: None,
        copyable: req.copyable,
        cloned_from: None,
        created_by: Some(user.to_string()),
        created_at: String::new(),
    };
    if !req.cloned_from.is_empty() {
        e.cloned_from = Some(req.cloned_from.clone());
        e.copyable = false;
    }
    let mut written: Vec<String> = Vec::new();
    e.url = publish_file(&dir, kind.subdir(), &format!("{id}.png"), static_png).await?;
    written.push(e.url.clone());
    let mut cap = match kind {
        Kind::Emoji => MAX_STATIC_EMOJIS,
        Kind::Sticker => MAX_STICKERS,
    };
    if let Some(anim) = animated {
        match publish_file(&dir, kind.subdir(), &format!("{id}.gif"), anim).await {
            Ok(url) => {
                written.push(url.clone());
                e.animated_url = Some(url);
            }
            Err(err) => {
                super::remove_files_by_url(upload_dir, &written).await;
                return Err(err);
            }
        }
        if kind == Kind::Emoji {
            cap = MAX_ANIMATED_EMOJIS;
        }
    }
    if let Err(err) = insert_with_cap(conn, kind, &mut e, cap).await {
        super::remove_files_by_url(upload_dir, &written).await;
        return Err(err);
    }
    let json = e.json(kind);
    Hub.to_server(server, kind.ops()[0], || json);
    Ok(e)
}

/// EmojiService.Update / StickerService.Update.
async fn update(
    conn: &mut PgConnection,
    kind: Kind,
    server: &str,
    id: &str,
    user: &str,
    req: &UpdateRequest,
) -> Result<Expr, ExprError> {
    let mut e = get_one(conn, kind, id, Some(server)).await?;
    if let Some(c) = req.copyable
        && c != e.copyable
    {
        if e.cloned_from.is_some() {
            return Err(ExprError::LicenseLocked);
        }
        let creator = e.created_by.as_deref() == Some(user);
        let orphan_off = e.created_by.is_none() && !c;
        if !creator && !orphan_off {
            return Err(ExprError::LicenseCreatorOnly);
        }
        e.copyable = c;
    }
    if let Some(n) = &req.name {
        e.name = n.clone();
    }
    if let Some(d) = &req.display_name {
        e.display_name = d.clone();
    }
    if kind == Kind::Sticker {
        if let Some(d) = &req.description {
            e.description = d.clone();
        }
        if let Some(t) = &req.tags {
            e.tags = t.clone();
        }
    }
    let done = match kind {
        Kind::Emoji => sqlx::query(
            "UPDATE server_emojis SET name = $1, display_name = $2, copyable = $3 WHERE id = $4 AND server_id = $5",
        )
        .bind(&e.name)
        .bind(&e.display_name)
        .bind(i64::from(e.copyable))
        .bind(&e.id)
        .bind(&e.server_id)
        .execute(&mut *conn)
        .await,
        Kind::Sticker => sqlx::query(
            "UPDATE server_stickers SET name = $1, display_name = $2, description = $3, tags = $4, copyable = $5 WHERE id = $6 AND server_id = $7",
        )
        .bind(&e.name)
        .bind(&e.display_name)
        .bind(&e.description)
        .bind(tags_text(&e.tags))
        .bind(i64::from(e.copyable))
        .bind(&e.id)
        .bind(&e.server_id)
        .execute(&mut *conn)
        .await,
    };
    match done {
        Ok(d) if d.rows_affected() == 0 => {
            return Err(ExprError::Go(GoError::new(
                Sentinel::NotFound,
                format!("{} not found", kind.word()),
            )));
        }
        Ok(_) => {}
        Err(err) if unique(&err) => return Err(ExprError::NameTaken),
        Err(err) => {
            return Err(internal(format!(
                "failed to update {}: {err}",
                kind.word(),
                err = err_text(&err)
            )));
        }
    }
    let json = e.json(kind);
    Hub.to_server(server, kind.ops()[1], || json);
    Ok(e)
}

/// EmojiService.Delete / StickerService.Delete.
async fn delete(
    app: &App,
    conn: &mut PgConnection,
    kind: Kind,
    server: &str,
    id: &str,
) -> Result<(), ExprError> {
    let e = get_one(conn, kind, id, Some(server)).await?;
    let sql = format!(
        "DELETE FROM {} WHERE id = $1 AND server_id = $2",
        kind.table()
    );
    let done = sqlx::query(AssertSqlSafe(sql))
        .bind(id)
        .bind(server)
        .execute(&mut *conn)
        .await
        .map_err(|err| {
            internal(format!(
                "failed to delete {}: {err}",
                kind.word(),
                err = err_text(&err)
            ))
        })?;
    if done.rows_affected() == 0 {
        return Err(ExprError::Go(GoError::new(
            Sentinel::NotFound,
            format!("{} not found", kind.word()),
        )));
    }
    let mut urls = vec![e.url];
    urls.extend(e.animated_url);
    super::remove_files_by_url(&app.uploads.upload_dir, &urls).await;
    Hub.to_server(server, kind.ops()[2], || {
        Obj::new().str("id", id).str("server_id", server).finish()
    });
    Ok(())
}

// ---------------------------------------------------------------- handlers

fn list_json(kind: Kind, items: &[Expr]) -> String {
    let parts: Vec<String> = items.iter().map(|e| e.json(kind)).collect();
    format!("[{}]", parts.join(","))
}

async fn conn(app: &App) -> Result<sqlx::pool::PoolConnection<sqlx::Postgres>, ExprError> {
    app.state.pool.acquire().await.map_err(db)
}

fn user_id(ctx: &Ctx) -> String {
    ctx.user.as_ref().map(|u| u.id.clone()).unwrap_or_default()
}

/// uploadRateLimited: the upload limiter shared with message attachments.
pub(super) fn rate_limited(app: &App, user: &str) -> Option<Response<Body>> {
    let limiter = &app.messages.upload_limiter;
    if limiter.allow(user) {
        return None;
    }
    let secs = limiter.cooldown_seconds(user);
    Some(with_retry_after(
        error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many uploads, please wait {}",
                format_retry_message(secs)
            ),
        ),
        secs,
    ))
}

macro_rules! try_expr {
    ($kind:expr, $rid:expr, $e:expr) => {
        match $e {
            Ok(v) => v,
            Err(err) => return write_error($kind, &err, $rid),
        }
    };
}

fn list_handler(kind: Kind, app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let mut c = try_expr!(kind, &rid, conn(&app).await);
        let items = try_expr!(kind, &rid, list(&mut c, kind, &ctx.server_id).await);
        goresp::success(StatusCode::OK, &list_json(kind, &items))
    })
}

fn list_mine_handler(kind: Kind, app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = user_id(&ctx);
        let mut c = try_expr!(kind, &rid, conn(&app).await);
        let items = try_expr!(kind, &rid, list_for_user(&mut c, kind, &user).await);
        goresp::success(StatusCode::OK, &list_json(kind, &items))
    })
}

fn create_handler(kind: Kind, app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = user_id(&ctx);
        let server = ctx.server_id.clone();
        if let Some(res) = rate_limited(&app, &user) {
            return res;
        }
        let Ok(form) = super::multipart::parse_limited(&mut ctx, MAX_UPLOAD).await else {
            return error_message(StatusCode::BAD_REQUEST, "failed to parse multipart form");
        };
        let Some(file) = form.file("file") else {
            return error_message(StatusCode::BAD_REQUEST, "file field is required");
        };
        if file.size() > MAX_UPLOAD {
            return error_message(StatusCode::BAD_REQUEST, "file too large (max 512KB)");
        }
        let copyable = match form.value("copyable") {
            "" | "false" => false,
            "true" => true,
            _ => {
                return error_message(StatusCode::BAD_REQUEST, "copyable must be true or false");
            }
        };
        let raw_tags = form.value("tags");
        let mut req = CreateRequest {
            name: form.value("name").to_string(),
            display_name: form.value("display_name").to_string(),
            description: if kind == Kind::Sticker {
                form.value("description").to_string()
            } else {
                String::new()
            },
            tags: if kind == Kind::Sticker && !raw_tags.is_empty() {
                raw_tags.split(',').map(str::to_string).collect()
            } else {
                Vec::new()
            },
            copyable,
            cloned_from: String::new(),
        };
        try_expr!(kind, &rid, req.validate(kind));
        let mut c = try_expr!(kind, &rid, conn(&app).await);
        try_expr!(kind, &rid, precheck(&mut c, kind, &server, &req).await);
        let profile = match kind {
            Kind::Emoji => Profile::Emoji,
            Kind::Sticker => Profile::Sticker,
        };
        let img = match image::process_expression(file.data.clone(), profile).await {
            Ok(img) => img,
            Err(ImageError::AnimatedTooLarge(_)) => {
                let msg = match kind {
                    Kind::Emoji => "animated emoji is too large after processing (max 512KB)",
                    Kind::Sticker => "animated sticker is too large after processing (max 1MB)",
                };
                return error_code(StatusCode::BAD_REQUEST, msg, "BAD_REQUEST");
            }
            Err(err) => return write_error(kind, &pipeline_error(err), &rid),
        };
        let e = try_expr!(
            kind,
            &rid,
            create(
                &app,
                &mut c,
                kind,
                &server,
                &user,
                &req,
                &img.static_png,
                img.animated.as_deref()
            )
            .await
        );
        goresp::success(StatusCode::CREATED, &e.json(kind))
    })
}

fn update_handler(kind: Kind, app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = user_id(&ctx);
        let server = ctx.server_id.clone();
        let id = ctx.path_value(match kind {
            Kind::Emoji => "emojiId",
            Kind::Sticker => "stickerId",
        });
        let body = read_body(&mut ctx, PATCH_MAX + 1).await;
        let mut req = UpdateRequest::default();
        let decoded = {
            let UpdateRequest {
                name,
                display_name,
                description,
                tags,
                copyable,
            } = &mut req;
            match kind {
                Kind::Emoji => decode_into(
                    &body,
                    PATCH_MAX,
                    &["name", "display_name", "copyable"],
                    &mut [
                        Slot::OptStr(name),
                        Slot::OptStr(display_name),
                        Slot::OptBool(copyable),
                    ],
                ),
                Kind::Sticker => decode_into(
                    &body,
                    PATCH_MAX,
                    &["name", "display_name", "description", "tags", "copyable"],
                    &mut [
                        Slot::OptStr(name),
                        Slot::OptStr(display_name),
                        Slot::OptStr(description),
                        Slot::OptStrList(tags),
                        Slot::OptBool(copyable),
                    ],
                ),
            }
        };
        if !decoded {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        try_expr!(kind, &rid, req.validate(kind));
        let mut c = try_expr!(kind, &rid, conn(&app).await);
        let e = try_expr!(
            kind,
            &rid,
            update(&mut c, kind, &server, &id, &user, &req).await
        );
        goresp::success(StatusCode::OK, &e.json(kind))
    })
}

fn delete_handler(kind: Kind, app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let server = ctx.server_id.clone();
        let id = ctx.path_value(match kind {
            Kind::Emoji => "emojiId",
            Kind::Sticker => "stickerId",
        });
        let mut c = match conn(&app).await {
            Ok(c) => c,
            Err(ExprError::Go(e)) => return goresp::error(&e, &rid),
            Err(_) => return goresp::error(&GoError::bare(Sentinel::Internal), &rid),
        };
        match delete(&app, &mut c, kind, &server, &id).await {
            Ok(()) => {
                let mut res = Response::new(Body::empty());
                *res.status_mut() = StatusCode::NO_CONTENT;
                res
            }
            // pkg.Error: the error's own text, never the handler table.
            Err(ExprError::Go(e)) => {
                if e.sentinel == Sentinel::Internal {
                    eprintln!("ERROR server error request_id={rid} err={}", e.message());
                }
                goresp::error(&e, &rid)
            }
            Err(_) => goresp::error(&GoError::bare(Sentinel::Internal), &rid),
        }
    })
}

// ---------------------------------------------------------------- clone

/// readOwnExpressionFile.
async fn read_own_file(
    upload_dir: &str,
    file_url: &str,
    magic: &[u8],
) -> Result<Vec<u8>, ExprError> {
    let rel = file_url.strip_prefix("/api/uploads/").unwrap_or("");
    let valid = {
        let (dir, file) = rel.split_once('/').unwrap_or(("", ""));
        let (stem, ext) = file.split_once('.').unwrap_or(("", ""));
        matches!(dir, "emojis" | "stickers")
            && stem.len() == 16
            && stem
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
            && matches!(ext, "png" | "gif")
    };
    if !file_url.starts_with("/api/uploads/") || !valid {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "unexpected expression file url",
        )));
    }
    let Some(full) = super::safe_join(upload_dir, rel) else {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "expression file outside upload dir",
        )));
    };
    let meta = match tokio::fs::metadata(&full).await {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("WARN clone source file missing on disk");
            return Err(ExprError::NotFound);
        }
        Err(e) => {
            return Err(internal(format!(
                "failed to open expression file: {e}",
                e = err_text(&e)
            )));
        }
    };
    if !meta.is_file() || meta.len() > STORED_FILE_MAX {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "stored expression file is not a regular file within the size cap",
        )));
    }
    let data = tokio::fs::read(&full).await.map_err(|e| {
        internal(format!(
            "failed to read expression file: {e}",
            e = err_text(&e)
        ))
    })?;
    if data.len() as u64 > STORED_FILE_MAX {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "stored expression file grew past the size cap",
        )));
    }
    if !data.starts_with(magic) {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "stored expression file has an unexpected format",
        )));
    }
    Ok(data)
}

/// ExpressionCloneService.CloneEmoji / CloneSticker after the handler's
/// validation.
async fn clone_expr(
    app: &App,
    kind: Kind,
    server: &str,
    user: &str,
    source_id: &str,
    name: Option<String>,
) -> Result<Expr, ExprError> {
    let mut c = conn(app).await?;
    let src = match get_one(&mut c, kind, source_id, None).await {
        Ok(s) => s,
        Err(ExprError::Go(e)) if e.sentinel == Sentinel::NotFound => {
            return Err(ExprError::NotFound);
        }
        Err(e) => return Err(e),
    };
    // is_member reads on a connection of its own.
    drop(c);
    let member = app
        .servers
        .is_member(&src.server_id, user)
        .await
        .map_err(|e| {
            internal(format!(
                "failed to check source server membership: {e}",
                e = err_text(&e)
            ))
        })?;
    if !member {
        return Err(ExprError::NotFound);
    }
    if src.server_id == server {
        return Err(ExprError::SameServer);
    }
    if !(src.copyable && src.cloned_from.is_none()) {
        return Err(ExprError::NotCopyable);
    }
    let mut req = CreateRequest {
        name: name.unwrap_or_else(|| src.name.clone()),
        display_name: src.display_name.clone(),
        description: src.description.clone(),
        tags: src.tags.clone(),
        copyable: false,
        cloned_from: src.id.clone(),
    };
    req.validate(kind)?;
    let mut c = conn(app).await?;
    precheck(&mut c, kind, server, &req).await?;
    let upload_dir = &app.uploads.upload_dir;
    if upload_dir.is_empty() {
        return Err(ExprError::Go(GoError::new(
            Sentinel::Internal,
            "upload directory not configured",
        )));
    }
    // readSourceFiles: a missing file is logged once with the source id.
    let files = async {
        let static_png = read_own_file(upload_dir, &src.url, b"\x89PNG\r\n\x1a\n").await?;
        let animated = if src.animated {
            let Some(url) = &src.animated_url else {
                return Err(ExprError::NotFound);
            };
            Some(read_own_file(upload_dir, url, b"GIF8").await?)
        } else {
            None
        };
        Ok::<_, ExprError>((static_png, animated))
    }
    .await;
    if matches!(files, Err(ExprError::NotFound)) {
        crate::logx::Rec::warn(
            "service.expression_clone",
            "clone source file missing on disk",
        )
        .str("source_id", &src.id)
        .forward();
    }
    let (static_png, animated) = files?;
    create(
        app,
        &mut c,
        kind,
        server,
        user,
        &req,
        &static_png,
        animated.as_deref(),
    )
    .await
}

fn clone_handler(kind: Kind, app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let rid = ctx.request_id.clone();
        let user = user_id(&ctx);
        let server = ctx.server_id.clone();
        if let Some(res) = rate_limited(&app, &user) {
            return res;
        }
        let body = read_body(&mut ctx, CLONE_MAX + 1).await;
        let mut source_id = String::new();
        let mut name: Option<String> = None;
        if !decode_into(
            &body,
            CLONE_MAX,
            &["source_id", "name"],
            &mut [Slot::Str(&mut source_id), Slot::OptStr(&mut name)],
        ) {
            return error_message(StatusCode::BAD_REQUEST, "invalid request body");
        }
        // CloneExpressionRequest.Validate.
        let id_ok = source_id.len() == 16
            && source_id
                .bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        if !id_ok {
            return write_error(kind, &ExprError::SourceInvalid, &rid);
        }
        if let Some(n) = &name {
            let n = n.trim().to_string();
            if n.is_empty() {
                name = None;
            } else if !valid_slug(&n) {
                return write_error(kind, &ExprError::NameInvalid, &rid);
            } else {
                name = Some(n);
            }
        }
        match clone_expr(&app, kind, &server, &user, &source_id, name).await {
            Ok(e) => goresp::success(StatusCode::CREATED, &e.json(kind)),
            Err(err) => write_error(kind, &err, &rid),
        }
    })
}

pub fn emoji_list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    list_handler(Kind::Emoji, app, ctx)
}
pub fn emoji_list_mine(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    list_mine_handler(Kind::Emoji, app, ctx)
}
pub fn emoji_create(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    create_handler(Kind::Emoji, app, ctx)
}
pub fn emoji_update(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    update_handler(Kind::Emoji, app, ctx)
}
pub fn emoji_delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    delete_handler(Kind::Emoji, app, ctx)
}
pub fn sticker_list(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    list_handler(Kind::Sticker, app, ctx)
}
pub fn sticker_list_mine(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    list_mine_handler(Kind::Sticker, app, ctx)
}
pub fn sticker_create(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    create_handler(Kind::Sticker, app, ctx)
}
pub fn sticker_update(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    update_handler(Kind::Sticker, app, ctx)
}
pub fn sticker_delete(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    delete_handler(Kind::Sticker, app, ctx)
}
pub fn clone_emoji(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    clone_handler(Kind::Emoji, app, ctx)
}
pub fn clone_sticker(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    clone_handler(Kind::Sticker, app, ctx)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory under the system temp directory.
    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hichat-expr-{tag}-{}", random_id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    fn text(e: ExprError) -> String {
        match e {
            ExprError::Go(g) => g.message(),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[tokio::test]
    async fn publish_file_renames_into_place() {
        let dir = scratch("ok");
        let url = publish_file(&dir, "emojis", "a.png", b"png").await.unwrap();
        assert_eq!(url, "/api/uploads/emojis/a.png");
        assert_eq!(names(&dir), ["a.png"]);
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"png");
        // os.CreateTemp's mode survives the rename.
        #[cfg(unix)]
        assert_eq!(crate::gofs::mode_of(&dir.join("a.png")), 0o600);
        // os.Rename replaces an existing file.
        publish_file(&dir, "emojis", "a.png", b"next")
            .await
            .unwrap();
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), b"next");
        assert_eq!(names(&dir), ["a.png"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn publish_file_reports_each_failed_step() {
        // The temp file cannot be created: the directory is missing.
        let dir = scratch("fail");
        let missing = dir.join("gone");
        let e = text(
            publish_file(&missing, "emojis", "a.png", b"x")
                .await
                .unwrap_err(),
        );
        assert!(e.starts_with("failed to create expression file: "), "{e}");
        assert!(!missing.exists());
        // The rename fails (the name is a directory that is not empty): the
        // temp file is removed.
        std::fs::create_dir_all(dir.join("b.gif").join("x")).unwrap();
        let e = text(
            publish_file(&dir, "stickers", "b.gif", b"x")
                .await
                .unwrap_err(),
        );
        assert!(e.starts_with("failed to publish expression file: "), "{e}");
        assert_eq!(names(&dir), ["b.gif"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn publish_blocking_removes_the_temp_file_on_failure() {
        let dir = scratch("steps");
        let (tmp, dest) = (dir.join(".upload-t"), dir.join("d.png"));
        // A failed write is reported with its own error and leaves nothing.
        let (step, e) = publish_blocking(&tmp, &dest, |f| {
            std::io::Write::write_all(f, b"half")?;
            Err(std::io::Error::other("no space left on device"))
        })
        .unwrap_err();
        assert_eq!(step, PublishStep::Write);
        assert_eq!(err_text(&e), "no space left on device");
        assert!(names(&dir).is_empty());
        // The temp name is taken: nothing is written and the file that owns
        // the name stays.
        std::fs::write(&tmp, b"other").unwrap();
        let (step, e) = publish_blocking(&tmp, &dest, |_| panic!("not reached")).unwrap_err();
        assert_eq!(step, PublishStep::Create);
        assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&tmp).unwrap(), b"other");
        assert_eq!(names(&dir), [".upload-t"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slugs() {
        assert_eq!(slugify("Çılgın Kedi!").as_deref(), Some("cilgin_kedi"));
        assert_eq!(slugify(" - a"), None);
        assert_eq!(
            slugify("Party.Parrot--2").as_deref(),
            Some("party_parrot_2")
        );
        assert!(valid_slug("ab_1") && !valid_slug("A1") && !valid_slug("a"));
    }

    #[test]
    fn tags() {
        let t = |v: &[&str]| normalize_tags(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(
            t(&[" a ", "A", "", "b"]).ok(),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        assert!(t(&["a", "b", "c", "d", "e", "f"]).is_err());
        assert!(t(&["x".repeat(21).as_str()]).is_err());
    }
}
