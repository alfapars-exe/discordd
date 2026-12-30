//! Profile cosmetics: handlers/cosmetic.go, services/cosmetic_service.go,
//! cosmetic_entitlements.go, repository/sqlite_cosmetic.go and the asset
//! rules of models/cosmetics.go and cosmetic_contrast.go.
//!
//! A committed change broadcasts `user_cosmetics_update` (broadcastEquip,
//! broadcastServer); the reads that feed it only log a failure.

use super::{Media, MediaResult, internal};
use crate::epoch_micros;
use crate::gojson::{self, Members, Value};
use crate::goresp::{self, GoError, Obj, json_string};
use crate::gotime::rfc3339_nano;
use crate::ratelimit::format_retry_message;
use crate::servers::repo::is_member;
use crate::web::{App, Ctx, HandlerFuture};
use axum::body::Body;
use axum::http::{Response, StatusCode};
use regex::Regex;
use sqlx::{PgConnection, PgPool, Row};
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock};

/// models.CosmeticTypes, in the order Equip walks them.
pub const TYPES: [&str; 5] = [
    "avatar_frame",
    "nameplate",
    "name_style",
    "profile_theme",
    "profile_effect",
];

const ASSET_MAX_BYTES: usize = 512;
const LOOKUP_MAX_IDS: usize = 100;
const CONTRAST_MIN: f64 = 4.5;
const CONTRAST_REFERENCE: &str = "#3b4252";

static ID_PATTERN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap());
static RASTER_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/api/uploads/cosmetics/[a-f0-9]{16}\.png$").unwrap());
static RASTER_ANIMATED_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^/api/uploads/cosmetics/[a-f0-9]{16}\.gif$").unwrap());

/// The cosmetic sentinels the handler maps to its own codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CosmeticErr {
    SlotsInvalid,
    SlotMismatch,
    ScopeMismatch,
    NotOwned,
    IdsInvalid,
    RequestInvalid,
    NotFound,
}

pub enum Failure {
    Cosmetic(CosmeticErr),
    Go(GoError),
}

impl From<CosmeticErr> for Failure {
    fn from(e: CosmeticErr) -> Self {
        Failure::Cosmetic(e)
    }
}

impl From<GoError> for Failure {
    fn from(e: GoError) -> Self {
        Failure::Go(e)
    }
}

/// writeCosmeticError.
fn write_error(f: &Failure, request_id: &str) -> Response<Body> {
    let (status, msg, code) = match f {
        Failure::Go(e) => return goresp::error(e, request_id),
        Failure::Cosmetic(c) => match c {
            CosmeticErr::SlotsInvalid => (
                StatusCode::BAD_REQUEST,
                "invalid cosmetic slots",
                "COSMETIC_SLOTS_INVALID",
            ),
            CosmeticErr::SlotMismatch => (
                StatusCode::BAD_REQUEST,
                "cosmetic item does not fit this slot",
                "COSMETIC_SLOT_MISMATCH",
            ),
            CosmeticErr::ScopeMismatch => (
                StatusCode::BAD_REQUEST,
                "a server cosmetic can only be worn on its own server",
                "COSMETIC_SCOPE_MISMATCH",
            ),
            CosmeticErr::NotOwned => (
                StatusCode::FORBIDDEN,
                "you do not own this cosmetic",
                "COSMETIC_NOT_OWNED",
            ),
            CosmeticErr::IdsInvalid => (
                StatusCode::BAD_REQUEST,
                "invalid user id list",
                "COSMETIC_IDS_INVALID",
            ),
            CosmeticErr::RequestInvalid => (
                StatusCode::BAD_REQUEST,
                "invalid request body",
                "BAD_REQUEST",
            ),
            CosmeticErr::NotFound => (StatusCode::NOT_FOUND, "not found", "NOT_FOUND"),
        },
    };
    goresp::error_code(status, msg, code)
}

// ---------------------------------------------------------------- assets

/// decodeCosmeticObject: one JSON object of at most 512 bytes, nothing but
/// whitespace after it, every required key present and no other key than
/// the optional ones. Duplicate keys: the last wins (a Go map).
fn decode_object(
    raw: &[u8],
    required: &[&str],
    optional: &[&str],
) -> Option<BTreeMap<String, Value>> {
    if raw.is_empty() || raw.len() > ASSET_MAX_BYTES {
        return None;
    }
    let value = whole_value(raw)?;
    let Value::Object(members) = value else {
        return None;
    };
    let mut fields = BTreeMap::new();
    for (k, v) in members {
        fields.insert(k, v);
    }
    if required.iter().any(|k| !fields.contains_key(*k)) {
        return None;
    }
    if fields
        .keys()
        .any(|k| !required.contains(&k.as_str()) && !optional.contains(&k.as_str()))
    {
        return None;
    }
    Some(fields)
}

/// A Decode of the first value, then dec.Token() reaching io.EOF: one value
/// and only whitespace after it.
fn whole_value(raw: &[u8]) -> Option<Value> {
    let gojson::Scan::Complete(end) = gojson::scan_first(raw) else {
        return None;
    };
    if !raw[end..]
        .iter()
        .all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'))
    {
        return None;
    }
    gojson::first_value(raw).ok()
}

/// json.Unmarshal into *int: a whole JSON integer in range.
fn int_value(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Num(n) => gojson::go_int(n),
        _ => None,
    }
}

fn version_ok(v: Option<&Value>) -> bool {
    int_value(v) == Some(1)
}

fn angle(v: Option<&Value>) -> Option<i64> {
    int_value(v).filter(|a| (0..=359).contains(a))
}

fn string_value(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::Str(s) => Some(s.clone()),
        _ => None,
    }
}

fn enum_value(v: Option<&Value>, allowed: &[&str]) -> Option<String> {
    string_value(v).filter(|s| allowed.contains(&s.as_str()))
}

/// canonicalCosmeticHex: `^#[0-9a-fA-F]{6}$`, lower-cased.
fn canonical_hex(s: &str) -> Option<String> {
    let b = s.as_bytes();
    (b.len() == 7 && b[0] == b'#' && b[1..].iter().all(u8::is_ascii_hexdigit))
        .then(|| s.to_ascii_lowercase())
}

fn stops(v: Option<&Value>, min: usize, max: usize) -> Option<Vec<String>> {
    let list = match v? {
        Value::Null => Default::default(),
        Value::Array(items) => items.clone(),
        _ => return None,
    };
    if list.len() < min || list.len() > max {
        return None;
    }
    let mut out = Vec::with_capacity(list.len());
    for item in &list {
        let Value::Str(s) = item else {
            return None;
        };
        out.push(canonical_hex(s)?);
    }
    Some(out)
}

fn string_array(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| json_string(s)).collect();
    format!("[{}]", parts.join(","))
}

/// ValidateCosmeticAsset: the canonical re-serialization, or None
/// (ErrCosmeticAssetInvalid).
pub fn validate_asset(kind: &str, format: &str, raw: &[u8]) -> Option<String> {
    match (kind, format) {
        ("avatar_frame", "svg") => {
            let f = decode_object(raw, &["v", "frame"], &[])?;
            if !version_ok(f.get("v")) {
                return None;
            }
            let frame = enum_value(
                f.get("frame"),
                &["aurora", "ember", "frost", "sakura", "circuit", "laurel"],
            )?;
            Some(Obj::new().raw("v", "1").str("frame", &frame).finish())
        }
        ("nameplate", "css") => {
            let f = decode_object(raw, &["v", "stops", "angle", "pattern"], &[])?;
            if !version_ok(f.get("v")) {
                return None;
            }
            let s = stops(f.get("stops"), 2, 3)?;
            let a = angle(f.get("angle"))?;
            let pattern = enum_value(f.get("pattern"), &["none", "dots", "stripes", "grain"])?;
            Some(
                Obj::new()
                    .raw("v", "1")
                    .raw("stops", &string_array(&s))
                    .raw("angle", &a.to_string())
                    .str("pattern", &pattern)
                    .finish(),
            )
        }
        ("name_style", "css") => {
            let f = decode_object(raw, &["v", "font", "stops", "angle"], &[])?;
            if !version_ok(f.get("v")) {
                return None;
            }
            let font = enum_value(f.get("font"), &["default", "bold", "mono"])?;
            let s = stops(f.get("stops"), 1, 2)?;
            let a = angle(f.get("angle"))?;
            if !name_style_readable(&s) {
                return None;
            }
            Some(
                Obj::new()
                    .raw("v", "1")
                    .str("font", &font)
                    .raw("stops", &string_array(&s))
                    .raw("angle", &a.to_string())
                    .finish(),
            )
        }
        ("profile_theme", "css") => {
            let f = decode_object(raw, &["v", "accent", "gradient", "angle"], &[])?;
            if !version_ok(f.get("v")) {
                return None;
            }
            let accent = canonical_hex(&string_value(f.get("accent"))?)?;
            let g = stops(f.get("gradient"), 2, 2)?;
            let a = angle(f.get("angle"))?;
            Some(
                Obj::new()
                    .raw("v", "1")
                    .str("accent", &accent)
                    .raw("gradient", &string_array(&g))
                    .raw("angle", &a.to_string())
                    .finish(),
            )
        }
        ("profile_effect", "css") => {
            let f = decode_object(raw, &["v", "effect", "color"], &[])?;
            if !version_ok(f.get("v")) {
                return None;
            }
            let effect = enum_value(
                f.get("effect"),
                &["sparkle", "snow", "glow", "petals", "confetti", "stars"],
            )?;
            let color = canonical_hex(&string_value(f.get("color"))?)?;
            Some(
                Obj::new()
                    .raw("v", "1")
                    .str("effect", &effect)
                    .str("color", &color)
                    .finish(),
            )
        }
        _ => None,
    }
}

/// ValidateStoredCosmeticAsset: a snapshot as stored, raster frames
/// included.
pub fn validate_stored_asset(kind: &str, format: &str, raw: &[u8]) -> Option<String> {
    if format != "raster" {
        return validate_asset(kind, format, raw);
    }
    if kind != "avatar_frame" {
        return None;
    }
    let f = decode_object(raw, &["v", "url"], &["animated_url"])?;
    if !version_ok(f.get("v")) {
        return None;
    }
    let url = string_value(f.get("url"))?;
    let mut animated = String::new();
    if f.contains_key("animated_url") {
        animated = string_value(f.get("animated_url"))?;
        if animated.is_empty() {
            return None;
        }
    }
    raster_frame_asset(&url, &animated)
}

/// BuildRasterFrameAsset.
pub fn raster_frame_asset(url: &str, animated: &str) -> Option<String> {
    if !RASTER_URL.is_match(url) {
        return None;
    }
    if !animated.is_empty() && !RASTER_ANIMATED_URL.is_match(animated) {
        return None;
    }
    let mut o = Obj::new().raw("v", "1").str("url", url);
    if !animated.is_empty() {
        o = o.str("animated_url", animated);
    }
    Some(o.finish())
}

fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    canonical_hex(s)?;
    let v = u32::from_str_radix(&s[1..], 16).ok()?;
    Some(((v >> 16) as u8, (v >> 8) as u8, v as u8))
}

fn channel_linear(c: u8) -> f64 {
    let x = f64::from(c) / 255.0;
    if x <= 0.04045 {
        x / 12.92
    } else {
        ((x + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    0.2126 * channel_linear(r) + 0.7152 * channel_linear(g) + 0.0722 * channel_linear(b)
}

fn contrast(la: f64, lb: f64) -> f64 {
    let (hi, lo) = (la.max(lb), la.min(lb));
    (hi + 0.05) / (lo + 0.05)
}

/// uint8(math.Round(a + (b-a)*t)).
fn lerp(a: u8, b: u8, t: f64) -> u8 {
    (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round() as u8
}

/// NameStyleReadable: every stop, and 9 samples of a two-stop gradient,
/// at least 4.5:1 against #3b4252.
pub fn name_style_readable(s: &[String]) -> bool {
    let reference = relative_luminance(parse_hex(CONTRAST_REFERENCE).unwrap_or((0, 0, 0)));
    match s.len() {
        1 => parse_hex(&s[0])
            .is_some_and(|c| contrast(relative_luminance(c), reference) >= CONTRAST_MIN),
        2 => {
            let (Some(a), Some(b)) = (parse_hex(&s[0]), parse_hex(&s[1])) else {
                return false;
            };
            (0..=8).all(|k| {
                let t = f64::from(k) / 8.0;
                let c = (lerp(a.0, b.0, t), lerp(a.1, b.1, t), lerp(a.2, b.2, t));
                contrast(relative_luminance(c), reference) >= CONTRAST_MIN
            })
        }
        _ => false,
    }
}

// ---------------------------------------------------------------- storage

/// models.CosmeticItem as scanned.
struct Item {
    id: String,
    server_id: Option<String>,
    kind: String,
    format: String,
    name: String,
    description: Option<String>,
    asset_json: Option<String>,
    file_url: Option<String>,
    animated_url: Option<String>,
    animated: bool,
    availability: String,
    created_micros: i64,
}

impl Item {
    /// CosmeticItem.CanonicalAsset.
    fn canonical_asset(&self) -> Option<String> {
        if self.format == "raster" {
            if self.kind != "avatar_frame" {
                return None;
            }
            let url = self.file_url.as_ref()?;
            return raster_frame_asset(url, self.animated_url.as_deref().unwrap_or(""));
        }
        validate_asset(
            &self.kind,
            &self.format,
            self.asset_json.as_ref()?.as_bytes(),
        )
    }

    fn to_json(&self, asset: &str) -> String {
        Obj::new()
            .str("id", &self.id)
            .opt_str("server_id", self.server_id.as_deref())
            .str("type", &self.kind)
            .str("format", &self.format)
            .str("name", &self.name)
            .opt_str("description", self.description.as_deref())
            .raw("asset", asset)
            .bool("animated", self.animated)
            .str("availability", &self.availability)
            .str("created_at", &rfc3339_nano(self.created_micros))
            .finish()
    }
}

/// scanCosmeticItem's columns, each with `p` in front.
fn item_columns(p: &str) -> String {
    format!(
        "{p}id, {p}server_id, {p}type, {p}format, {p}name, {p}description, {p}asset_json, \
         {p}file_url, {p}animated_url, {p}animated, {p}availability, {p}created_by, {p}sort_order, \
         (EXTRACT(EPOCH FROM {p}created_at) * 1000000)::bigint"
    )
}

fn scan_item(row: &sqlx::postgres::PgRow) -> Result<Item, sqlx::Error> {
    Ok(Item {
        id: row.try_get(0)?,
        server_id: row.try_get(1)?,
        kind: row.try_get(2)?,
        format: row.try_get(3)?,
        name: row.try_get(4)?,
        description: row.try_get(5)?,
        asset_json: row.try_get(6)?,
        file_url: row.try_get(7)?,
        animated_url: row.try_get(8)?,
        animated: row.try_get::<i64, _>(9)? != 0,
        availability: row.try_get(10)?,
        created_micros: row.try_get(13)?,
    })
}

/// models.CosmeticEquippedRow (the fields the slots need).
struct Equipped {
    user_id: String,
    scope: String,
    kind: String,
    item_id: String,
    format: String,
    animated: bool,
    snapshot: String,
    item_server: Option<String>,
}

const EQUIPPED_COLUMNS: &str = "ue.user_id, ue.scope_server_id, ue.type, ue.item_id, ue.format, ue.animated, \
     ue.asset_snapshot, ue.equipped_at, ci.server_id";

fn scan_equipped(row: &sqlx::postgres::PgRow) -> Result<Equipped, sqlx::Error> {
    Ok(Equipped {
        user_id: row.try_get(0)?,
        scope: row.try_get(1)?,
        kind: row.try_get(2)?,
        item_id: row.try_get(3)?,
        format: row.try_get(4)?,
        animated: row.try_get::<i64, _>(5)? != 0,
        snapshot: row.try_get(6)?,
        item_server: row.try_get(8)?,
    })
}

/// CosmeticSlots: a Go map, so its keys come out sorted.
type Slots = BTreeMap<String, String>;

fn slots_json(slots: &Slots) -> String {
    let mut o = Obj::new();
    for (k, v) in slots {
        o = o.raw(k, v);
    }
    o.finish()
}

/// CosmeticScopeSlots.
fn scope_slots(rows: &[Equipped], scope: &str) -> Slots {
    let mut out = Slots::new();
    for r in rows {
        if r.scope != scope {
            continue;
        }
        if let Some(item_server) = &r.item_server
            && (scope.is_empty() || item_server != scope)
        {
            continue;
        }
        let Some(asset) = validate_stored_asset(&r.kind, &r.format, r.snapshot.as_bytes()) else {
            continue;
        };
        let slot = Obj::new()
            .str("item_id", &r.item_id)
            .str("format", &r.format)
            .bool("animated", r.animated)
            .raw("asset", &asset)
            .finish();
        out.insert(r.kind.clone(), slot);
    }
    out
}

/// ResolveCosmeticSlots.
fn resolve_slots(rows: &[Equipped], server: &str) -> Slots {
    let mut out = scope_slots(rows, "");
    if !server.is_empty() {
        out.extend(scope_slots(rows, server));
    }
    out
}

/// resolveByUser, keyed by user (sorted, as Go marshals the map).
fn resolve_by_user(rows: Vec<Equipped>, server: &str) -> String {
    let mut by_user: BTreeMap<String, Vec<Equipped>> = BTreeMap::new();
    for r in rows {
        by_user.entry(r.user_id.clone()).or_default().push(r);
    }
    let mut o = Obj::new();
    for (user, rows) in &by_user {
        let slots = resolve_slots(rows, server);
        if !slots.is_empty() {
            o = o.raw(user, &slots_json(&slots));
        }
    }
    o.finish()
}

fn db(context: &'static str) -> impl Fn(sqlx::Error) -> GoError {
    move |e| internal(context, e)
}

impl Media {
    async fn require_member(
        &self,
        conn: &mut PgConnection,
        server: &str,
        user: &str,
    ) -> Result<(), Failure> {
        let ok = is_member(conn, server, user)
            .await
            .map_err(db("check server membership"))?;
        if ok {
            Ok(())
        } else {
            Err(CosmeticErr::NotFound.into())
        }
    }

    /// cosmeticService.GetMine.
    pub async fn cosmetics_mine(&self, user: &str) -> MediaResult<String> {
        let mut conn = self.pool.acquire().await.map_err(db("conn"))?;
        let builtin = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM cosmetic_items WHERE server_id IS NULL \
             ORDER BY CASE type WHEN 'avatar_frame' THEN 0 WHEN 'nameplate' THEN 1 WHEN 'name_style' THEN 2 \
             WHEN 'profile_theme' THEN 3 ELSE 4 END, sort_order, id",
            item_columns("")
        )))
        .fetch_all(&mut *conn)
        .await
        .map_err(db("list builtin cosmetics: failed to list cosmetic items"))?;
        let server_items = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM cosmetic_items ci WHERE ci.server_id IS NOT NULL \
             AND EXISTS (SELECT 1 FROM server_members sm WHERE sm.server_id = ci.server_id AND sm.user_id = $1) \
             AND (ci.availability = 'free' \
                  OR EXISTS (SELECT 1 FROM user_cosmetics uc WHERE uc.item_id = ci.id AND uc.user_id = $2)) \
             ORDER BY ci.server_id, ci.sort_order, ci.created_at, ci.id",
            item_columns("ci.")
        )))
        .bind(user)
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(db("list server cosmetics: failed to list cosmetic items"))?;
        let mut items = Vec::new();
        for row in builtin.iter().chain(server_items.iter()) {
            let item = scan_item(row).map_err(db("failed to scan cosmetic item"))?;
            match item.canonical_asset() {
                Some(asset) => items.push(item.to_json(&asset)),
                None => {
                    crate::logx::Rec::warn("service.cosmetic", "skipping invalid cosmetic item")
                        .str("item_id", &item.id)
                        .log();
                }
            }
        }
        let grant_rows = sqlx::query(concat!(
            "SELECT uc.item_id, uc.server_id, uc.reason, ",
            epoch_micros!("uc.granted_at"),
            ", u.id, u.username, u.display_name FROM user_cosmetics uc \
             LEFT JOIN users u ON u.id = uc.granted_by WHERE uc.user_id = $1 \
             ORDER BY uc.granted_at, uc.item_id"
        ))
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(db("list cosmetic grants: failed to list cosmetic grants"))?;
        let mut grants = Vec::new();
        for r in &grant_rows {
            let scan = || -> Result<String, sqlx::Error> {
                let item: String = r.try_get(0)?;
                let server: Option<String> = r.try_get(1)?;
                let reason: Option<String> = r.try_get(2)?;
                let granted: i64 = r.try_get(3)?;
                let (Some(server), Some(reason)) = (server, reason) else {
                    return Err(sqlx::Error::Decode("NULL into string".into()));
                };
                let by_id: Option<String> = r.try_get(4)?;
                let by = match by_id {
                    Some(id) => Obj::new()
                        .str("id", &id)
                        .str(
                            "username",
                            &r.try_get::<Option<String>, _>(5)?.unwrap_or_default(),
                        )
                        .opt_str(
                            "display_name",
                            r.try_get::<Option<String>, _>(6)?.as_deref(),
                        )
                        .finish(),
                    None => "null".to_string(),
                };
                Ok(Obj::new()
                    .str("item_id", &item)
                    .str("server_id", &server)
                    .raw("granted_by", &by)
                    .str("reason", &reason)
                    .str("granted_at", &rfc3339_nano(granted))
                    .finish())
            };
            grants.push(scan().map_err(db("list cosmetic grants: failed to scan cosmetic grant"))?);
        }
        let rows = list_equipped(&mut conn, user).await?;
        let global = scope_slots(&rows, "");
        let mut servers: BTreeMap<String, Slots> = BTreeMap::new();
        for r in &rows {
            if r.scope.is_empty() || servers.contains_key(&r.scope) {
                continue;
            }
            let slots = scope_slots(&rows, &r.scope);
            if !slots.is_empty() {
                servers.insert(r.scope.clone(), slots);
            }
        }
        let plain: Vec<String> = sqlx::query_scalar(
            "SELECT server_id FROM user_cosmetic_plain_servers WHERE user_id = $1 ORDER BY server_id",
        )
        .bind(user)
        .fetch_all(&mut *conn)
        .await
        .map_err(db("list plain servers: failed to list plain servers"))?;
        let mut servers_obj = Obj::new();
        for (id, slots) in &servers {
            servers_obj = servers_obj.raw(id, &slots_json(slots));
        }
        let equipped = Obj::new()
            .raw("global", &slots_json(&global))
            .raw("servers", &servers_obj.finish())
            .finish();
        Ok(Obj::new()
            .raw("items", &format!("[{}]", items.join(",")))
            .raw("grants", &format!("[{}]", grants.join(",")))
            .raw("equipped", &equipped)
            .raw("plain_server_ids", &string_array(&plain))
            .finish())
    }

    /// cosmeticService.Equip.
    pub async fn cosmetics_equip(&self, user: &str, req: &EquipRequest) -> Result<String, Failure> {
        req.validate()?;
        let mut conn = self.pool.acquire().await.map_err(db("conn"))?;
        let scope = if req.scope == "global" {
            String::new()
        } else {
            self.require_member(&mut conn, &req.scope, user).await?;
            req.scope.clone()
        };
        let mut set: Vec<(&str, EquipRow)> = Vec::new();
        let mut unset: Vec<&str> = Vec::new();
        for kind in TYPES {
            let Some(id) = req.slots.get(kind) else {
                continue;
            };
            match id {
                None => unset.push(kind),
                Some(id) => {
                    let row = self.equip_row(&mut conn, user, &scope, kind, id).await?;
                    set.push((kind, row));
                }
            }
        }
        let changed = apply_equip(&mut conn, user, &scope, &set, &unset)
            .await
            .map_err(db("apply equip"))?;
        // The broadcast reads under a limit of its own, on connections of its
        // own: a statement it gives up on holds nobody else up.
        drop(conn);
        if changed {
            broadcast_equip(&self.pool, user, &scope).await;
        }
        Ok(self.cosmetics_mine(user).await?)
    }

    async fn equip_row(
        &self,
        conn: &mut PgConnection,
        user: &str,
        scope: &str,
        kind: &str,
        id: &str,
    ) -> Result<EquipRow, Failure> {
        let row = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM cosmetic_items WHERE id = $1",
            item_columns("")
        )))
        .bind(id)
        .fetch_optional(&mut *conn)
        .await
        .map_err(db("get cosmetic item: failed to get cosmetic item"))?;
        let Some(row) = row else {
            return Err(CosmeticErr::NotFound.into());
        };
        let item = scan_item(&row).map_err(db("get cosmetic item: failed to get cosmetic item"))?;
        if item.kind != kind {
            return Err(CosmeticErr::SlotMismatch.into());
        }
        if let Some(server) = &item.server_id
            && server != scope
        {
            return Err(CosmeticErr::ScopeMismatch.into());
        }
        // everyoneEntitlements.CanWear.
        if let Some(server) = &item.server_id {
            let member = is_member(conn, server, user).await.map_err(db(
                "check cosmetic entitlement: check cosmetic server membership",
            ))?;
            let ok = member
                && (item.availability == "free"
                    || {
                        let n: bool = sqlx::query_scalar(
                        "SELECT EXISTS(SELECT 1 FROM user_cosmetics WHERE user_id = $1 AND item_id = $2)",
                    )
                    .bind(user)
                    .bind(&item.id)
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(db("check cosmetic entitlement: check cosmetic grant: failed to check cosmetic grant"))?;
                        n
                    });
            if !ok {
                return Err(CosmeticErr::NotOwned.into());
            }
        }
        let Some(asset) = item.canonical_asset() else {
            return Err(internal(
                "",
                format!("stored cosmetic item {} has an invalid asset", item.id),
            )
            .into());
        };
        Ok(EquipRow {
            item_id: item.id,
            format: item.format,
            animated: item.animated,
            snapshot: asset,
        })
    }

    /// cosmeticService.SetPlainServer.
    pub async fn cosmetics_set_plain(
        &self,
        user: &str,
        server: &str,
        plain: bool,
    ) -> Result<(), Failure> {
        if !ID_PATTERN.is_match(server) {
            return Err(CosmeticErr::NotFound.into());
        }
        let mut conn = self.pool.acquire().await.map_err(db("conn"))?;
        self.require_member(&mut conn, server, user).await?;
        let done = if plain {
            sqlx::query(
                "INSERT INTO user_cosmetic_plain_servers (user_id, server_id, created_at) \
                 VALUES ($1, $2, $3::timestamptz) ON CONFLICT(user_id, server_id) DO NOTHING",
            )
            .bind(user)
            .bind(server)
            .bind(now_text())
            .execute(&mut *conn)
            .await
        } else {
            sqlx::query(
                "DELETE FROM user_cosmetic_plain_servers WHERE user_id = $1 AND server_id = $2",
            )
            .bind(user)
            .bind(server)
            .execute(&mut *conn)
            .await
        }
        .map_err(db("set plain server: failed to set plain server"))?;
        drop(conn);
        if done.rows_affected() > 0 {
            broadcast_server(&self.pool, crate::db::broadcast_deadline(), user, server).await;
        }
        Ok(())
    }

    /// cosmeticService.LookupGlobal over the split `ids` query.
    pub async fn cosmetics_lookup(&self, ids: &[&str]) -> Result<String, Failure> {
        let mut unique: Vec<&str> = Vec::new();
        for id in ids {
            if !ID_PATTERN.is_match(id) {
                return Err(CosmeticErr::IdsInvalid.into());
            }
            if !unique.contains(id) {
                unique.push(id);
            }
        }
        if unique.is_empty() || unique.len() > LOOKUP_MAX_IDS {
            return Err(CosmeticErr::IdsInvalid.into());
        }
        let placeholders: Vec<String> = (1..=unique.len()).map(|i| format!("${i}")).collect();
        let sql = format!(
            "SELECT {EQUIPPED_COLUMNS} FROM user_equipped ue JOIN cosmetic_items ci ON ci.id = ue.item_id \
             WHERE ue.scope_server_id = '' AND ci.server_id IS NULL AND ue.user_id IN ({}) \
             ORDER BY ue.user_id, ue.type",
            placeholders.join(",")
        );
        let mut q = sqlx::query(sqlx::AssertSqlSafe(sql));
        for id in &unique {
            q = q.bind(*id);
        }
        let rows = q.fetch_all(&self.pool).await.map_err(db(
            "lookup global cosmetics: failed to list equipped cosmetics",
        ))?;
        let rows = rows
            .iter()
            .map(scan_equipped)
            .collect::<Result<Vec<_>, _>>()
            .map_err(db(
                "lookup global cosmetics: failed to scan equipped cosmetic",
            ))?;
        Ok(Obj::new().raw("users", &resolve_by_user(rows, "")).finish())
    }

    /// cosmeticService.ServerCosmetics.
    pub async fn cosmetics_server(&self, server: &str) -> MediaResult<String> {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {EQUIPPED_COLUMNS} FROM user_equipped ue \
             JOIN server_members sm ON sm.user_id = ue.user_id AND sm.server_id = $1 \
             JOIN cosmetic_items ci ON ci.id = ue.item_id \
             WHERE ue.scope_server_id IN ('', $2) AND (ci.server_id IS NULL OR ci.server_id = $3) \
             AND NOT EXISTS (SELECT 1 FROM user_cosmetic_plain_servers p \
                             WHERE p.user_id = ue.user_id AND p.server_id = $4) \
             ORDER BY ue.user_id, ue.scope_server_id, ue.type"
        )))
        .bind(server)
        .bind(server)
        .bind(server)
        .bind(server)
        .fetch_all(&self.pool)
        .await
        .map_err(db(
            "list server cosmetics: failed to list equipped cosmetics",
        ))?;
        let rows = rows
            .iter()
            .map(scan_equipped)
            .collect::<Result<Vec<_>, _>>()
            .map_err(db(
                "list server cosmetics: failed to scan equipped cosmetic",
            ))?;
        Ok(Obj::new()
            .str("server_id", server)
            .raw("users", &resolve_by_user(rows, server))
            .finish())
    }
}

/// models.CosmeticsUpdateEvent.
fn update_event(user: &str, server: Option<&str>, slots: &Slots, plain: bool) -> String {
    let mut o = Obj::new().str("user_id", user);
    o = match server {
        Some(s) => o.str("server_id", s),
        None => o.raw("server_id", "null"),
    };
    o.raw("slots", &slots_json(slots))
        .bool("plain", plain)
        .finish()
}

/// cosmeticService.broadcastEquip: a server scope goes to that server; a
/// global change to the user, then to each of their servers. One
/// BroadcastContext for all of it.
async fn broadcast_equip(pool: &PgPool, user: &str, scope: &str) {
    let deadline = crate::db::broadcast_deadline();
    if !scope.is_empty() {
        broadcast_server(pool, deadline, user, scope).await;
        return;
    }
    let read = async {
        let mut conn = pool.acquire().await.map_err(db("conn"))?;
        list_equipped(&mut conn, user).await
    };
    let late = GoError::bare(crate::goresp::Sentinel::Internal);
    let rows = match crate::db::by(deadline, late, read).await {
        Ok(rows) => rows,
        Err(e) => {
            crate::logx::Rec::warn(
                "service.cosmetic",
                "cosmetics broadcast: list equipped failed",
            )
            .str("user_id", user)
            .err("err", &e.message())
            .log();
            return;
        }
    };
    crate::hub::publish::to_user(
        user,
        crate::hub::Frame {
            op: "user_cosmetics_update",
            data: &update_event(user, None, &scope_slots(&rows, ""), false),
            ..crate::hub::Frame::default()
        },
    );
    let read = sqlx::query_scalar(
        "SELECT s.id FROM servers s INNER JOIN server_members sm ON s.id = sm.server_id \
         WHERE sm.user_id = $1 ORDER BY sm.position ASC, sm.joined_at ASC",
    )
    .bind(user)
    .fetch_all(pool);
    let servers: Vec<String> = match crate::db::by(deadline, sqlx::Error::PoolTimedOut, read).await
    {
        Ok(servers) => servers,
        Err(e) => {
            crate::logx::Rec::warn(
                "service.cosmetic",
                "cosmetics broadcast: list servers failed",
            )
            .str("user_id", user)
            .err("err", &crate::logx::db_err_text(&e))
            .log();
            return;
        }
    };
    for server in servers {
        broadcast_server(pool, deadline, user, &server).await;
    }
}

/// cosmeticService.broadcastServer: the user's slots resolved for the
/// server (none when plain there), to the server.
async fn broadcast_server(pool: &PgPool, deadline: tokio::time::Instant, user: &str, server: &str) {
    let read = async {
        let plain: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM user_cosmetic_plain_servers WHERE user_id = $1 AND server_id = $2)",
        )
        .bind(user)
        .bind(server)
        .fetch_one(pool)
        .await?;
        if plain {
            return Ok((Slots::new(), true));
        }
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {EQUIPPED_COLUMNS} FROM user_equipped ue JOIN cosmetic_items ci ON ci.id = ue.item_id \
             WHERE ue.user_id = $1 AND ue.scope_server_id IN ('', $2) \
               AND (ci.server_id IS NULL OR ci.server_id = $3) \
             ORDER BY ue.scope_server_id, ue.type"
        )))
        .bind(user)
        .bind(server)
        .bind(server)
        .fetch_all(pool)
        .await?;
        let rows = rows
            .iter()
            .map(scan_equipped)
            .collect::<Result<Vec<_>, _>>()?;
        Ok((resolve_slots(&rows, server), false))
    };
    let (slots, plain) = match crate::db::by(deadline, sqlx::Error::PoolTimedOut, read).await {
        Ok(v) => v,
        Err(e) => {
            crate::logx::Rec::warn(
                "service.cosmetic",
                "cosmetics broadcast: resolve slots failed",
            )
            .str("user_id", user)
            .str("server_id", server)
            .err("err", &crate::logx::db_err_text(&e))
            .log();
            return;
        }
    };
    crate::hub::publish::to_server(
        server,
        crate::hub::Frame {
            op: "user_cosmetics_update",
            data: &update_event(user, Some(server), &slots, plain),
            ..crate::hub::Frame::default()
        },
    );
}

async fn list_equipped(conn: &mut PgConnection, user: &str) -> MediaResult<Vec<Equipped>> {
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {EQUIPPED_COLUMNS} FROM user_equipped ue JOIN cosmetic_items ci ON ci.id = ue.item_id \
         WHERE ue.user_id = $1 ORDER BY ue.scope_server_id, ue.type"
    )))
    .bind(user)
    .fetch_all(&mut *conn)
    .await
    .map_err(db("list equipped cosmetics: failed to list equipped cosmetics"))?;
    rows.iter()
        .map(scan_equipped)
        .collect::<Result<Vec<_>, _>>()
        .map_err(db(
            "list equipped cosmetics: failed to scan equipped cosmetic",
        ))
}

/// time.Now().UTC().Format("2006-01-02 15:04:05").
pub(super) fn now_text() -> String {
    let secs = (crate::gotime::now_nanos() / 1_000_000_000) as i64;
    let full = rfc3339_nano(secs * 1_000_000);
    // "YYYY-MM-DDTHH:MM:SSZ" for a whole second.
    full.trim_end_matches('Z').replacen('T', " ", 1)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EquipRow {
    item_id: String,
    format: String,
    animated: bool,
    snapshot: String,
}

/// applyEquipStmts inside database.WithTx.
async fn apply_equip(
    conn: &mut PgConnection,
    user: &str,
    scope: &str,
    set: &[(&str, EquipRow)],
    unset: &[&str],
) -> Result<bool, sqlx::Error> {
    use crate::db::wrap;
    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    let rows = sqlx::query(
        "SELECT type, item_id, format, animated, asset_snapshot FROM user_equipped \
         WHERE user_id = $1 AND scope_server_id = $2",
    )
    .bind(user)
    .bind(scope)
    .fetch_all(&mut *tx)
    .await
    .map_err(wrap("failed to read equipped cosmetics"))?;
    let mut current: BTreeMap<String, EquipRow> = BTreeMap::new();
    for r in &rows {
        current.insert(
            r.try_get(0)?,
            EquipRow {
                item_id: r.try_get(1)?,
                format: r.try_get(2)?,
                animated: r.try_get::<i64, _>(3)? != 0,
                snapshot: r.try_get(4)?,
            },
        );
    }
    let mut changed = false;
    let now = now_text();
    for (kind, want) in set {
        if current.get(*kind) == Some(want) {
            continue;
        }
        sqlx::query(
            "INSERT INTO user_equipped (user_id, scope_server_id, type, item_id, format, animated, asset_snapshot, equipped_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::timestamptz) \
             ON CONFLICT(user_id, scope_server_id, type) DO UPDATE SET \
               item_id = excluded.item_id, format = excluded.format, animated = excluded.animated, \
               asset_snapshot = excluded.asset_snapshot, equipped_at = excluded.equipped_at",
        )
        .bind(user)
        .bind(scope)
        .bind(*kind)
        .bind(&want.item_id)
        .bind(&want.format)
        .bind(i64::from(want.animated))
        .bind(&want.snapshot)
        .bind(&now)
        .execute(&mut *tx)
        .await
        .map_err(wrap("failed to equip cosmetic"))?;
        changed = true;
    }
    for kind in unset {
        if !current.contains_key(*kind) {
            continue;
        }
        sqlx::query(
            "DELETE FROM user_equipped WHERE user_id = $1 AND scope_server_id = $2 AND type = $3",
        )
        .bind(user)
        .bind(scope)
        .bind(*kind)
        .execute(&mut *tx)
        .await
        .map_err(wrap("failed to unequip cosmetic"))?;
        changed = true;
    }
    tx.commit().await?;
    Ok(changed)
}

// ---------------------------------------------------------------- requests

/// models.EquipRequest.
#[derive(Debug, Default)]
pub struct EquipRequest {
    pub scope: String,
    pub slots: BTreeMap<String, Option<String>>,
}

impl EquipRequest {
    /// EquipRequest.Validate.
    fn validate(&self) -> Result<(), CosmeticErr> {
        if self.scope != "global" && !ID_PATTERN.is_match(&self.scope) {
            return Err(CosmeticErr::SlotsInvalid);
        }
        if self.slots.is_empty() || self.slots.len() > TYPES.len() {
            return Err(CosmeticErr::SlotsInvalid);
        }
        for (key, id) in &self.slots {
            if !TYPES.contains(&key.as_str()) {
                return Err(CosmeticErr::SlotsInvalid);
            }
            if let Some(id) = id
                && !ID_PATTERN.is_match(id)
            {
                return Err(CosmeticErr::SlotsInvalid);
            }
        }
        Ok(())
    }
}

/// decodeCosmeticBody's top level: the whole body one value (an object or
/// null) and nothing after it; None is ErrCosmeticRequestInvalid.
fn body_members(body: &[u8]) -> Option<Members> {
    match whole_value(body)? {
        Value::Null => Some(Members::default()),
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// The strict decode of an EquipRequest.
pub fn decode_equip(body: &[u8]) -> Option<EquipRequest> {
    let mut req = EquipRequest::default();
    for (key, value) in body_members(body)? {
        match gojson::field_index(&["scope", "slots"], &key)? {
            0 => match value {
                Value::Null => {}
                Value::Str(s) => req.scope = s,
                _ => return None,
            },
            _ => match value {
                Value::Null => {
                    req.slots.clear();
                }
                // A second "slots" fills the same map (Go reuses it).
                Value::Object(members) => {
                    for (k, v) in members {
                        match v {
                            Value::Null => req.slots.insert(k, None),
                            Value::Str(s) => req.slots.insert(k, Some(s)),
                            _ => return None,
                        };
                    }
                }
                _ => return None,
            },
        }
    }
    Some(req)
}

/// The strict decode of a SetPlainServerRequest: Some(plain) with plain
/// None for a missing or null field.
fn decode_plain(body: &[u8]) -> Option<Option<bool>> {
    let mut plain = None;
    for (key, value) in body_members(body)? {
        gojson::field_index(&["plain"], &key)?;
        match value {
            Value::Null => {}
            Value::Bool(b) => plain = Some(b),
            _ => return None,
        }
    }
    Some(plain)
}

// ---------------------------------------------------------------- handlers

fn too_many_uploads(seconds: u64) -> Response<Body> {
    crate::auth::handlers::with_retry_after(
        goresp::error_message(
            StatusCode::TOO_MANY_REQUESTS,
            &format!(
                "too many uploads, please wait {}",
                format_retry_message(seconds)
            ),
        ),
        seconds,
    )
}

/// uploadRateLimited with the equip limiter.
fn equip_limited(app: &App, user: &str) -> Option<Response<Body>> {
    let limiter = &app.media.cosmetic_limiter;
    if limiter.allow(user) {
        return None;
    }
    Some(too_many_uploads(limiter.cooldown_seconds(user)))
}

/// io.ReadAll(http.MaxBytesReader(w, r.Body, 4096)).
async fn read_cosmetic_body(ctx: &mut Ctx) -> Option<Vec<u8>> {
    let body = crate::auth::handlers::read_body(ctx, 4097).await;
    (body.len() <= 4096 && !crate::linger::body_failed(&ctx.request)).then_some(body)
}

fn no_user() -> Response<Body> {
    goresp::error_message(StatusCode::UNAUTHORIZED, "user not found in context")
}

/// GET /api/users/me/cosmetics.
pub fn get_mine(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_user();
        };
        match app.media.cosmetics_mine(&user).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

/// PUT /api/users/me/cosmetics/equipped.
pub fn equip(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_user();
        };
        if let Some(res) = equip_limited(&app, &user) {
            return res;
        }
        let req = match read_cosmetic_body(&mut ctx).await {
            Some(body) => decode_equip(&body),
            None => None,
        };
        let Some(req) = req else {
            return write_error(&CosmeticErr::RequestInvalid.into(), &ctx.request_id);
        };
        match app.media.cosmetics_equip(&user, &req).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(f) => write_error(&f, &ctx.request_id),
        }
    })
}

/// PUT /api/users/me/cosmetics/servers/{serverId}/plain.
pub fn set_plain_server(app: Arc<App>, mut ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let Some(user) = ctx.user.as_ref().map(|u| u.id.clone()) else {
            return no_user();
        };
        if let Some(res) = equip_limited(&app, &user) {
            return res;
        }
        let plain = match read_cosmetic_body(&mut ctx).await {
            Some(body) => decode_plain(&body),
            None => None,
        };
        let Some(Some(plain)) = plain else {
            return write_error(&CosmeticErr::RequestInvalid.into(), &ctx.request_id);
        };
        let server = ctx.path_value("serverId");
        match app.media.cosmetics_set_plain(&user, &server, plain).await {
            Ok(()) => super::no_content(),
            Err(f) => write_error(&f, &ctx.request_id),
        }
    })
}

/// GET /api/cosmetics/users?ids=.
pub fn lookup_global(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        if ctx.user.is_none() {
            return no_user();
        }
        let raw = super::query_raw(&ctx, "ids");
        if raw.is_empty() || raw.matches(',').count() >= LOOKUP_MAX_IDS * 4 {
            return write_error(&CosmeticErr::IdsInvalid.into(), &ctx.request_id);
        }
        let ids: Vec<&str> = raw.split(',').collect();
        match app.media.cosmetics_lookup(&ids).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(f) => write_error(&f, &ctx.request_id),
        }
    })
}

/// GET /api/servers/{serverId}/cosmetics.
pub fn server_cosmetics(app: Arc<App>, ctx: Ctx) -> HandlerFuture {
    Box::pin(async move {
        let server = ctx.server_id.clone();
        if server.is_empty() {
            return goresp::error_message(StatusCode::BAD_REQUEST, "server context required");
        }
        match app.media.cosmetics_server(&server).await {
            Ok(json) => goresp::success(StatusCode::OK, &json),
            Err(e) => goresp::error(&e, &ctx.request_id),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A broadcast has one BroadcastContext, whatever it reads.
    #[tokio::test]
    async fn a_broadcast_has_a_limit() {
        for scope in ["", "s"] {
            let ((), took) = crate::db::tests::unanswered(async |pool: PgPool| {
                broadcast_equip(&pool, "u", scope).await
            })
            .await;
            assert!(took.as_secs() <= 6, "{took:?}");
            tokio::time::resume();
        }
    }

    #[test]
    fn assets_canonicalize_like_go() {
        assert_eq!(
            validate_asset("avatar_frame", "svg", br#" {"frame":"ember","v":1} "#).as_deref(),
            Some(r#"{"v":1,"frame":"ember"}"#)
        );
        assert_eq!(
            validate_asset(
                "nameplate",
                "css",
                br##"{"v":1,"stops":["#2B1A4A","#6a2c70"],"angle":135,"pattern":"none"}"##
            )
            .as_deref(),
            Some(r##"{"v":1,"stops":["#2b1a4a","#6a2c70"],"angle":135,"pattern":"none"}"##)
        );
        // Unknown key, wrong case, float version, trailing value.
        assert!(
            validate_asset("avatar_frame", "svg", br#"{"v":1,"frame":"ember","x":1}"#).is_none()
        );
        assert!(validate_asset("avatar_frame", "svg", br#"{"V":1,"frame":"ember"}"#).is_none());
        assert!(validate_asset("avatar_frame", "svg", br#"{"v":1.0,"frame":"ember"}"#).is_none());
        assert!(validate_asset("avatar_frame", "svg", br#"{"v":1,"frame":"ember"} {}"#).is_none());
        // Duplicate key: the last wins.
        assert!(
            validate_asset("avatar_frame", "svg", br#"{"v":2,"v":1,"frame":"ember"}"#).is_some()
        );
        assert_eq!(
            validate_stored_asset(
                "avatar_frame",
                "raster",
                br#"{"v":1,"url":"/api/uploads/cosmetics/0123456789abcdef.png"}"#
            )
            .as_deref(),
            Some(r#"{"v":1,"url":"/api/uploads/cosmetics/0123456789abcdef.png"}"#)
        );
    }

    #[test]
    fn name_style_contrast() {
        assert!(name_style_readable(&["#ffffff".into()]));
        assert!(!name_style_readable(&["#3b4252".into()]));
        assert!(name_style_readable(&["#ffd166".into(), "#ffb703".into()]));
        assert!(!name_style_readable(&["#ffffff".into(), "#000000".into()]));
    }

    #[test]
    fn equip_body_decodes_strictly() {
        let r = decode_equip(br#"{"Scope":"global","slots":{"nameplate":null}}"#).unwrap();
        assert_eq!(r.scope, "global");
        assert_eq!(r.slots.get("nameplate"), Some(&None));
        assert!(decode_equip(br#"{"scope":"global","x":1}"#).is_none());
        assert!(decode_equip(br#"{"scope":"global"} x"#).is_none());
        assert!(decode_equip(br#"[]"#).is_none());
        assert_eq!(decode_plain(br#"{"plain":true}"#), Some(Some(true)));
        assert_eq!(decode_plain(br#"null"#), Some(None));
    }
}
