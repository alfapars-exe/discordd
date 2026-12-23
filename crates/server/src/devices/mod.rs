//! E2EE devices (handlers/device.go, services/device_service.go,
//! repository/sqlite_device.go and device_tx.go): registration with the
//! initial one-time prekeys in one transaction, the device lists, delete,
//! signed-prekey rotation, prekey upload and count, and the X3DH prekey
//! bundles that consume one one-time prekey per device. Also the
//! conversation device roster (handlers/dm_device_roster.go
//! readDeviceRoster) that group and 1:1 DMs share.
//!
//! Go checks no key format: no base64, no byte length. The only checks are
//! the required fields after TrimSpace, the display name's 64 runes and its
//! steering characters, and a non-blank one-time prekey on upload.
//!
//! `device_list_update` (to the user and each of their servers),
//! `device_key_change` and `prekey_low` go over the hub as Go sends them;
//! the reads that only feed them (the member server list, the prekey
//! levels) only log their failures.

pub mod decode;
pub mod handlers;
mod repo;

use crate::auth::validate::contains_steering_chars;
use crate::gojson::{self, Value};
use crate::goresp::{GoError, Obj, Sentinel, json_string};
use crate::gotime::{ZERO_TIME, rfc3339_nano};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};

pub struct Devices {
    pool: PgPool,
}

type DevResult<T> = Result<T, GoError>;

fn internal(context: &str, e: impl std::fmt::Display) -> GoError {
    eprintln!("ERROR service.device {context}: {e}");
    GoError::bare(Sentinel::Internal)
}

fn time_json(micros: Option<i64>) -> String {
    format!(
        "\"{}\"",
        micros.map_or_else(|| ZERO_TIME.to_string(), rfc3339_nano)
    )
}

/// strings.TrimSpace.
pub(crate) fn trim_space(s: &str) -> String {
    s.trim_matches(char::is_whitespace).to_string()
}

/// models.Device.
#[derive(Debug, Clone, Default)]
pub struct Device {
    pub id: String,
    pub user_id: String,
    pub device_id: String,
    pub display_name: Option<String>,
    pub identity_key: String,
    pub signing_key: Option<String>,
    pub signed_prekey: String,
    pub signed_prekey_id: i64,
    pub signed_prekey_sig: String,
    pub registration_id: i64,
    pub last_seen_at: Option<i64>,
    pub created_at: Option<i64>,
}

impl Device {
    pub fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("id", &self.id)
            .str("user_id", &self.user_id)
            .str("device_id", &self.device_id);
        if let Some(n) = &self.display_name {
            o = o.str("display_name", n);
        }
        o = o.str("identity_key", &self.identity_key);
        if let Some(k) = &self.signing_key {
            o = o.str("signing_key", k);
        }
        o.str("signed_prekey", &self.signed_prekey)
            .raw("signed_prekey_id", &self.signed_prekey_id.to_string())
            .str("signed_prekey_signature", &self.signed_prekey_sig)
            .raw("registration_id", &self.registration_id.to_string())
            .raw("last_seen_at", &time_json(self.last_seen_at))
            .raw("created_at", &time_json(self.created_at))
            .finish()
    }
}

/// models.DevicePublicInfo.
#[derive(Debug, Clone, Default)]
pub struct PublicDevice {
    pub device_id: String,
    pub display_name: Option<String>,
    pub identity_key: String,
    pub created_at: Option<i64>,
    pub last_seen_at: Option<i64>,
}

impl PublicDevice {
    fn to_json(&self) -> String {
        let mut o = Obj::new().str("device_id", &self.device_id);
        if let Some(n) = &self.display_name {
            o = o.str("display_name", n);
        }
        o.str("identity_key", &self.identity_key)
            .raw("created_at", &time_json(self.created_at))
            .raw("last_seen_at", &time_json(self.last_seen_at))
            .finish()
    }
}

/// models.PrekeyBundle.
#[derive(Debug, Clone, Default)]
pub struct Bundle {
    pub device_id: String,
    pub registration_id: i64,
    pub identity_key: String,
    pub signing_key: Option<String>,
    pub signed_prekey_id: i64,
    pub signed_prekey: String,
    pub signed_prekey_sig: String,
    pub one_time_prekey_id: Option<i64>,
    pub one_time_prekey: Option<String>,
}

impl Bundle {
    fn to_json(&self) -> String {
        let mut o = Obj::new()
            .str("device_id", &self.device_id)
            .raw("registration_id", &self.registration_id.to_string())
            .str("identity_key", &self.identity_key);
        if let Some(k) = &self.signing_key {
            o = o.str("signing_key", k);
        }
        o = o
            .raw("signed_prekey_id", &self.signed_prekey_id.to_string())
            .str("signed_prekey", &self.signed_prekey)
            .str("signed_prekey_signature", &self.signed_prekey_sig);
        if let Some(id) = self.one_time_prekey_id {
            o = o.raw("one_time_prekey_id", &id.to_string());
        }
        if let Some(k) = &self.one_time_prekey {
            o = o.str("one_time_prekey", k);
        }
        o.finish()
    }
}

fn list_json<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    format!("[{}]", items.iter().map(f).collect::<Vec<_>>().join(","))
}

/// models.OTPKey.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OtpKey {
    pub prekey_id: i64,
    pub public_key: String,
}

fn otp_elem(slot: &mut OtpKey, v: Value) -> bool {
    decode::walk(v, &["prekey_id", "public_key"], |i, v| match i {
        0 => decode::int(&mut slot.prekey_id, v),
        _ => decode::str(&mut slot.public_key, v),
    })
    .ok
}

/// models.RegisterDeviceRequest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegisterRequest {
    pub device_id: String,
    pub display_name: String,
    pub identity_key: String,
    pub signing_key: String,
    pub signed_prekey: String,
    pub signed_prekey_id: i64,
    pub signed_prekey_sig: String,
    pub registration_id: i64,
    pub one_time_prekeys: Vec<OtpKey>,
}

/// json.NewDecoder(r.Body).Decode(&req): None is any decode error.
pub fn decode_register(body: &[u8]) -> Option<RegisterRequest> {
    let value = gojson::first_value(body).ok()?;
    let mut r = RegisterRequest::default();
    let mut otps = decode::Slice::new();
    let w = decode::walk(
        value,
        &[
            "device_id",
            "display_name",
            "identity_key",
            "signing_key",
            "signed_prekey",
            "signed_prekey_id",
            "signed_prekey_signature",
            "registration_id",
            "one_time_prekeys",
        ],
        |i, v| match i {
            0 => decode::str(&mut r.device_id, v),
            1 => decode::str(&mut r.display_name, v),
            2 => decode::str(&mut r.identity_key, v),
            3 => decode::str(&mut r.signing_key, v),
            4 => decode::str(&mut r.signed_prekey, v),
            5 => decode::int(&mut r.signed_prekey_id, v),
            6 => decode::str(&mut r.signed_prekey_sig, v),
            7 => decode::int(&mut r.registration_id, v),
            _ => otps.set(v, otp_elem),
        },
    );
    r.one_time_prekeys = otps.finish();
    w.ok.then_some(r)
}

/// models.UploadPrekeysRequest.
pub fn decode_upload(body: &[u8]) -> Option<Vec<OtpKey>> {
    let value = gojson::first_value(body).ok()?;
    let mut otps = decode::Slice::new();
    let w = decode::walk(value, &["one_time_prekeys"], |_, v| otps.set(v, otp_elem));
    w.ok.then(|| otps.finish())
}

/// models.UpdateSignedPrekeyRequest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SignedPrekey {
    pub signed_prekey: String,
    pub signed_prekey_id: i64,
    pub signed_prekey_sig: String,
}

pub fn decode_signed_prekey(body: &[u8]) -> Option<SignedPrekey> {
    let value = gojson::first_value(body).ok()?;
    let mut r = SignedPrekey::default();
    let w = decode::walk(
        value,
        &[
            "signed_prekey",
            "signed_prekey_id",
            "signed_prekey_signature",
        ],
        |i, v| match i {
            0 => decode::str(&mut r.signed_prekey, v),
            1 => decode::int(&mut r.signed_prekey_id, v),
            _ => decode::str(&mut r.signed_prekey_sig, v),
        },
    );
    w.ok.then_some(r)
}

impl RegisterRequest {
    /// RegisterDeviceRequest.Validate: trims what it checks.
    fn validate(&mut self) -> Result<(), &'static str> {
        self.device_id = trim_space(&self.device_id);
        if self.device_id.is_empty() {
            return Err("device_id is required");
        }
        self.identity_key = trim_space(&self.identity_key);
        if self.identity_key.is_empty() {
            return Err("identity_key is required");
        }
        self.signed_prekey = trim_space(&self.signed_prekey);
        if self.signed_prekey.is_empty() {
            return Err("signed_prekey is required");
        }
        self.signed_prekey_sig = trim_space(&self.signed_prekey_sig);
        if self.signed_prekey_sig.is_empty() {
            return Err("signed_prekey_signature is required");
        }
        self.display_name = trim_space(&self.display_name);
        if self.display_name.chars().count() > 64 {
            return Err("display_name must be at most 64 characters");
        }
        if contains_steering_chars(&self.display_name) {
            return Err("display_name contains disallowed control or formatting characters");
        }
        Ok(())
    }
}

fn bad_request(text: &str) -> GoError {
    GoError::new(Sentinel::BadRequest, text)
}

/// The conversation roster: members in order, each one's devices by id
/// with the v1 key revision.
pub struct Roster {
    pub members: Vec<(String, Vec<(String, String)>)>,
}

impl Roster {
    /// models.DMDeviceRoster's fields, without the closing brace, so a
    /// caller can embed it (the group roster adds `key_epoch`).
    pub fn fields_json(&self) -> String {
        let members = list_json(&self.members, |(user, devices)| {
            Obj::new()
                .str("user_id", user)
                .raw(
                    "devices",
                    &list_json(devices, |(id, rev)| {
                        Obj::new()
                            .str("device_id", id)
                            .str("key_revision", rev)
                            .finish()
                    }),
                )
                .finish()
        });
        let mut o = Obj::new()
            .raw("version", "1")
            .raw("members", &members)
            .finish();
        o.pop();
        o
    }
}

/// The v1 key revision shared with clients: SHA-256 of the domain prefix
/// and `json.Marshal([identity_key, signing_key or null, registration_id])`.
pub fn key_revision(identity_key: &str, signing_key: Option<&str>, registration_id: i64) -> String {
    let encoded = format!(
        "[{},{},{registration_id}]",
        json_string(identity_key),
        signing_key.map_or_else(|| "null".to_string(), json_string)
    );
    let mut h = Sha256::new();
    h.update(b"hichat-device-roster-v1\x00");
    h.update(encoded.as_bytes());
    crate::auth::repo::hex_lower(&h.finalize())
}

/// readDeviceRoster: every member's devices read before anything is written.
pub async fn read_roster(db: &mut PgConnection, members: &[String]) -> DevResult<Roster> {
    let mut out = Roster {
        members: Vec::with_capacity(members.len()),
    };
    for member in members {
        let devices = repo::list_by_user(db, member)
            .await
            .map_err(|e| internal("failed to read conversation device roster", e))?;
        let mut refs: Vec<(String, String)> = devices
            .iter()
            .map(|d| {
                (
                    d.device_id.clone(),
                    key_revision(&d.identity_key, d.signing_key.as_deref(), d.registration_id),
                )
            })
            .collect();
        // sort.Slice is not stable, but device ids are unique per user.
        refs.sort_by(|a, b| a.0.cmp(&b.0));
        out.members.push((member.clone(), refs));
    }
    Ok(out)
}

impl Devices {
    pub fn new(pool: PgPool) -> Devices {
        Devices { pool }
    }

    async fn conn(&self) -> DevResult<sqlx::pool::PoolConnection<sqlx::Postgres>> {
        self.pool
            .acquire()
            .await
            .map_err(|e| internal("acquire", e))
    }

    /// RegisterDevice.
    pub async fn register(&self, user: &str, mut req: RegisterRequest) -> DevResult<String> {
        if let Err(text) = req.validate() {
            return Err(bad_request(text));
        }
        let mut device = Device {
            user_id: user.to_string(),
            device_id: req.device_id.clone(),
            identity_key: req.identity_key.clone(),
            signed_prekey: req.signed_prekey.clone(),
            signed_prekey_id: req.signed_prekey_id,
            signed_prekey_sig: req.signed_prekey_sig.clone(),
            registration_id: req.registration_id,
            display_name: (!req.display_name.is_empty()).then(|| req.display_name.clone()),
            signing_key: (!req.signing_key.is_empty()).then(|| req.signing_key.clone()),
            ..Default::default()
        };
        let mut tx = self
            .pool
            .begin()
            .await
            .map_err(|e| internal("register device", e))?;
        repo::register(&mut tx, &mut device)
            .await
            .map_err(|e| internal("failed to register device", e))?;
        if !req.one_time_prekeys.is_empty() {
            repo::upload_prekeys(&mut tx, user, &req.device_id, &req.one_time_prekeys)
                .await
                .map_err(|e| internal("failed to upload initial prekeys", e))?;
        }
        tx.commit()
            .await
            .map_err(|e| internal("register device commit", e))?;
        self.list_update(user, "added", &req.device_id).await;
        Ok(device.to_json())
    }

    /// ListDevices: `[]` when there are none.
    pub async fn list(&self, user: &str) -> DevResult<String> {
        let mut c = self.conn().await?;
        let devices = repo::list_by_user(&mut c, user)
            .await
            .map_err(|e| internal("failed to list devices", e))?;
        Ok(list_json(&devices, Device::to_json))
    }

    /// ListPublicDevices: `[]` when there are none.
    pub async fn list_public(&self, user: &str) -> DevResult<String> {
        let mut c = self.conn().await?;
        let devices = repo::list_public_by_user(&mut c, user)
            .await
            .map_err(|e| internal("failed to list public devices", e))?;
        Ok(list_json(&devices, PublicDevice::to_json))
    }

    /// DeleteDevice.
    pub async fn delete(&self, user: &str, device: &str) -> DevResult<()> {
        let mut c = self.conn().await?;
        match repo::delete(&mut c, user, device).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to delete device: not found",
                ));
            }
            Err(e) => return Err(internal("failed to delete device", e)),
        }
        // list_update reads on a connection of its own.
        drop(c);
        self.list_update(user, "removed", device).await;
        Ok(())
    }

    /// UpdateSignedPrekey: stores the values untrimmed (Validate only reads).
    pub async fn update_signed_prekey(
        &self,
        user: &str,
        device: &str,
        req: SignedPrekey,
    ) -> DevResult<()> {
        if trim_space(&req.signed_prekey).is_empty() {
            return Err(bad_request("signed_prekey is required"));
        }
        if trim_space(&req.signed_prekey_sig).is_empty() {
            return Err(bad_request("signed_prekey_signature is required"));
        }
        let mut c = self.conn().await?;
        match repo::update_signed_prekey(&mut c, user, device, &req).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(GoError::chain(
                    Sentinel::NotFound,
                    "failed to update signed prekey: not found",
                ));
            }
            Err(e) => return Err(internal("failed to update signed prekey", e)),
        }
        crate::messages::hubcast::to_user(
            user,
            "device_key_change",
            &Obj::new()
                .str("user_id", user)
                .str("device_id", device)
                .finish(),
        );
        Ok(())
    }

    /// UploadPrekeys: one autocommit INSERT per key, as Go runs them.
    pub async fn upload_prekeys(
        &self,
        user: &str,
        device: &str,
        keys: Vec<OtpKey>,
    ) -> DevResult<()> {
        if keys.is_empty() {
            return Err(bad_request("at least one prekey is required"));
        }
        if keys.iter().any(|k| trim_space(&k.public_key).is_empty()) {
            return Err(bad_request("prekey public_key cannot be empty"));
        }
        let mut c = self.conn().await?;
        repo::upload_prekeys(&mut c, user, device, &keys)
            .await
            .map_err(|e| internal("failed to upload prekeys", e))
    }

    /// GetPrekeyBundles: `null` when the user has no device.
    pub async fn prekey_bundles(&self, user: &str) -> DevResult<String> {
        let mut c = self.conn().await?;
        let bundles = repo::prekey_bundles(&mut c, user)
            .await
            .map_err(|e| internal("failed to get prekey bundles", e))?;
        self.check_prekey_levels(&mut c, user).await;
        if bundles.is_empty() {
            return Ok("null".into());
        }
        Ok(list_json(&bundles, Bundle::to_json))
    }

    /// device_list_update to the user, then to every server the user is a
    /// member of (broadcastToUserServers; a failed list is only logged).
    async fn list_update(&self, user: &str, action: &str, device: &str) {
        let data = Obj::new()
            .str("user_id", user)
            .str("action", action)
            .str("device_id", device)
            .finish();
        crate::messages::hubcast::to_user(user, "device_list_update", &data);
        let servers: Result<Vec<String>, sqlx::Error> =
            sqlx::query_scalar("SELECT server_id FROM server_members WHERE user_id = $1")
                .bind(user)
                .fetch_all(&self.pool)
                .await;
        match servers {
            Ok(ids) => {
                for server in ids {
                    let data = data.clone();
                    crate::hub::Hub.to_server(&server, "device_list_update", move || data);
                }
            }
            Err(e) => {
                eprintln!(
                    "ERROR service.device failed to list user servers for device broadcast user_id={user} err=failed to get member server ids: {e}"
                );
                crate::logx::Rec::error(
                    "service.device",
                    "failed to list user servers for device broadcast",
                )
                .str("user_id", user)
                .err(
                    "err",
                    &format!(
                        "failed to get member server ids: {}",
                        crate::logx::db_err_text(&e)
                    ),
                )
                .forward();
            }
        }
    }

    /// checkPrekeyLevels: prekey_low for each device under 10 one-time
    /// prekeys. Failed reads are only logged.
    async fn check_prekey_levels(&self, c: &mut PgConnection, user: &str) {
        let devices = match repo::list_by_user(c, user).await {
            Ok(d) => d,
            Err(e) => {
                eprintln!("ERROR service.device failed to list devices for prekey check err={e}");
                crate::logx::Rec::error(
                    "service.device",
                    "failed to list devices for prekey check",
                )
                .err(
                    "err",
                    &format!("failed to list devices: {}", crate::logx::err_text(&e)),
                )
                .forward();
                return;
            }
        };
        for d in devices {
            match repo::count_prekeys(c, user, &d.device_id).await {
                Ok(n) if n < 10 => crate::messages::hubcast::to_user(
                    user,
                    "prekey_low",
                    &Obj::new()
                        .str("device_id", &d.device_id)
                        .raw("remaining", &n.to_string())
                        .finish(),
                ),
                Ok(_) => {}
                Err(e) => {
                    eprintln!(
                        "ERROR service.device failed to count prekeys for device device_id={} err={e}",
                        d.device_id
                    );
                    crate::logx::Rec::error("service.device", "failed to count prekeys for device")
                        .str("device_id", &d.device_id)
                        .err(
                            "err",
                            &format!("failed to count prekeys: {}", crate::logx::err_text(&e)),
                        )
                        .forward();
                }
            }
        }
    }

    /// GetPrekeyCount.
    pub async fn prekey_count(&self, user: &str, device: &str) -> DevResult<i64> {
        let mut c = self.conn().await?;
        repo::count_prekeys(&mut c, user, device)
            .await
            .map_err(|e| internal("failed to count prekeys", e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tools/device-decode-vectors.go: RegisterDeviceRequest and
    /// UploadPrekeysRequest through json.NewDecoder(r.Body).Decode.
    #[test]
    fn device_bodies_decode_like_go() {
        let vectors = include_str!("../../tests/device_decode_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = hex::decode(f[1]).unwrap();
            let shown = match f[0] {
                "register" => decode_register(&body).map(|r| {
                    let keys: Vec<String> = r
                        .one_time_prekeys
                        .iter()
                        .map(|k| format!("{}:{}", k.prekey_id, hex::encode(&k.public_key)))
                        .collect();
                    format!(
                        "{}|{}|{}|{}|{}|{}|{}|{}|{}",
                        hex::encode(&r.device_id),
                        hex::encode(&r.display_name),
                        hex::encode(&r.identity_key),
                        hex::encode(&r.signing_key),
                        hex::encode(&r.signed_prekey),
                        r.signed_prekey_id,
                        hex::encode(&r.signed_prekey_sig),
                        r.registration_id,
                        keys.join(",")
                    )
                }),
                _ => decode_upload(&body).map(|keys| {
                    keys.iter()
                        .map(|k| format!("{}:{}", k.prekey_id, hex::encode(&k.public_key)))
                        .collect::<Vec<_>>()
                        .join(",")
                }),
            };
            let got = shown.map_or("fail".to_string(), |s| format!("ok\t{s}"));
            assert_eq!(got, f[2..].join("\t"), "{line}");
            n += 1;
        }
        assert!(n > 30, "{n}");
    }

    /// tools/device-decode-vectors.go: readDeviceRoster's key revision.
    #[test]
    fn key_revision_matches_go() {
        let vectors = include_str!("../../tests/device_roster_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let identity = String::from_utf8(hex::decode(f[0]).unwrap()).unwrap();
            let signing =
                (f[1] != "nil").then(|| String::from_utf8(hex::decode(f[1]).unwrap()).unwrap());
            let reg: i64 = f[2].parse().unwrap();
            assert_eq!(
                key_revision(&identity, signing.as_deref(), reg),
                f[3],
                "{line}"
            );
            n += 1;
        }
        assert!(n > 5, "{n}");
    }
}
