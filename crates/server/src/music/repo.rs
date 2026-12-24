//! repository/music_session_repository.go, music_control_repository.go and
//! music_requester_privacy.go (the PostgreSQL branch of each query).

use super::lk::pump::CtxErr;
use super::{Head, MusicErr, Session, Track, decode_tracks, tracks_json};
use crate::export::pgcancel::Session as DbSession;
use crate::goresp::Sentinel;
use sqlx::{PgConnection, PgPool, Row};

const DELETED_REQUESTER: &str = "Deleted User";

/// models.MusicOperation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Operation {
    pub actor_id: String,
    pub channel_id: String,
    pub session_id: String,
    pub request_id: String,
    pub request_hash: String,
    pub expected_revision: u64,
}

/// models.MusicOperationCommit.
pub struct Commit<'a> {
    pub operation: &'a Operation,
    pub next_head: Head,
    pub session: Option<Session>,
    pub result: String,
}

fn db(e: sqlx::Error) -> MusicErr {
    MusicErr::Internal(e.to_string())
}

/// lockMusicIdentityTx: the account-retirement advisory lock.
async fn lock_identity(conn: &mut PgConnection) -> Result<(), MusicErr> {
    sqlx::query("SELECT pg_advisory_xact_lock(7341982002)")
        .execute(conn)
        .await
        .map_err(db)?;
    Ok(())
}

/// List: every stored queue with its control session id. A queue that does
/// not decode fails the whole list.
pub async fn list(pool: &PgPool) -> Result<Vec<Session>, MusicErr> {
    let rows = sqlx::query(
        "SELECT s.channel_id,s.server_id,s.queue_json,s.repeat_mode,s.revision,COALESCE(h.session_id,'') FROM music_sessions s LEFT JOIN music_control_heads h ON h.channel_id=s.channel_id ORDER BY s.updated_at,s.channel_id",
    )
    .fetch_all(pool)
    .await
    .map_err(|e| MusicErr::Internal(format!("list music sessions: {e}")))?;
    let mut out = Vec::new();
    for row in rows {
        let channel_id: String = row.try_get(0).map_err(db)?;
        let raw: String = row.try_get(2).map_err(db)?;
        let revision: i64 = row.try_get(4).map_err(db)?;
        let queue = decode_tracks(&raw).ok_or_else(|| {
            MusicErr::Internal(format!("decode music session {channel_id}: bad queue JSON"))
        })?;
        out.push(Session {
            channel_id,
            server_id: row.try_get(1).map_err(db)?,
            queue,
            repeat_mode: row.try_get(3).map_err(db)?,
            revision: revision as u64,
            session_id: row.try_get(5).map_err(db)?,
        });
    }
    Ok(out)
}

/// sanitizeMusicTracks: tombstone the names of retired requesters.
pub async fn sanitize(conn: &mut PgConnection, tracks: &[Track]) -> Result<Vec<Track>, MusicErr> {
    let mut ids: Vec<String> = Vec::new();
    for t in tracks {
        if !t.requested_by_user_id.is_empty() && !ids.contains(&t.requested_by_user_id) {
            ids.push(t.requested_by_user_id.clone());
        }
    }
    let mut result = tracks.to_vec();
    if ids.is_empty() {
        return Ok(result);
    }
    let raw = format!(
        "[{}]",
        ids.iter()
            .map(|i| crate::goresp::json_string(i))
            .collect::<Vec<_>>()
            .join(",")
    );
    let retired: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM users WHERE deleted_at IS NOT NULL AND id IN (SELECT jsonb_array_elements_text(CAST($1 AS jsonb)))",
    )
    .bind(raw)
    .fetch_all(conn)
    .await
    .map_err(|e| MusicErr::Internal(format!("read music requester privacy: {e}")))?;
    for t in &mut result {
        if retired.contains(&t.requested_by_user_id) {
            t.requested_by_name = DELETED_REQUESTER.into();
        }
    }
    Ok(result)
}

/// SanitizeMusicTracks on the raw *sql.DB: database/sql takes a connection
/// only for the query, and sanitizeMusicTracks makes none when no track
/// names a requester (repository/music_requester_privacy.go:69-71), so then
/// no connection is taken either.
pub async fn sanitize_pool(pool: &PgPool, tracks: &[Track]) -> Result<Vec<Track>, MusicErr> {
    if tracks.iter().all(|t| t.requested_by_user_id.is_empty()) {
        return Ok(tracks.to_vec());
    }
    let mut conn = pool.acquire().await.map_err(db)?;
    sanitize(&mut conn, tracks).await
}

/// Save inside the caller's transaction (the identity lock is held).
async fn save_tx(conn: &mut PgConnection, session: &Session) -> Result<(), MusicErr> {
    let tracks = sanitize(conn, &session.queue).await?;
    let raw = tracks_json(&tracks, tracks.is_empty());
    sqlx::query(
        "INSERT INTO music_sessions(channel_id,server_id,queue_json,repeat_mode,revision,updated_at) VALUES($1,$2,$3,$4,$5,CURRENT_TIMESTAMP) ON CONFLICT(channel_id) DO UPDATE SET server_id=excluded.server_id,queue_json=excluded.queue_json,repeat_mode=excluded.repeat_mode,revision=excluded.revision,updated_at=CURRENT_TIMESTAMP",
    )
    .bind(&session.channel_id)
    .bind(&session.server_id)
    .bind(raw)
    .bind(&session.repeat_mode)
    .bind(session.revision as i64)
    .execute(conn)
    .await
    .map_err(|e| MusicErr::Internal(format!("save music session: {e}")))?;
    Ok(())
}

/// Save: its own transaction with the identity lock.
pub async fn save(pool: &PgPool, session: &Session) -> Result<(), MusicErr> {
    let mut tx = pool.begin().await.map_err(db)?;
    lock_identity(&mut tx).await?;
    save_tx(&mut tx, session).await?;
    tx.commit().await.map_err(db)
}

async fn delete_tx(conn: &mut PgConnection, channel_id: &str) -> Result<(), MusicErr> {
    sqlx::query("DELETE FROM music_sessions WHERE channel_id=$1")
        .bind(channel_id)
        .execute(conn)
        .await
        .map_err(|e| MusicErr::Internal(format!("delete music session: {e}")))?;
    Ok(())
}

pub async fn delete(pool: &PgPool, channel_id: &str) -> Result<(), MusicErr> {
    let mut conn = pool.acquire().await.map_err(db)?;
    delete_tx(&mut conn, channel_id).await
}

/// requireLiveMusicActor.
async fn require_live_actor(conn: &mut PgConnection, actor: &str) -> Result<(), MusicErr> {
    let active: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM users WHERE id=$1 AND deleted_at IS NULL")
            .bind(actor)
            .fetch_one(conn)
            .await
            .map_err(db)?;
    if active != 1 {
        return Err(MusicErr::bare(Sentinel::Unauthorized));
    }
    Ok(())
}

/// SaveMusicEnqueue: the legacy enqueue write, refused for a retired actor.
pub async fn save_enqueue(pool: &PgPool, session: &Session, actor: &str) -> Result<(), MusicErr> {
    let mut tx = pool.begin().await.map_err(db)?;
    lock_identity(&mut tx).await?;
    require_live_actor(&mut tx, actor).await?;
    save_tx(&mut tx, session).await?;
    tx.commit().await.map_err(db)
}

async fn read_head(conn: &mut PgConnection, channel_id: &str) -> Result<Option<Head>, MusicErr> {
    let row = sqlx::query(
        "SELECT channel_id,server_id,session_id,revision,minimum_protocol FROM music_control_heads WHERE channel_id=$1",
    )
    .bind(channel_id)
    .fetch_optional(conn)
    .await
    .map_err(|e| MusicErr::Internal(format!("read music control head: {e}")))?;
    let Some(row) = row else { return Ok(None) };
    let revision: i64 = row.try_get(3).map_err(db)?;
    Ok(Some(Head {
        channel_id: row.try_get(0).map_err(db)?,
        server_id: row.try_get(1).map_err(db)?,
        session_id: row.try_get(2).map_err(db)?,
        revision: revision as u64,
        minimum_protocol: row.try_get(4).map_err(db)?,
    }))
}

/// MusicControlHead.
pub async fn head(pool: &PgPool, channel_id: &str) -> Result<Option<Head>, MusicErr> {
    let mut conn = pool.acquire().await.map_err(db)?;
    read_head(&mut conn, channel_id).await
}

/// MusicControlHead under a caller's context. database/sql refuses a context
/// that is over, or that ends before a connection is free, with the
/// context's own text; one that ends the query is pgx's (`timeout: ` in front
/// of a deadline, pgconn/errors.go normalizeTimeoutError) and the statement
/// is cancelled on the server.
pub async fn head_in(
    pool: &PgPool,
    ctx: &super::service::CallerCtx,
    channel_id: &str,
) -> Result<Option<Head>, MusicErr> {
    let ended = |e: String| MusicErr::Internal(format!("read music control head: {e}"));
    if let Some(e) = ctx.err() {
        return Err(ended(e.to_string()));
    }
    let mut session = DbSession::new(pool);
    let mut asked = false;
    let out = tokio::select! {
        r = async {
            let conn = session.conn().await.map_err(db)?;
            asked = true;
            read_head(conn, channel_id).await
        } => Ok(r),
        e = ctx.done() => Err(e),
    };
    match out {
        Ok(r) => {
            session.finish();
            r
        }
        Err(e) => {
            session.abort();
            Err(ended(match e {
                CtxErr::DeadlineExceeded if asked => format!("timeout: {e}"),
                _ => e.to_string(),
            }))
        }
    }
}

/// AdoptMusicControl: insert once, then return the stored head.
pub async fn adopt(pool: &PgPool, proposed: &Head) -> Result<Head, MusicErr> {
    if proposed.channel_id.is_empty()
        || proposed.server_id.is_empty()
        || proposed.session_id.is_empty()
        || proposed.minimum_protocol != 2
    {
        return Err(MusicErr::bare(Sentinel::BadRequest));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    lock_identity(&mut tx).await?;
    sqlx::query(
        "INSERT INTO music_control_heads(channel_id,server_id,session_id,revision,minimum_protocol) VALUES($1,$2,$3,$4,2) ON CONFLICT(channel_id) DO NOTHING",
    )
    .bind(&proposed.channel_id)
    .bind(&proposed.server_id)
    .bind(&proposed.session_id)
    .bind(proposed.revision as i64)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    let head = read_head(&mut tx, &proposed.channel_id).await?;
    let head = match head {
        Some(h) if h.server_id == proposed.server_id => h,
        _ => return Err(MusicErr::bare(Sentinel::Conflict)),
    };
    tx.commit().await.map_err(db)?;
    Ok(head)
}

/// A stored receipt: its result JSON.
async fn find_receipt_conn(
    conn: &mut PgConnection,
    op: &Operation,
) -> Result<Option<String>, MusicErr> {
    let row = sqlx::query(
        "SELECT session_id,request_hash,expected_revision,result_json FROM music_operation_receipts WHERE channel_id=$1 AND actor_id=$2 AND request_id=$3",
    )
    .bind(&op.channel_id)
    .bind(&op.actor_id)
    .bind(&op.request_id)
    .fetch_optional(conn)
    .await
    .map_err(|e| MusicErr::Internal(format!("read music operation receipt: {e}")))?;
    let Some(row) = row else { return Ok(None) };
    let session: String = row.try_get(0).map_err(db)?;
    let hash: String = row.try_get(1).map_err(db)?;
    let expected: i64 = row.try_get(2).map_err(db)?;
    if session != op.session_id
        || hash != op.request_hash
        || expected as u64 != op.expected_revision
    {
        return Err(MusicErr::new(
            Sentinel::Conflict,
            "music request id was already used with another payload",
        ));
    }
    Ok(Some(row.try_get(3).map_err(db)?))
}

/// FindMusicReceipt.
pub async fn find_receipt(pool: &PgPool, op: &Operation) -> Result<Option<String>, MusicErr> {
    let mut conn = pool.acquire().await.map_err(db)?;
    find_receipt_conn(&mut conn, op).await
}

/// CommitMusicOperation: (result JSON, replayed).
pub async fn commit(pool: &PgPool, c: Commit<'_>) -> Result<(String, bool), MusicErr> {
    let op = c.operation;
    let bad = || MusicErr::bare(Sentinel::BadRequest);
    if op.actor_id.is_empty()
        || op.channel_id.is_empty()
        || op.session_id.is_empty()
        || op.request_id.is_empty()
        || op.request_hash.len() != 64
        || crate::gojson::parse_document(c.result.as_bytes()).is_none()
    {
        return Err(bad());
    }
    if c.next_head.channel_id != op.channel_id
        || c.next_head.session_id.is_empty()
        || c.next_head.minimum_protocol != 2
        || c.next_head.revision != op.expected_revision.wrapping_add(1)
    {
        return Err(bad());
    }
    if let Some(s) = &c.session
        && (s.session_id != c.next_head.session_id
            || s.channel_id != op.channel_id
            || s.server_id != c.next_head.server_id
            || s.revision != c.next_head.revision)
    {
        return Err(bad());
    }
    let mut tx = pool.begin().await.map_err(db)?;
    lock_identity(&mut tx).await?;
    require_live_actor(&mut tx, &op.actor_id).await?;
    sqlx::query("UPDATE music_control_heads SET revision=revision WHERE channel_id=$1")
        .bind(&op.channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    if let Some(previous) = find_receipt_conn(&mut tx, op).await? {
        tx.commit().await.map_err(db)?;
        return Ok((previous, true));
    }
    let head = read_head(&mut tx, &op.channel_id).await?;
    match head {
        Some(h)
            if h.session_id == op.session_id
                && h.revision == op.expected_revision
                && h.server_id == c.next_head.server_id => {}
        _ => {
            return Err(MusicErr::new(
                Sentinel::Conflict,
                "music session or revision changed",
            ));
        }
    }
    let updated = sqlx::query(
        "UPDATE music_control_heads SET session_id=$1,revision=$2 WHERE channel_id=$3 AND session_id=$4 AND revision=$5",
    )
    .bind(&c.next_head.session_id)
    .bind(c.next_head.revision as i64)
    .bind(&op.channel_id)
    .bind(&op.session_id)
    .bind(op.expected_revision as i64)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if updated.rows_affected() != 1 {
        return Err(MusicErr::bare(Sentinel::Conflict));
    }
    match &c.session {
        None => delete_tx(&mut tx, &op.channel_id).await?,
        Some(s) => save_tx(&mut tx, s).await?,
    }
    sqlx::query(
        "INSERT INTO music_operation_receipts(channel_id,actor_id,request_id,session_id,request_hash,expected_revision,result_json) VALUES($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(&op.channel_id)
    .bind(&op.actor_id)
    .bind(&op.request_id)
    .bind(&op.session_id)
    .bind(&op.request_hash)
    .bind(op.expected_revision as i64)
    .bind(&c.result)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    tx.commit().await.map_err(db)?;
    Ok((c.result, false))
}

/// SaveMusicTransition: a trusted playback transition under the head CAS.
pub async fn save_transition(
    pool: &PgPool,
    next: &Head,
    session: Option<&Session>,
) -> Result<(), MusicErr> {
    if let Some(s) = session
        && (s.session_id != next.session_id
            || s.channel_id != next.channel_id
            || s.server_id != next.server_id
            || s.revision != next.revision)
    {
        return Err(MusicErr::bare(Sentinel::BadRequest));
    }
    let mut tx = pool.begin().await.map_err(db)?;
    lock_identity(&mut tx).await?;
    let session = match session {
        Some(s) => {
            let mut copy = s.clone();
            copy.queue = sanitize(&mut tx, &s.queue).await?;
            Some(copy)
        }
        None => None,
    };
    sqlx::query("UPDATE music_control_heads SET revision=revision WHERE channel_id=$1")
        .bind(&next.channel_id)
        .execute(&mut *tx)
        .await
        .map_err(db)?;
    let head = read_head(&mut tx, &next.channel_id).await?;
    let head = match head {
        Some(h)
            if h.session_id == next.session_id
                && h.server_id == next.server_id
                && h.revision <= next.revision =>
        {
            h
        }
        _ => return Err(MusicErr::bare(Sentinel::Conflict)),
    };
    if head.revision == next.revision {
        let row = sqlx::query(
            "SELECT queue_json,repeat_mode,revision FROM music_sessions WHERE channel_id=$1",
        )
        .bind(&next.channel_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db)?;
        match (&session, row) {
            (None, None) => {
                tx.commit().await.map_err(db)?;
                return Ok(());
            }
            (Some(s), Some(row)) => {
                let raw: String = row.try_get(0).map_err(db)?;
                let mode: String = row.try_get(1).map_err(db)?;
                let revision: i64 = row.try_get(2).map_err(db)?;
                let expected = tracks_json(&s.queue, s.queue.is_empty());
                let equal = equal_queue_json(&expected, &raw)?;
                if equal && mode == s.repeat_mode && revision as u64 == s.revision {
                    tx.commit().await.map_err(db)?;
                    return Ok(());
                }
            }
            _ => {}
        }
        return Err(MusicErr::bare(Sentinel::Conflict));
    }
    let updated = sqlx::query(
        "UPDATE music_control_heads SET revision=$1 WHERE channel_id=$2 AND session_id=$3 AND revision<$1",
    )
    .bind(next.revision as i64)
    .bind(&next.channel_id)
    .bind(&next.session_id)
    .execute(&mut *tx)
    .await
    .map_err(db)?;
    if updated.rows_affected() != 1 {
        return Err(MusicErr::bare(Sentinel::Conflict));
    }
    match &session {
        None => delete_tx(&mut tx, &next.channel_id).await?,
        Some(s) => save_tx(&mut tx, s).await?,
    }
    tx.commit().await.map_err(db)
}

/// equalMusicQueueJSON: equal values with object keys in any order, the last
/// of equal keys, and numbers by their literals (UseNumber).
fn equal_queue_json(left: &str, right: &str) -> Result<bool, MusicErr> {
    let parse = |s: &str| {
        crate::gojson::parse_document(s.as_bytes())
            .map(crate::gojson::Value::into_any)
            .ok_or_else(|| MusicErr::Internal("invalid music queue JSON".into()))
    };
    Ok(parse(left)? == parse(right)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// sanitizeMusicTracks returns its copy before any query when no track
    /// names a requester (repository/music_requester_privacy.go:69-71), so
    /// a dead database is never asked; a track that names one is.
    #[tokio::test]
    async fn no_requester_needs_no_database() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(std::time::Duration::from_millis(200))
            .connect_lazy("postgres://u:p@127.0.0.1:1/none")
            .expect("lazy pool");
        let anonymous = vec![
            Track {
                queue_item_id: "a".into(),
                requested_by_name: "Name".into(),
                ..Track::default()
            },
            Track {
                queue_item_id: "b".into(),
                ..Track::default()
            },
        ];
        let cleaned = sanitize_pool(&pool, &anonymous).await.expect("no query");
        assert_eq!(cleaned.len(), 2);
        assert_eq!(cleaned[0].queue_item_id, "a");
        assert_eq!(cleaned[0].requested_by_name, "Name");
        assert!(sanitize_pool(&pool, &[]).await.is_ok());
        let named = vec![Track {
            requested_by_user_id: "u".into(),
            ..Track::default()
        }];
        assert!(sanitize_pool(&pool, &named).await.is_err());
    }

    #[test]
    fn queues_are_equal_as_gos_any_is() {
        let eq = |a: &str, b: &str| equal_queue_json(a, b).ok();
        assert_eq!(
            eq(r#"[{"a":1,"b":[2]}]"#, r#"[ {"b":[2], "a":1} ]"#),
            Some(true)
        );
        assert_eq!(eq(r#"[{"a":1,"a":2}]"#, r#"[{"a":2}]"#), Some(true));
        assert_eq!(eq("[1]", "[1.0]"), Some(false));
        assert_eq!(eq("[1]", "[1] x"), None);
        let deep = |n| crate::gojson::tests::nested("mixed", n);
        let (at, past) = (deep(10_000), deep(10_001));
        assert_eq!(eq(&at, &at), Some(true));
        assert_eq!(eq(&at, &past), None);
    }

    /// A read that was not cut gives its connection back, whether it
    /// worked or failed: a pool of one still has the same backend.
    #[tokio::test]
    async fn a_read_under_a_context_keeps_its_connection() {
        use crate::export::pgcancel::tests::{backend_of, test_pool};
        let Some(pool) = test_pool(1).await else {
            return;
        };
        let before = backend_of(&pool).await;
        let ctx = super::super::service::CallerCtx::default();
        // The control database has no such table: the statement fails.
        assert!(head_in(&pool, &ctx, "c1").await.is_err());
        assert_eq!(backend_of(&pool).await, before);
    }
}
