//! The per-recipient spam inbox: handlers/spam_inbox.go,
//! services/spam_inbox_service.go, repository/sqlite_spam.go and
//! models/spam.go.
//!
//! A client that flags an incoming message records it here (quarantined);
//! restoring or dismissing it is a decision the client's other sessions hear
//! about over the hub. Every reference is re-read through the same gate a
//! normal read uses, so the inbox never reveals a message the caller cannot
//! read, and a stale revision is refused.

pub mod handlers;

use crate::devices::decode::{self, Slice};
use crate::epoch_micros;
use crate::gojson::Value;
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime;
use crate::servers::{overrides::resolve_channel, perm, repo::channel_by_id};
use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use sqlx::{PgPool, Row};

pub type SpamResult<T> = Result<T, GoError>;

pub struct Spam {
    pool: PgPool,
}

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.spam {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

fn not_found(detail: Option<&str>) -> GoError {
    match detail {
        Some(d) => GoError::new(Sentinel::NotFound, d),
        None => GoError::bare(Sentinel::NotFound),
    }
}

/// strings.TrimSpace.
fn trim_space(s: &str) -> &str {
    s.trim_matches(char::is_whitespace)
}

/// models.PermCanReadChannel.
fn can_read(p: i64) -> bool {
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

/// base64.RawURLEncoding: no padding, non-zero trailing bits tolerated.
fn raw_url() -> GeneralPurpose {
    GeneralPurpose::new(
        &base64::alphabet::URL_SAFE,
        GeneralPurposeConfig::new()
            .with_encode_padding(false)
            .with_decode_padding_mode(DecodePaddingMode::RequireNone)
            .with_decode_allow_trailing_bits(true),
    )
}

/// models.SpamInboxEntry.
#[derive(Debug, Default, Clone)]
pub struct Entry {
    pub source_kind: String,
    pub channel_id: String,
    pub message_id: String,
    pub revision: String,
    /// None is a nil slice (`null`).
    pub reasons: Option<Vec<String>>,
    pub status: String,
    pub created_at: String,
    pub unavailable: bool,
    pub server_id: String,
    pub author_id: String,
}

impl Entry {
    fn to_json(&self) -> String {
        let reasons = match &self.reasons {
            None => "null".to_string(),
            Some(v) => format!(
                "[{}]",
                v.iter()
                    .map(|r| json_string(r))
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        };
        let mut o = Obj::new()
            .str("source_kind", &self.source_kind)
            .str("channel_id", &self.channel_id)
            .str("message_id", &self.message_id)
            .str("revision", &self.revision)
            .raw("reasons", &reasons)
            .str("status", &self.status)
            .str("created_at", &self.created_at);
        if self.unavailable {
            o = o.bool("unavailable", true);
        }
        if !self.server_id.is_empty() {
            o = o.str("server_id", &self.server_id);
        }
        if !self.author_id.is_empty() {
            o = o.str("author_id", &self.author_id);
        }
        o.finish()
    }

    /// SpamInboxEntry.Validate.
    fn validate(&self, record: bool) -> Result<(), &'static str> {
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
        if record {
            let reasons = self.reasons.as_deref().unwrap_or_default();
            if reasons.is_empty() || reasons.len() > 3 {
                return Err("invalid spam reasons");
            }
            let mut seen: Vec<&str> = Vec::new();
            for r in reasons {
                if seen.contains(&r.as_str())
                    || !matches!(
                        r.as_str(),
                        "credential-link" | "mass-mention-links" | "repeated-links"
                    )
                {
                    return Err("invalid spam reason");
                }
                seen.push(r);
            }
        }
        Ok(())
    }
}

/// The strict decode of a SpamInboxEntry (DisallowUnknownFields): None is
/// any type error or unknown key.
pub fn decode_entry(value: Value) -> Option<Entry> {
    let mut e = Entry::default();
    let mut reasons: Slice<String> = Slice::new();
    let mut reasons_set = false;
    let mut reasons_null = false;
    let w = decode::walk(
        value,
        &[
            "source_kind",
            "channel_id",
            "message_id",
            "revision",
            "reasons",
            "status",
            "created_at",
            "unavailable",
            "server_id",
            "author_id",
        ],
        |i, v| match i {
            0 => decode::str(&mut e.source_kind, v),
            1 => decode::str(&mut e.channel_id, v),
            2 => decode::str(&mut e.message_id, v),
            3 => decode::str(&mut e.revision, v),
            4 => {
                reasons_set = true;
                reasons_null = matches!(v, Value::Null);
                reasons.set(v, decode::string_elem)
            }
            5 => decode::str(&mut e.status, v),
            6 => decode::str(&mut e.created_at, v),
            7 => match v {
                Value::Null => true,
                Value::Bool(b) => {
                    e.unavailable = b;
                    true
                }
                _ => false,
            },
            8 => decode::str(&mut e.server_id, v),
            _ => decode::str(&mut e.author_id, v),
        },
    );
    let list = reasons.finish();
    e.reasons = (reasons_set && !reasons_null).then_some(list);
    (w.ok && !w.unknown).then_some(e)
}

/// dbTextToRFC3339: a "2006-01-02 15:04:05" text (a fraction after the
/// seconds tolerated, as time.Parse does) in RFC 3339 seconds, anything else
/// unchanged.
fn db_text_to_rfc3339(s: &str) -> String {
    fn num(b: &[u8]) -> Option<u32> {
        b.iter()
            .all(u8::is_ascii_digit)
            .then(|| b.iter().fold(0u32, |n, d| n * 10 + u32::from(d - b'0')))
    }
    let b = s.as_bytes();
    let parsed = (|| {
        if b.len() < 19
            || b[4] != b'-'
            || b[7] != b'-'
            || b[10] != b' '
            || b[13] != b':'
            || b[16] != b':'
        {
            return None;
        }
        let rest = &b[19..];
        if !rest.is_empty()
            && (!matches!(rest[0], b'.' | b',')
                || rest.len() < 2
                || !rest[1..].iter().all(u8::is_ascii_digit))
        {
            return None;
        }
        let (y, mo, d) = (num(&b[0..4])?, num(&b[5..7])?, num(&b[8..10])?);
        let (h, mi, se) = (num(&b[11..13])?, num(&b[14..16])?, num(&b[17..19])?);
        let leap = (y % 4 == 0 && y % 100 != 0) || y % 400 == 0;
        let days = match mo {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return None,
        };
        if d < 1 || d > days || h > 23 || mi > 59 || se > 59 {
            return None;
        }
        Some(format!(
            "{}-{}-{}T{}:{}:{}Z",
            &s[0..4],
            &s[5..7],
            &s[8..10],
            &s[11..13],
            &s[14..16],
            &s[17..19]
        ))
    })();
    parsed.unwrap_or_else(|| s.to_string())
}

impl Spam {
    pub fn new(pool: PgPool) -> Spam {
        Spam { pool }
    }

    /// SpamInboxService.source: the reference's current revision; fills the
    /// entry's server (channels) and author.
    async fn source(&self, user: &str, e: &mut Entry) -> SpamResult<String> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|err| internal("conn", err))?;
        let (edited, author): (Option<i64>, String) = match e.source_kind.as_str() {
            "channel" => {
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
                let channel: String = row.try_get(0).map_err(|err| internal("scan", err))?;
                let author: Option<String> = row.try_get(1).map_err(|err| internal("scan", err))?;
                let edited: Option<i64> = row.try_get(2).map_err(|err| internal("scan", err))?;
                if channel != e.channel_id {
                    return Err(not_found(None));
                }
                let ch = channel_by_id(&mut conn, &e.channel_id)
                    .await
                    .map_err(|err| internal("get channel", err))?
                    .ok_or_else(|| not_found(None))?;
                e.server_id = ch.server_id;
                let p = resolve_channel(&mut conn, user, &e.channel_id)
                    .await
                    .map_err(|err| internal("resolve channel permissions", err))?;
                if !can_read(p) {
                    return Err(GoError::bare(Sentinel::Forbidden));
                }
                let author = author
                    .ok_or_else(|| internal("failed to get message by id", "NULL user_id"))?;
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
            _ => return Err(GoError::new(Sentinel::BadRequest, "invalid spam source")),
        };
        e.author_id = author.clone();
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

    /// SpamInboxService.Record.
    pub async fn record(&self, user: &str, mut entry: Entry) -> SpamResult<()> {
        if let Err(msg) = entry.validate(true) {
            return Err(GoError::new(Sentinel::BadRequest, msg));
        }
        let revision = self.source(user, &mut entry).await?;
        if entry.revision != revision {
            return Err(GoError::new(Sentinel::Conflict, "stale message revision"));
        }
        let reasons = format!(
            "[{}]",
            entry
                .reasons
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|r| json_string(r))
                .collect::<Vec<_>>()
                .join(",")
        );
        let res = sqlx::query(
            "INSERT INTO spam_inbox(user_id,source_kind,channel_id,message_id,revision,reasons) VALUES($1,$2,$3,$4,$5,$6) \
             ON CONFLICT(user_id,source_kind,message_id) DO UPDATE SET channel_id=excluded.channel_id,revision=excluded.revision,\
             reasons=excluded.reasons,status='quarantined',updated_at=CURRENT_TIMESTAMP WHERE spam_inbox.revision<>excluded.revision",
        )
        .bind(user)
        .bind(&entry.source_kind)
        .bind(&entry.channel_id)
        .bind(&entry.message_id)
        .bind(&entry.revision)
        .bind(&reasons)
        .execute(&self.pool)
        .await;
        match res {
            Ok(_) => Ok(()),
            Err(e) if e.to_string().contains("spam_inbox_limit") => {
                Err(GoError::new(Sentinel::BadRequest, "spam_inbox_limit"))
            }
            Err(e) => Err(internal("record", e)),
        }
    }

    /// SpamInboxService.Decide.
    pub async fn decide(&self, user: &str, mut entry: Entry, status: &str) -> SpamResult<()> {
        if let Err(msg) = entry.validate(false) {
            return Err(GoError::new(Sentinel::BadRequest, msg));
        }
        if status == "restored" {
            let revision = self.source(user, &mut entry).await?;
            if entry.revision != revision {
                return Err(GoError::new(Sentinel::Conflict, "stale message revision"));
            }
        }
        let n = sqlx::query(
            "UPDATE spam_inbox SET status=$1,updated_at=CURRENT_TIMESTAMP WHERE user_id=$2 AND source_kind=$3 AND message_id=$4 AND revision=$5",
        )
        .bind(status)
        .bind(user)
        .bind(&entry.source_kind)
        .bind(&entry.message_id)
        .bind(&entry.revision)
        .execute(&self.pool)
        .await
        .map_err(|e| internal("decide", e))?
        .rows_affected();
        if n == 0 {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        // map[string]string: keys sorted.
        let data = Obj::new()
            .str("message_id", &entry.message_id)
            .str("revision", &entry.revision)
            .str("source_kind", &entry.source_kind)
            .str("status", status)
            .str("user_id", user)
            .finish();
        crate::hub::publish::to_user(
            user,
            crate::hub::Frame {
                op: "spam_decision",
                data: &data,
                ..Default::default()
            },
        );
        Ok(())
    }

    /// SpamInboxRepository.page, then (List only) each entry re-read.
    pub async fn page(
        &self,
        user: &str,
        cursor: &str,
        limit: i64,
        decisions: bool,
    ) -> SpamResult<String> {
        let limit = if (1..=100).contains(&limit) {
            limit
        } else {
            50
        };
        let mut sql = String::from(
            "SELECT source_kind,channel_id,message_id,revision,reasons,status,created_at FROM spam_inbox WHERE user_id=$1",
        );
        sql.push_str(if decisions {
            " AND status IN ('restored','dismissed')"
        } else {
            " AND status='quarantined'"
        });
        let mut anchor: Option<[String; 3]> = None;
        if !cursor.is_empty() {
            if cursor.len() > 1024 {
                return Err(GoError::bare(Sentinel::BadRequest));
            }
            let cleaned: String = cursor
                .chars()
                .filter(|c| *c != '\r' && *c != '\n')
                .collect();
            let parsed = raw_url()
                .decode(cleaned.as_bytes())
                .ok()
                .and_then(|d| crate::gojson::parse_document(&d))
                .and_then(|v| match v {
                    Value::Array(items) if items.len() == 3 => {
                        let mut out: [String; 3] = Default::default();
                        for (slot, item) in out.iter_mut().zip(items) {
                            match item {
                                Value::Null => {}
                                Value::Str(s) => *slot = s,
                                _ => return None,
                            }
                        }
                        Some(out)
                    }
                    _ => None,
                });
            let Some(a) = parsed else {
                return Err(GoError::bare(Sentinel::BadRequest));
            };
            sql.push_str(
                " AND (created_at < $2 OR (created_at = $2 AND (source_kind < $3 OR (source_kind = $3 AND message_id < $4))))",
            );
            anchor = Some(a);
        }
        sql.push_str(" ORDER BY created_at DESC,source_kind DESC,message_id DESC LIMIT ");
        sql.push_str(&(limit + 1).to_string());
        // Only fixed fragments and a formatted integer: the values are bound.
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(user);
        if let Some(a) = &anchor {
            q = q.bind(&a[0]).bind(&a[1]).bind(&a[2]);
        }
        let rows = q
            .fetch_all(&self.pool)
            .await
            .map_err(|e| internal("page", e))?;
        let mut entries = Vec::with_capacity(rows.len());
        for r in &rows {
            let scan = |e: sqlx::Error| internal("scan", e);
            let reasons_text: String = r.try_get(4).map_err(scan)?;
            let reasons = match crate::gojson::parse_document(reasons_text.as_bytes()) {
                Some(Value::Null) => None,
                Some(Value::Array(items)) => {
                    let mut v = Vec::with_capacity(items.len());
                    for item in items {
                        match item {
                            Value::Str(s) => v.push(s),
                            Value::Null => v.push(String::new()),
                            _ => return Err(internal("reasons", "not a string array")),
                        }
                    }
                    Some(v)
                }
                _ => return Err(internal("reasons", "not a string array")),
            };
            entries.push(Entry {
                source_kind: r.try_get(0).map_err(scan)?,
                channel_id: r.try_get(1).map_err(scan)?,
                message_id: r.try_get(2).map_err(scan)?,
                revision: r.try_get(3).map_err(scan)?,
                reasons,
                status: r.try_get(5).map_err(scan)?,
                created_at: r.try_get(6).map_err(scan)?,
                ..Default::default()
            });
        }
        let mut next_cursor = String::new();
        if entries.len() as i64 > limit {
            entries.truncate(limit as usize);
            let last = &entries[entries.len() - 1];
            let json = format!(
                "[{},{},{}]",
                json_string(&last.created_at),
                json_string(&last.source_kind),
                json_string(&last.message_id)
            );
            next_cursor = raw_url().encode(json.as_bytes());
        }
        for e in &mut entries {
            e.created_at = db_text_to_rfc3339(&e.created_at);
        }
        if !decisions {
            for e in &mut entries {
                let result = self.source(user, e).await;
                e.unavailable = match result {
                    Ok(rev) => rev != e.revision,
                    Err(_) => true,
                };
            }
        }
        let mut o = Obj::new().raw(
            "entries",
            &format!(
                "[{}]",
                entries
                    .iter()
                    .map(Entry::to_json)
                    .collect::<Vec<_>>()
                    .join(",")
            ),
        );
        if !next_cursor.is_empty() {
            o = o.str("next_cursor", &next_cursor);
        }
        Ok(o.finish())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn db_text_conversion() {
        assert_eq!(
            db_text_to_rfc3339("2025-03-04 10:11:12"),
            "2025-03-04T10:11:12Z"
        );
        assert_eq!(
            db_text_to_rfc3339("2025-03-04 10:11:12.5"),
            "2025-03-04T10:11:12Z"
        );
        assert_eq!(
            db_text_to_rfc3339("2025-03-04 10:11:12.5+00"),
            "2025-03-04 10:11:12.5+00"
        );
        assert_eq!(
            db_text_to_rfc3339("2025-02-29 10:11:12"),
            "2025-02-29 10:11:12"
        );
        assert_eq!(
            db_text_to_rfc3339("2025-03-04 10:11:12."),
            "2025-03-04 10:11:12."
        );
    }

    #[test]
    fn entry_decode_is_strict() {
        let parse = |s: &str| decode_entry(crate::gojson::parse_document(s.as_bytes()).unwrap());
        assert!(parse(r#"{"x":1}"#).is_none());
        assert!(parse(r#"{"reasons":"a"}"#).is_none());
        let e = parse(r#"{"Source_Kind":"dm","reasons":["a",null]}"#).unwrap();
        assert_eq!(e.source_kind, "dm");
        assert_eq!(e.reasons.unwrap(), vec!["a".to_string(), String::new()]);
        assert!(parse("null").unwrap().reasons.is_none());
    }
}
