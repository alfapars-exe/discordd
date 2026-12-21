//! Server message search: services/search_service.go and
//! repository/postgres_search.go. Plaintext messages only
//! (encryption_version = 0), each word of 3 runes or more an ILIKE term,
//! scoped to the server and to the channels the caller may read (none for
//! an admin), newest first.

use super::{ExtrasResult, MsgExtras, bad_request, internal};
use crate::epoch_micros;
use crate::goresp::Obj;
use crate::messages::service::can_read;
use crate::messages::{Message, PublicUser};
use sqlx::Row;

/// maxSearchChannelFilter.
const MAX_CHANNEL_FILTER: usize = 500;

/// postgresSearchTerms: the ILIKE patterns (the encryption condition is
/// always first).
fn terms(query: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in query.split(char::is_whitespace).filter(|w| !w.is_empty()) {
        let word = word.replace(['"', '*'], "");
        if word.chars().count() < 3 {
            continue;
        }
        let word = word
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        out.push(format!("%{word}%"));
    }
    out
}

fn empty() -> String {
    Obj::new()
        .raw("messages", "[]")
        .raw("total_count", "0")
        .finish()
}

impl MsgExtras {
    /// SearchService.Search.
    pub async fn search(
        &self,
        server: &str,
        user: &str,
        query: &str,
        channel: Option<&str>,
        mut limit: i64,
        mut offset: i64,
    ) -> ExtrasResult<String> {
        let query = query.trim_matches(char::is_whitespace);
        if query.is_empty() {
            return Err(bad_request("search query is required"));
        }
        if query.len() > 100 {
            return Err(bad_request("search query must be at most 100 characters"));
        }
        if limit <= 0 || limit > 100 {
            limit = 25;
        }
        if offset < 0 {
            offset = 0;
        }
        let mut conn = self
            .pool
            .acquire()
            .await
            .map_err(|e| internal("search", e))?;
        // buildAllowedChannelIDs.
        let perms = crate::servers::Servers::channel_permissions(&mut conn, user, server)
            .await
            .map_err(|e| internal("failed to resolve channel permissions for search", e))?;
        let allowed: Option<Vec<String>> = if perms.is_admin {
            None
        } else if let Some(c) = channel {
            Some(if can_read(perms.effective(c)) {
                vec![c.to_string()]
            } else {
                vec![]
            })
        } else {
            let channels = crate::servers::repo::channels_by_server(&mut conn, server)
                .await
                .map_err(|e| internal("failed to list channels for search visibility", e))?;
            let mut ids: Vec<String> = channels
                .into_iter()
                .filter(|c| can_read(perms.effective(&c.id)))
                .map(|c| c.id)
                .collect();
            if ids.len() > MAX_CHANNEL_FILTER {
                eprintln!(
                    "WARN service.search search channel allow-list truncated at cap server_id={server} user_id={user} allowed={} cap={MAX_CHANNEL_FILTER}",
                    ids.len()
                );
                crate::logx::Rec::warn(
                    "service.search",
                    "search channel allow-list truncated at cap",
                )
                .str("server_id", server)
                .str("user_id", user)
                .raw("allowed", ids.len())
                .raw("cap", MAX_CHANNEL_FILTER)
                .forward();
                ids.truncate(MAX_CHANNEL_FILTER);
            }
            Some(ids)
        };
        if allowed.as_ref().is_some_and(Vec::is_empty) {
            return Ok(empty());
        }
        // searchPostgres.
        let patterns = terms(query);
        if patterns.is_empty() {
            return Ok(empty());
        }
        let mut conditions = vec!["m.encryption_version = 0".to_string()];
        let mut args: Vec<String> = Vec::new();
        let mut n = 0;
        let mut next = || {
            n += 1;
            n
        };
        for p in &patterns {
            conditions.push(format!("m.content ILIKE ${} ESCAPE '\\'", next()));
            args.push(p.clone());
        }
        conditions.push(format!("ch.server_id = ${}", next()));
        args.push(server.to_string());
        if let Some(c) = channel {
            conditions.push(format!("m.channel_id = ${}", next()));
            args.push(c.to_string());
        }
        if let Some(ids) = &allowed {
            let marks: Vec<String> = ids.iter().map(|_| format!("${}", next())).collect();
            conditions.push(format!("m.channel_id IN ({})", marks.join(",")));
            args.extend(ids.iter().cloned());
        }
        let from = " FROM messages m JOIN channels ch ON ch.id=m.channel_id ";
        let filter = format!(" WHERE {}", conditions.join(" AND "));
        let mut count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*){from}{filter}"
        )));
        for a in &args {
            count = count.bind(a);
        }
        let total = count
            .fetch_one(&mut *conn)
            .await
            .map_err(|e| internal("count search results", e))?;
        if total == 0 {
            return Ok(empty());
        }
        let (l, o) = (next(), next());
        let sql = format!(
            concat!(
                "SELECT m.id,m.channel_id,m.user_id,m.content,",
                epoch_micros!("m.edited_at"),
                ",",
                epoch_micros!("m.created_at"),
                ",u.id,u.username,u.display_name,u.avatar_url,u.status,u.custom_status,",
                epoch_micros!("u.created_at"),
                "{}LEFT JOIN users u ON m.user_id=u.id {} ORDER BY m.created_at DESC,m.id DESC LIMIT ${} OFFSET ${}"
            ),
            from, filter, l, o
        );
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for a in &args {
            q = q.bind(a);
        }
        let rows = q
            .bind(limit)
            .bind(offset)
            .fetch_all(&mut *conn)
            .await
            .map_err(|e| internal("search messages", e))?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let m = scan(row).map_err(|e| internal("scan search result", e))?;
            items.push(m.to_json());
        }
        Ok(Obj::new()
            .raw("messages", &format!("[{}]", items.join(",")))
            .raw("total_count", &total.to_string())
            .finish())
    }
}

/// scanSearchResult: the author is nil when the join found no user; the
/// message carries an empty attachment list and nil mentions.
fn scan(row: &sqlx::postgres::PgRow) -> Result<Message, sqlx::Error> {
    let created: Option<i64> = row.try_get(5)?;
    let created = created
        .ok_or_else(|| sqlx::Error::Decode("converting NULL to time.Time is unsupported".into()))?;
    let edited: Option<i64> = row.try_get(4)?;
    let author = match row.try_get::<Option<String>, _>(6)? {
        Some(id) => Some(PublicUser {
            id,
            username: row.try_get::<Option<String>, _>(7)?.unwrap_or_default(),
            display_name: row.try_get(8)?,
            avatar_url: row.try_get(9)?,
            status: row.try_get::<Option<String>, _>(10)?.unwrap_or_default(),
            custom_status: row.try_get(11)?,
            created_at: row.try_get(12)?,
        }),
        None => None,
    };
    Ok(Message {
        id: row.try_get(0)?,
        channel_id: row.try_get(1)?,
        user_id: row.try_get(2)?,
        content: row.try_get(3)?,
        edited_at: edited.map(|m| format!("\"{}\"", crate::gotime::rfc3339_nano(m))),
        created_at: Some(created),
        author,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terms_like_go() {
        assert_eq!(
            terms("  ab abc \"a*b*c\" 50%_x a\\b\\c "),
            vec![
                "%abc%".to_string(),
                "%abc%".to_string(),
                "%50\\%\\_x%".to_string(),
                "%a\\\\b\\\\c%".to_string(),
            ]
        );
        assert!(terms("ab cd").is_empty());
    }
}
