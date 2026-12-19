//! services/server_event_service.go and repository/sqlite_server_event.go:
//! server-wide events, their compare-and-swap updates and the "interested"
//! RSVPs. Go sends no hub event for any of these; the upcoming-event
//! notifications come from services/server_event_worker.go, which belongs to
//! the notification work and is not ported here.

use super::{Servers, ServersResult, internal, overrides, perm, repo};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::{epoch_micros, gotime};
use sqlx::{PgConnection, Row};

const NAME_MAX_RUNES: usize = 100;
const DESCRIPTION_MAX_RUNES: usize = 2000;

/// models.ServerEvent.
#[derive(Debug, Clone)]
pub struct Event {
    pub id: String,
    pub server_id: String,
    pub creator_id: String,
    pub name: String,
    pub description: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub channel_id: Option<String>,
    pub status: String,
    pub version: i64,
    pub interested: bool,
    pub created_at: String,
    pub updated_at: String,
}

impl Event {
    /// json.Marshal(models.ServerEvent): ends_at and channel_id omitempty.
    pub fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("server_id", &self.server_id)
            .str("creator_id", &self.creator_id)
            .str("name", &self.name)
            .str("description", &self.description)
            .str("starts_at", &self.starts_at);
        if let Some(v) = &self.ends_at {
            o = o.str("ends_at", v);
        }
        if let Some(v) = &self.channel_id {
            o = o.str("channel_id", v);
        }
        o.str("status", &self.status)
            .raw("version", &self.version.to_string())
            .bool("interested", self.interested)
            .str("created_at", &self.created_at)
            .str("updated_at", &self.updated_at)
            .finish()
    }
}

/// The request fields Create and Update share.
pub struct EventFields {
    pub name: String,
    pub description: String,
    pub starts_at: String,
    pub ends_at: Option<String>,
    pub channel_id: Option<String>,
}

/// normalizeEventFields' result: the times as Go formats them for the API
/// and as nanoseconds for the repository's own checks.
struct Normalized {
    name: String,
    description: String,
    starts_at: String,
    start: i128,
    ends_at: Option<String>,
    end: Option<i128>,
    channel_id: Option<String>,
}

fn bad_request() -> GoError {
    GoError::bare(Sentinel::BadRequest)
}

/// normalizeEventFields: a trimmed 1–100 rune name, at most 2000 runes of
/// description, a start after now and at most a year ahead, an end after the
/// start, and a non-blank channel id.
fn normalize(f: &EventFields, now: i128) -> ServersResult<Normalized> {
    let name = f.name.trim().to_string();
    if name.is_empty()
        || name.chars().count() > NAME_MAX_RUNES
        || f.description.chars().count() > DESCRIPTION_MAX_RUNES
    {
        return Err(bad_request());
    }
    let start = gotime::parse_rfc3339(f.starts_at.trim()).ok_or_else(bad_request)?;
    if start <= now || start > gotime::add_year(now) {
        return Err(bad_request());
    }
    let (ends_at, end) = match &f.ends_at {
        None => (None, None),
        Some(raw) => {
            let end = gotime::parse_rfc3339(raw.trim()).ok_or_else(bad_request)?;
            if end <= start {
                return Err(bad_request());
            }
            (Some(gotime::rfc3339_nanos(end)), Some(end))
        }
    };
    let channel_id = match &f.channel_id {
        None => None,
        Some(raw) => {
            let v = raw.trim();
            if v.is_empty() {
                return Err(bad_request());
            }
            Some(v.to_string())
        }
    };
    Ok(Normalized {
        name,
        description: f.description.clone(),
        starts_at: gotime::rfc3339_nanos(start),
        start,
        ends_at,
        end,
        channel_id,
    })
}

/// serverEventTimeDB: the fixed-width form the repository stores. Go formats
/// the API value first and parses it back, so a UTC year outside 0–9999 (an
/// end time pushed past 9999 by its offset) fails there as an internal error.
fn time_db(nanos: i128) -> ServersResult<String> {
    if (0..=9999).contains(&gotime::utc_year(nanos)) {
        Ok(gotime::fixed_nanos(nanos))
    } else {
        eprintln!("ERROR server event: invalid RFC3339 event time");
        Err(GoError::bare(Sentinel::Internal))
    }
}

fn can_read_channel(p: i64) -> bool {
    perm::has(p, perm::VIEW_CHANNEL) && perm::has(p, perm::bit("PermReadMessages").unwrap_or(0))
}

/// serverEventSelect followed by `$tail`.
macro_rules! event_select {
    ($tail:literal) => {
        concat!(
            "SELECT id, server_id, creator_id, name, description, ",
            epoch_micros!("starts_at"),
            ", ",
            epoch_micros!("ends_at"),
            ", channel_id, status, version, ",
            epoch_micros!("created_at"),
            ", ",
            epoch_micros!("updated_at"),
            " FROM server_events",
            $tail
        )
    };
}

fn scan(row: &sqlx::postgres::PgRow) -> Result<Event, sqlx::Error> {
    Ok(Event {
        id: row.try_get(0)?,
        server_id: row.try_get(1)?,
        creator_id: row.try_get(2)?,
        name: row.try_get(3)?,
        description: row.try_get(4)?,
        starts_at: gotime::rfc3339_nano(row.try_get(5)?),
        ends_at: row.try_get::<Option<i64>, _>(6)?.map(gotime::rfc3339_nano),
        channel_id: row.try_get(7)?,
        status: row.try_get(8)?,
        version: row.try_get(9)?,
        interested: false,
        created_at: gotime::rfc3339_nano(row.try_get(10)?),
        updated_at: gotime::rfc3339_nano(row.try_get(11)?),
    })
}

/// sqliteServerEventRepo.GetByID.
async fn event_by_id(
    conn: &mut PgConnection,
    server_id: &str,
    event_id: &str,
) -> ServersResult<Event> {
    let row = sqlx::query(event_select!(" WHERE server_id = $1 AND id = $2"))
        .bind(server_id)
        .bind(event_id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(internal)?;
    match row {
        Some(row) => scan(&row).map_err(internal),
        None => Err(GoError::new(Sentinel::NotFound, "server event not found")),
    }
}

impl Servers {
    /// requireMember.
    async fn event_member(
        conn: &mut PgConnection,
        server_id: &str,
        user_id: &str,
    ) -> ServersResult<()> {
        if server_id.is_empty() || user_id.is_empty() {
            return Err(GoError::bare(Sentinel::Unauthorized));
        }
        if !repo::is_member(conn, server_id, user_id)
            .await
            .map_err(internal)?
        {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        Ok(())
    }

    /// requireManager: the member's own roles in this server grant
    /// PermManageEvents (admin included).
    async fn event_manager(
        conn: &mut PgConnection,
        server_id: &str,
        user_id: &str,
    ) -> ServersResult<()> {
        let roles = repo::member_roles(conn, user_id, server_id)
            .await
            .map_err(internal)?;
        let effective = roles
            .iter()
            .filter(|r| r.server_id == server_id)
            .fold(0, |acc, r| acc | r.permissions);
        let manage = perm::bit("PermManageEvents").unwrap_or(0);
        if !perm::has(effective, manage) {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        Ok(())
    }

    /// validateChannel: the linked channel is in this server and readable
    /// by the actor.
    async fn event_channel_check(
        conn: &mut PgConnection,
        server_id: &str,
        actor: &str,
        channel_id: Option<&str>,
    ) -> ServersResult<()> {
        let Some(channel_id) = channel_id else {
            return Ok(());
        };
        match repo::channel_by_id(conn, channel_id)
            .await
            .map_err(internal)?
        {
            Some(c) if c.server_id == server_id => {}
            _ => return Err(GoError::bare(Sentinel::NotFound)),
        }
        let p = overrides::resolve_channel(conn, actor, channel_id)
            .await
            .map_err(|e| {
                eprintln!("ERROR server event channel permissions: {e}");
                GoError::bare(Sentinel::Internal)
            })?;
        if !can_read_channel(p) {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        Ok(())
    }

    /// attachViewerInterest then redactChannel: the viewer's RSVP, and the
    /// linked channel only for a viewer who can read it.
    async fn event_for_viewer(
        conn: &mut PgConnection,
        viewer: &str,
        server_id: &str,
        event: &mut Event,
    ) -> ServersResult<()> {
        event.interested = sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM server_event_rsvps WHERE event_id = $1 AND user_id = $2)",
        )
        .bind(&event.id)
        .bind(viewer)
        .fetch_one(&mut *conn)
        .await
        .map_err(internal)?;
        let Some(channel_id) = event.channel_id.clone() else {
            return Ok(());
        };
        let readable = match repo::channel_by_id(conn, &channel_id).await {
            Ok(Some(c)) if c.server_id == server_id => {
                matches!(overrides::resolve_channel(conn, viewer, &channel_id).await, Ok(p) if can_read_channel(p))
            }
            _ => false,
        };
        if !readable {
            event.channel_id = None;
        }
        Ok(())
    }

    /// ServerEventService.Create.
    pub async fn create_event(
        &self,
        server_id: &str,
        actor: &str,
        fields: &EventFields,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, actor).await?;
        Self::event_manager(&mut conn, server_id, actor).await?;
        let n = normalize(fields, gotime::now_nanos())?;
        Self::event_channel_check(&mut conn, server_id, actor, n.channel_id.as_deref()).await?;
        let starts_at = time_db(n.start)?;
        let ends_at = n.end.map(time_db).transpose()?;
        let id = crate::auth::repo::random_hex(8);
        sqlx::query(
            "INSERT INTO server_events \
             (id, server_id, creator_id, name, description, starts_at, ends_at, channel_id, status, version) \
             VALUES ($1, $2, $3, $4, $5, $6::timestamptz, $7::timestamptz, $8, 'scheduled', 1)",
        )
        .bind(&id)
        .bind(server_id)
        .bind(actor)
        .bind(&n.name)
        .bind(&n.description)
        .bind(&starts_at)
        .bind(&ends_at)
        .bind(&n.channel_id)
        .execute(&mut *conn)
        .await
        .map_err(|e| {
            eprintln!("ERROR create server event: {e}");
            GoError::bare(Sentinel::Internal)
        })?;
        let mut event = event_by_id(&mut conn, server_id, &id).await?;
        Self::event_for_viewer(&mut conn, actor, server_id, &mut event).await?;
        Ok(event.to_json())
    }

    /// ServerEventService.List: `{"events":[...]}`, soonest first, after
    /// `before_id` when one is given.
    pub async fn list_events(
        &self,
        server_id: &str,
        actor: &str,
        limit: i64,
        before_id: &str,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, actor).await?;
        let limit = if (1..=100).contains(&limit) {
            limit
        } else {
            50
        };
        let rows = if before_id.is_empty() {
            sqlx::query(event_select!(
                " WHERE server_id = $1 ORDER BY starts_at ASC, id ASC LIMIT $2"
            ))
            .bind(server_id)
            .bind(limit)
            .fetch_all(&mut *conn)
            .await
        } else {
            sqlx::query(event_select!(
                " WHERE server_id = $1 \
                 AND (starts_at > (SELECT starts_at FROM server_events WHERE id = $2 AND server_id = $1) \
                 OR (starts_at = (SELECT starts_at FROM server_events WHERE id = $2 AND server_id = $1) AND id > $2)) \
                 ORDER BY starts_at ASC, id ASC LIMIT $3"
            ))
                .bind(server_id)
                .bind(before_id)
                .bind(limit)
                .fetch_all(&mut *conn)
                .await
        }
        .map_err(internal)?;
        let mut events = Vec::with_capacity(rows.len());
        for row in &rows {
            events.push(scan(row).map_err(internal)?);
        }
        let mut out = Vec::with_capacity(events.len());
        for mut event in events {
            Self::event_for_viewer(&mut conn, actor, server_id, &mut event).await?;
            out.push(event.to_json());
        }
        Ok(format!("{{\"events\":[{}]}}", out.join(",")))
    }

    /// ServerEventService.Get.
    pub async fn get_event(
        &self,
        server_id: &str,
        event_id: &str,
        actor: &str,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, actor).await?;
        let mut event = event_by_id(&mut conn, server_id, event_id).await?;
        Self::event_for_viewer(&mut conn, actor, server_id, &mut event).await?;
        Ok(event.to_json())
    }

    /// ServerEventService.Update: the response carries the normalized
    /// request times and the new updated_at as Go formatted them, not the
    /// stored (microsecond) values.
    pub async fn update_event(
        &self,
        server_id: &str,
        event_id: &str,
        actor: &str,
        fields: &EventFields,
        expected_version: i64,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, actor).await?;
        Self::event_manager(&mut conn, server_id, actor).await?;
        if expected_version < 1 {
            return Err(bad_request());
        }
        let mut event = event_by_id(&mut conn, server_id, event_id).await?;
        let n = normalize(fields, gotime::now_nanos())?;
        Self::event_channel_check(&mut conn, server_id, actor, n.channel_id.as_deref()).await?;
        let starts_at = time_db(n.start)?;
        let ends_at = n.end.map(time_db).transpose()?;
        let now = gotime::rfc3339_nanos(gotime::now_nanos());
        let updated = sqlx::query(
            "UPDATE server_events SET name = $1, description = $2, starts_at = $3::timestamptz, \
             ends_at = $4::timestamptz, channel_id = $5, version = version + 1, updated_at = $6::timestamptz \
             WHERE server_id = $7 AND id = $8 AND version = $9 AND status = 'scheduled'",
        )
        .bind(&n.name)
        .bind(&n.description)
        .bind(&starts_at)
        .bind(&ends_at)
        .bind(&n.channel_id)
        .bind(&now)
        .bind(server_id)
        .bind(event_id)
        .bind(expected_version)
        .execute(&mut *conn)
        .await
        .map_err(internal)?
        .rows_affected();
        if updated != 1 {
            return Err(GoError::bare(Sentinel::Conflict));
        }
        event.name = n.name;
        event.description = n.description;
        event.starts_at = n.starts_at;
        event.ends_at = n.ends_at;
        event.channel_id = n.channel_id;
        event.version = expected_version + 1;
        event.updated_at = now;
        Self::event_for_viewer(&mut conn, actor, server_id, &mut event).await?;
        Ok(event.to_json())
    }

    /// ServerEventService.Cancel: the event as read back after the swap.
    pub async fn cancel_event(
        &self,
        server_id: &str,
        event_id: &str,
        actor: &str,
        expected_version: i64,
    ) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, actor).await?;
        Self::event_manager(&mut conn, server_id, actor).await?;
        if expected_version < 1 {
            return Err(bad_request());
        }
        event_by_id(&mut conn, server_id, event_id).await?;
        let now = gotime::rfc3339_nanos(gotime::now_nanos());
        let cancelled = sqlx::query(
            "UPDATE server_events SET status = 'cancelled', version = version + 1, updated_at = $1::timestamptz \
             WHERE server_id = $2 AND id = $3 AND version = $4 AND status = 'scheduled'",
        )
        .bind(&now)
        .bind(server_id)
        .bind(event_id)
        .bind(expected_version)
        .execute(&mut *conn)
        .await
        .map_err(internal)?
        .rows_affected();
        if cancelled != 1 {
            return Err(GoError::bare(Sentinel::Conflict));
        }
        let mut event = event_by_id(&mut conn, server_id, event_id).await?;
        Self::event_for_viewer(&mut conn, actor, server_id, &mut event).await?;
        Ok(event.to_json())
    }

    /// ServerEventService.SetInterested: an RSVP needs a scheduled event
    /// that has not started, and a membership the write itself re-checks
    /// (locked against a concurrent removal); withdrawing always succeeds.
    pub async fn set_event_interest(
        &self,
        server_id: &str,
        event_id: &str,
        user_id: &str,
        interested: bool,
    ) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        Self::event_member(&mut conn, server_id, user_id).await?;
        let event = event_by_id(&mut conn, server_id, event_id).await?;
        if !interested {
            sqlx::query("DELETE FROM server_event_rsvps WHERE event_id = $1 AND user_id = $2")
                .bind(event_id)
                .bind(user_id)
                .execute(&mut *conn)
                .await
                .map_err(internal)?;
            return Ok(());
        }
        let starts = gotime::parse_rfc3339(&event.starts_at);
        if event.status != "scheduled" || starts.is_none_or(|s| s <= gotime::now_nanos()) {
            return Err(GoError::bare(Sentinel::Conflict));
        }
        let unavailable = || GoError::new(Sentinel::Conflict, "event is unavailable for RSVP");
        let mut tx = sqlx::Connection::begin(&mut *conn)
            .await
            .map_err(internal)?;
        let member = sqlx::query(
            "SELECT 1 FROM server_members sm JOIN server_events e ON e.server_id = sm.server_id \
             WHERE e.id = $1 AND sm.user_id = $2 FOR KEY SHARE OF sm",
        )
        .bind(event_id)
        .bind(user_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(internal)?;
        if member.is_none() {
            return Err(unavailable());
        }
        let now = gotime::fixed_nanos(gotime::now_nanos());
        let changed = sqlx::query(
            "INSERT INTO server_event_rsvps (event_id, user_id, interested_at, updated_at) \
             SELECT id, $1, $2::timestamptz, $2::timestamptz FROM server_events \
             WHERE id = $3 AND status = 'scheduled' AND starts_at > $2::timestamptz \
             AND EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = server_events.server_id AND sm.user_id = $1) \
             ON CONFLICT (event_id, user_id) DO UPDATE SET updated_at = excluded.updated_at",
        )
        .bind(user_id)
        .bind(&now)
        .bind(event_id)
        .execute(&mut *tx)
        .await
        .map_err(internal)?
        .rows_affected();
        if changed == 0 {
            return Err(unavailable());
        }
        tx.commit().await.map_err(internal)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(starts_at: &str, ends_at: Option<&str>) -> EventFields {
        EventFields {
            name: "  Game night ".into(),
            description: " d ".into(),
            starts_at: starts_at.into(),
            ends_at: ends_at.map(Into::into),
            channel_id: None,
        }
    }

    // 2026-12-19T00:00:00Z
    const NOW: i128 = 1_797_638_400 * 1_000_000_000;

    #[test]
    fn normalize_like_go() {
        let n = normalize(&fields(" 2026-12-20T03:00:00.5+03:00 ", None), NOW).unwrap();
        assert_eq!(n.name, "Game night");
        assert_eq!(n.description, " d ");
        assert_eq!(n.starts_at, "2026-12-20T00:00:00.5Z");
        // Exactly now is refused; a year ahead is the last allowed instant.
        assert!(normalize(&fields("2026-12-19T00:00:00Z", None), NOW).is_err());
        assert!(normalize(&fields("2027-12-19T00:00:00Z", None), NOW).is_ok());
        assert!(normalize(&fields("2027-12-19T00:00:00.000000001Z", None), NOW).is_err());
        // The end must follow the start.
        let start = "2026-12-20T00:00:00Z";
        assert!(normalize(&fields(start, Some(start)), NOW).is_err());
        let n = normalize(&fields(start, Some("2026-12-20T01:00:00,25Z")), NOW).unwrap();
        assert_eq!(n.ends_at.as_deref(), Some("2026-12-20T01:00:00.25Z"));
        let mut blank = fields(start, None);
        blank.channel_id = Some("  ".into());
        assert!(normalize(&blank, NOW).is_err());
        let long = EventFields {
            name: "é".repeat(101),
            ..fields(start, None)
        };
        assert!(normalize(&long, NOW).is_err());
    }

    #[test]
    fn rfc3339_like_go() {
        let p = gotime::parse_rfc3339;
        let base = p("2026-12-20T00:00:00Z").unwrap();
        // The general parser's leniencies.
        assert_eq!(p("2026-12-20T0:00:00Z"), Some(base));
        assert_eq!(
            p("2026-12-20T00:00:00+24:00"),
            Some(base - 86_400 * 1_000_000_000)
        );
        assert_eq!(
            p("2026-12-20T00:00:00-00:60"),
            Some(base + 3_600 * 1_000_000_000)
        );
        // Fraction digits past the ninth are dropped.
        assert_eq!(
            p("2026-12-20T00:00:00.1234567899Z"),
            Some(base + 123_456_789)
        );
        for bad in [
            "2026-12-20t00:00:00Z",
            "2026-12-20T00:00:00z",
            "2026-12-20T00:00:00",
            "2026-12-20T24:00:00Z",
            "2026-12-20T00:60:00Z",
            "2026-12-20T00:00:60Z",
            "2026-02-29T00:00:00Z",
            "2026-12-20T00:00:00.Z",
            "2026-12-20T00:00:00+25:00",
            "2026-12-20T00:00:00+0100",
            "2026-1-20T00:00:00Z",
            "2026-12-20T00:00:00Z ",
            "+026-12-20T00:00:00Z",
        ] {
            assert_eq!(p(bad), None, "{bad}");
        }
        assert!(p("2028-02-29T00:00:00Z").is_some());
        assert_eq!(
            gotime::fixed_nanos(base + 5),
            "2026-12-20T00:00:00.000000005Z"
        );
        // AddDate(1, 0, 0) on 29 February lands on 1 March.
        let leap = p("2028-02-29T12:00:00Z").unwrap();
        assert_eq!(gotime::add_year(leap), p("2029-03-01T12:00:00Z").unwrap());
    }

    #[test]
    fn far_end_fails_in_the_repository() {
        let end = gotime::parse_rfc3339("9999-12-31T23:59:59-01:00").unwrap();
        assert_eq!(gotime::utc_year(end), 10000);
        assert!(time_db(end).is_err());
    }
}
