//! inviteService (services/invite_service.go) and sqliteInviteRepo: list,
//! create, delete and the public preview. Join's Validate and MarkUsed come
//! with JoinServer.
use crate::logx::err_text;

use super::{Servers, ServersResult, internal};
use crate::goresp::{GoError, Obj, Sentinel};
use crate::gotime::rfc3339_nano;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

fn fail(text: String) -> GoError {
    GoError::chain(Sentinel::Internal, text)
}

macro_rules! invite_columns {
    ($p:literal) => {
        concat!(
            $p,
            "code, ",
            $p,
            "server_id, ",
            $p,
            "created_by, ",
            $p,
            "max_uses, ",
            $p,
            "uses, ",
            "(EXTRACT(EPOCH FROM ",
            $p,
            "expires_at) * 1000000)::bigint",
            ", ",
            "(EXTRACT(EPOCH FROM ",
            $p,
            "created_at) * 1000000)::bigint",
            ", ",
            $p,
            "channel_id"
        )
    };
}

/// models.Invite as Go scans it: a NULL in a non-pointer column fails the
/// scan.
#[derive(Debug)]
pub struct Invite {
    pub code: String,
    pub server_id: String,
    pub created_by: String,
    pub max_uses: i64,
    pub uses: i64,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub channel_id: Option<String>,
}

fn required<T>(v: Option<T>, column: &str) -> Result<T, String> {
    v.ok_or_else(|| format!("converting NULL to {column} is unsupported"))
}

impl Invite {
    fn from_row(row: &PgRow) -> Result<Invite, String> {
        let get = |e: sqlx::Error| err_text(&e);
        Ok(Invite {
            code: required(row.try_get(0).map_err(get)?, "string")?,
            server_id: required(row.try_get(1).map_err(get)?, "string")?,
            created_by: required(row.try_get(2).map_err(get)?, "string")?,
            max_uses: required(row.try_get(3).map_err(get)?, "int")?,
            uses: required(row.try_get(4).map_err(get)?, "int")?,
            expires_at: row.try_get(5).map_err(get)?,
            created_at: required(row.try_get(6).map_err(get)?, "time.Time")?,
            channel_id: row.try_get(7).map_err(get)?,
        })
    }

    fn fields(&self) -> Obj {
        let mut o = Obj::new()
            .str("code", &self.code)
            .str("server_id", &self.server_id)
            .str("created_by", &self.created_by)
            .raw("max_uses", &self.max_uses.to_string())
            .raw("uses", &self.uses.to_string());
        o = match self.expires_at {
            Some(t) => o.str("expires_at", &rfc3339_nano(t)),
            None => o.raw("expires_at", "null"),
        };
        o = o.str("created_at", &rfc3339_nano(self.created_at));
        if let Some(c) = &self.channel_id {
            o = o.str("channel_id", c);
        }
        o
    }

    pub fn to_json(&self) -> String {
        self.fields().finish()
    }
}

/// sqliteInviteRepo.GetByCode: Ok(None) is ErrNotFound, Err a scan or
/// query failure.
pub async fn invite_by_code(conn: &mut PgConnection, code: &str) -> Result<Option<Invite>, String> {
    let row = sqlx::query(concat!(
        "SELECT ",
        invite_columns!(""),
        " FROM invites WHERE code = $1"
    ))
    .bind(code)
    .fetch_optional(conn)
    .await
    .map_err(|e| format!("failed to get invite: {e}", e = err_text(&e)))?;
    match row {
        None => Ok(None),
        Some(r) => Invite::from_row(&r)
            .map(Some)
            .map_err(|e| format!("failed to get invite: {e}", e = err_text(&e))),
    }
}

/// CreateInviteRequest after Validate.
pub struct CreateInvite {
    pub max_uses: i64,
    pub expires_in: i64,
    pub channel_id: String,
}

/// time.Now().Add(time.Duration(minutes) * time.Minute) as pgx binds it:
/// the Duration product wraps, the bound value is truncated to
/// microseconds.
fn expiry_micros(minutes: i64) -> i64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as i128;
    let d = i128::from(minutes.wrapping_mul(60_000_000_000));
    (now + d).div_euclid(1000) as i64
}

impl Servers {
    /// inviteService.ListByServer: `[]` when empty, newest first.
    pub async fn invites(&self, server: &str) -> ServersResult<String> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            invite_columns!("i."),
            ", COALESCE(u.username, ''), u.display_name FROM invites i \
             LEFT JOIN users u ON u.id = i.created_by WHERE i.server_id = $1 \
             ORDER BY i.created_at DESC"
        ))
        .bind(server)
        .fetch_all(&mut *conn)
        .await
        .map_err(|e| {
            fail(format!(
                "failed to list invites: failed to list invites: {e}",
                e = err_text(&e)
            ))
        })?;
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            let invite = Invite::from_row(row).map_err(|e| {
                fail(format!(
                    "failed to list invites: failed to scan invite: {e}",
                    e = err_text(&e)
                ))
            })?;
            let username: String = row.try_get(8).map_err(internal)?;
            let display: Option<String> = row.try_get(9).map_err(internal)?;
            let mut o = invite.fields().str("creator_username", &username);
            o = match display {
                Some(d) => o.str("creator_display_name", &d),
                None => o.raw("creator_display_name", "null"),
            };
            items.push(o.finish());
        }
        Ok(format!("[{}]", items.join(",")))
    }

    /// inviteService.Create: 16 hex characters from 8 random bytes, a
    /// channel scoped to this server in the INSERT itself, then the row
    /// read back.
    pub async fn create_invite(
        &self,
        server: &str,
        created_by: &str,
        req: CreateInvite,
    ) -> ServersResult<String> {
        if req.max_uses < 0 {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "max_uses cannot be negative",
            ));
        }
        if req.expires_in < 0 {
            return Err(GoError::new(
                Sentinel::BadRequest,
                "expires_in cannot be negative",
            ));
        }
        let mut raw = [0u8; 8];
        getrandom::fill(&mut raw).map_err(|e| {
            fail(format!(
                "failed to generate invite code: {e}",
                e = err_text(&e)
            ))
        })?;
        let code: String = raw.iter().map(|b| format!("{b:02x}")).collect();
        let expires = (req.expires_in > 0).then(|| rfc3339_nano(expiry_micros(req.expires_in)));
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        if req.channel_id.is_empty() {
            sqlx::query(
                "INSERT INTO invites (code, server_id, created_by, max_uses, uses, expires_at, channel_id) \
                 VALUES ($1, $2, $3, $4, 0, CAST($5 AS TIMESTAMPTZ), NULL)",
            )
            .bind(&code)
            .bind(server)
            .bind(created_by)
            .bind(req.max_uses)
            .bind(&expires)
            .execute(&mut *conn)
            .await
            .map_err(|e| fail(format!("failed to create invite: failed to create invite: {e}", e = err_text(&e))))?;
        } else {
            let done = sqlx::query(
                "INSERT INTO invites (code, server_id, created_by, max_uses, uses, expires_at, channel_id) \
                 SELECT $1, $2, $3, $4, 0, CAST($5 AS TIMESTAMPTZ), id FROM channels \
                 WHERE id = $6 AND server_id = $7 AND type <> 'thread'",
            )
            .bind(&code)
            .bind(server)
            .bind(created_by)
            .bind(req.max_uses)
            .bind(&expires)
            .bind(&req.channel_id)
            .bind(server)
            .execute(&mut *conn)
            .await
            .map_err(|e| fail(format!("failed to create invite: failed to create invite: {e}", e = err_text(&e))))?;
            if done.rows_affected() == 0 {
                return Err(GoError::chain(
                    Sentinel::BadRequest,
                    "failed to create invite: bad request: invite channel is outside this server",
                ));
            }
        }
        match invite_by_code(&mut conn, &code).await {
            Ok(Some(i)) => Ok(i.to_json()),
            Ok(None) => Err(GoError::chain(
                Sentinel::NotFound,
                "failed to get created invite: not found",
            )),
            Err(e) => Err(fail(format!(
                "failed to get created invite: {e}",
                e = err_text(&e)
            ))),
        }
    }

    /// inviteService.Delete: by code alone, as Go does.
    pub async fn delete_invite(&self, code: &str) -> ServersResult<()> {
        let mut conn = self.pool.acquire().await.map_err(internal)?;
        let done = sqlx::query("DELETE FROM invites WHERE code = $1")
            .bind(code)
            .execute(&mut *conn)
            .await
            .map_err(|e| {
                fail(format!(
                    "failed to delete invite: failed to delete invite: {e}",
                    e = err_text(&e)
                ))
            })?;
        if done.rows_affected() == 0 {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to delete invite: not found",
            ));
        }
        Ok(())
    }

    /// inviteService.GetPreview: any lookup failure is the 404, expired and
    /// used-up invites still preview.
    pub async fn invite_preview(&self, code: &str) -> ServersResult<String> {
        self.preview(code, true).await
    }

    /// GetPreview as serveInviteOG (invite_og.go:43) uses it: the error is
    /// dropped there, so a lookup the database fails leaves no line
    /// anywhere. None is any failure.
    pub async fn invite_preview_unlogged(&self, code: &str) -> Option<String> {
        self.preview(code, false).await.ok()
    }

    /// `report` is whether a database failure prints its line (the handler
    /// of the public route reports it; the crawler page does not).
    async fn preview(&self, code: &str, report: bool) -> ServersResult<String> {
        let failed = |text: String| {
            if report {
                fail(text)
            } else {
                GoError::bare(Sentinel::Internal)
            }
        };
        let mut conn = self.pool.acquire().await.map_err(|e| {
            if report {
                internal(e)
            } else {
                GoError::bare(Sentinel::Internal)
            }
        })?;
        let invite = match invite_by_code(&mut conn, code).await {
            Ok(Some(i)) => i,
            _ => return Err(GoError::new(Sentinel::NotFound, "invalid invite code")),
        };
        let server = match super::repo::server_by_id(&mut conn, &invite.server_id).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to get server for invite preview: not found",
                ));
            }
            Err(e) => {
                return Err(failed(format!(
                    "failed to get server for invite preview: {e}",
                    e = err_text(&e)
                )));
            }
        };
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM server_members WHERE server_id = $1")
                .bind(&invite.server_id)
                .fetch_one(&mut *conn)
                .await
                .map_err(|e| {
                    failed(format!(
                        "failed to get member count for invite preview: {e}",
                        e = err_text(&e)
                    ))
                })?;
        let mut o = Obj::new().str("server_name", &server.name);
        o = match &server.icon_url {
            Some(u) => o.str("server_icon_url", u),
            None => o.raw("server_icon_url", "null"),
        };
        Ok(o.raw("member_count", &count.to_string()).finish())
    }
}
