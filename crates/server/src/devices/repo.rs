//! repository/sqlite_device.go, PostgreSQL branch. database/sql's scan
//! rules apply: a NULL into a string, int or time.Time fails the row.

use super::{Bundle, Device, OtpKey, PublicDevice, SignedPrekey};
use crate::db::wrap;
use crate::epoch_micros;
use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Row};

type DbResult<T> = Result<T, sqlx::Error>;

fn required<T>(v: Option<T>, what: &str) -> DbResult<T> {
    v.ok_or_else(|| sqlx::Error::Decode(format!("converting NULL {what} is unsupported").into()))
}

/// Register: the upsert on (user_id, device_id), then the canonical row read
/// back (its id is the old one on a conflict). A failed read-back is ignored
/// and leaves the zero times, as in Go.
pub async fn register(db: &mut PgConnection, d: &mut Device) -> DbResult<()> {
    let id = crate::auth::repo::random_hex(8);
    sqlx::query(
        "INSERT INTO user_devices (id, user_id, device_id, display_name, identity_key, signing_key, \
         signed_prekey, signed_prekey_id, signed_prekey_signature, registration_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) \
         ON CONFLICT(user_id, device_id) DO UPDATE SET \
         display_name = excluded.display_name, identity_key = excluded.identity_key, \
         signing_key = excluded.signing_key, signed_prekey = excluded.signed_prekey, \
         signed_prekey_id = excluded.signed_prekey_id, \
         signed_prekey_signature = excluded.signed_prekey_signature, \
         registration_id = excluded.registration_id, last_seen_at = CURRENT_TIMESTAMP",
    )
    .bind(&id)
    .bind(&d.user_id)
    .bind(&d.device_id)
    .bind(&d.display_name)
    .bind(&d.identity_key)
    .bind(&d.signing_key)
    .bind(&d.signed_prekey)
    .bind(d.signed_prekey_id)
    .bind(&d.signed_prekey_sig)
    .bind(d.registration_id)
    .execute(&mut *db)
    .await.map_err(wrap("failed to register device"))?;
    let row = sqlx::query(concat!(
        "SELECT id, ",
        epoch_micros!("last_seen_at"),
        ", ",
        epoch_micros!("created_at"),
        " FROM user_devices WHERE user_id = $1 AND device_id = $2"
    ))
    .bind(&d.user_id)
    .bind(&d.device_id)
    .fetch_optional(&mut *db)
    .await;
    // Scan assigns column by column and stops at the first failure.
    if let Ok(Some(r)) = row
        && let Ok(Some(id)) = r.try_get::<Option<String>, _>(0)
    {
        d.id = id;
        if let Ok(Some(seen)) = r.try_get::<Option<i64>, _>(1) {
            d.last_seen_at = Some(seen);
            if let Ok(Some(created)) = r.try_get::<Option<i64>, _>(2) {
                d.created_at = Some(created);
            }
        }
    }
    Ok(())
}

const DEVICE_COLUMNS: &str = concat!(
    "id, user_id, device_id, display_name, identity_key, signing_key, signed_prekey, signed_prekey_id, \
     signed_prekey_signature, registration_id, ",
    epoch_micros!("last_seen_at"),
    ", ",
    epoch_micros!("created_at")
);

fn scan_device(r: &PgRow) -> DbResult<Device> {
    Ok(Device {
        id: r.try_get(0)?,
        user_id: r.try_get(1)?,
        device_id: r.try_get(2)?,
        display_name: r.try_get(3)?,
        identity_key: r.try_get(4)?,
        signing_key: r.try_get(5)?,
        signed_prekey: r.try_get(6)?,
        signed_prekey_id: r.try_get(7)?,
        signed_prekey_sig: r.try_get(8)?,
        registration_id: r.try_get(9)?,
        last_seen_at: Some(required(r.try_get(10)?, "last_seen_at")?),
        created_at: Some(required(r.try_get(11)?, "created_at")?),
    })
}

/// ListByUser: newest first.
pub async fn list_by_user(db: &mut PgConnection, user: &str) -> DbResult<Vec<Device>> {
    let sql = format!(
        "SELECT {DEVICE_COLUMNS} FROM user_devices WHERE user_id = $1 ORDER BY created_at DESC"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(user)
        .fetch_all(db)
        .await
        .map_err(wrap("failed to list devices"))?
        .iter()
        .map(scan_device)
        .collect()
}

/// ListPublicByUser: newest first.
pub async fn list_public_by_user(db: &mut PgConnection, user: &str) -> DbResult<Vec<PublicDevice>> {
    let rows = sqlx::query(concat!(
        "SELECT device_id, display_name, identity_key, ",
        epoch_micros!("created_at"),
        ", ",
        epoch_micros!("last_seen_at"),
        " FROM user_devices WHERE user_id = $1 ORDER BY created_at DESC"
    ))
    .bind(user)
    .fetch_all(db)
    .await
    .map_err(wrap("failed to list public devices"))?;
    rows.iter()
        .map(|r| {
            Ok(PublicDevice {
                device_id: r.try_get(0)?,
                display_name: r.try_get(1)?,
                identity_key: r.try_get(2)?,
                created_at: Some(required(r.try_get(3)?, "created_at")?),
                last_seen_at: Some(required(r.try_get(4)?, "last_seen_at")?),
            })
        })
        .collect()
}

/// Delete: false when no row matched (prekeys go by cascade).
pub async fn delete(db: &mut PgConnection, user: &str, device: &str) -> DbResult<bool> {
    let r = sqlx::query("DELETE FROM user_devices WHERE user_id = $1 AND device_id = $2")
        .bind(user)
        .bind(device)
        .execute(db)
        .await
        .map_err(wrap("failed to delete device"))?;
    Ok(r.rows_affected() > 0)
}

/// UpdateSignedPrekey: false when no row matched.
pub async fn update_signed_prekey(
    db: &mut PgConnection,
    user: &str,
    device: &str,
    req: &SignedPrekey,
) -> DbResult<bool> {
    let r = sqlx::query(
        "UPDATE user_devices SET signed_prekey = $1, signed_prekey_id = $2, \
         signed_prekey_signature = $3, last_seen_at = CURRENT_TIMESTAMP \
         WHERE user_id = $4 AND device_id = $5",
    )
    .bind(&req.signed_prekey)
    .bind(req.signed_prekey_id)
    .bind(&req.signed_prekey_sig)
    .bind(user)
    .bind(device)
    .execute(db)
    .await
    .map_err(wrap("failed to update signed prekey"))?;
    Ok(r.rows_affected() > 0)
}

/// UploadPrekeys: one INSERT per key, duplicates ignored.
pub async fn upload_prekeys(
    db: &mut PgConnection,
    user: &str,
    device: &str,
    keys: &[OtpKey],
) -> DbResult<()> {
    for k in keys {
        sqlx::query(
            "INSERT INTO device_one_time_prekeys (user_id, device_id, prekey_id, public_key) \
             VALUES ($1, $2, $3, $4) ON CONFLICT DO NOTHING",
        )
        .bind(user)
        .bind(device)
        .bind(k.prekey_id)
        .bind(&k.public_key)
        .execute(&mut *db)
        .await
        .map_err(crate::db::wrap(format!(
            "failed to upload prekey {}",
            k.prekey_id
        )))?;
    }
    Ok(())
}

/// CountPrekeys.
pub async fn count_prekeys(db: &mut PgConnection, user: &str, device: &str) -> DbResult<i64> {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM device_one_time_prekeys WHERE user_id = $1 AND device_id = $2",
    )
    .bind(user)
    .bind(device)
    .fetch_one(db)
    .await
    .map_err(wrap("failed to count prekeys"))
}

/// ConsumePrekey: the oldest one-time prekey, deleted and returned.
async fn consume_prekey(
    db: &mut PgConnection,
    user: &str,
    device: &str,
) -> DbResult<Option<(i64, String)>> {
    let row = sqlx::query(concat!(
        "DELETE FROM device_one_time_prekeys WHERE id = (",
        "SELECT id FROM device_one_time_prekeys WHERE user_id = $1 AND device_id = $2 ",
        "ORDER BY created_at ASC LIMIT 1) ",
        "RETURNING id, device_id, user_id, prekey_id, public_key, ",
        epoch_micros!("created_at")
    ))
    .bind(user)
    .bind(device)
    .fetch_optional(db)
    .await
    .map_err(wrap("failed to consume prekey"))?;
    let Some(r) = row else { return Ok(None) };
    // The whole row is scanned, created_at included.
    let _: String = r.try_get(0)?;
    let _: String = r.try_get(1)?;
    let _: String = r.try_get(2)?;
    let prekey_id: i64 = r.try_get(3)?;
    let public_key: String = r.try_get(4)?;
    required(r.try_get::<Option<i64>, _>(5)?, "created_at")?;
    Ok(Some((prekey_id, public_key)))
}

/// GetPrekeyBundles: every device oldest first, each consuming one
/// one-time prekey in its own statement.
pub async fn prekey_bundles(db: &mut PgConnection, user: &str) -> DbResult<Vec<Bundle>> {
    let rows = sqlx::query(
        "SELECT device_id, registration_id, identity_key, signing_key, signed_prekey_id, \
         signed_prekey, signed_prekey_signature FROM user_devices WHERE user_id = $1 \
         ORDER BY created_at ASC",
    )
    .bind(user)
    .fetch_all(&mut *db)
    .await
    .map_err(wrap("failed to list devices for bundles"))?;
    let mut bundles = rows
        .iter()
        .map(|r| {
            Ok(Bundle {
                device_id: r.try_get(0)?,
                registration_id: r.try_get(1)?,
                identity_key: r.try_get(2)?,
                signing_key: r.try_get(3)?,
                signed_prekey_id: r.try_get(4)?,
                signed_prekey: r.try_get(5)?,
                signed_prekey_sig: r.try_get(6)?,
                one_time_prekey_id: None,
                one_time_prekey: None,
            })
        })
        .collect::<DbResult<Vec<Bundle>>>()?;
    for b in &mut bundles {
        let key = consume_prekey(db, user, &b.device_id).await;
        if let Some((id, key)) = key.map_err(wrap(format!(
            "failed to consume prekey for device {}",
            b.device_id
        )))? {
            b.one_time_prekey_id = Some(id);
            b.one_time_prekey = Some(key);
        }
    }
    Ok(bundles)
}
