//! The profile: services/profile_privacy.go (CanView),
//! profile_showcase_service.go with its repository, and MemberService's
//! UpdateProfile / GetPublicProfile with profile_update_notifier.go.
//!
//! UpdateProfile's hub work (UpdateUserInfo, member_update to the user's
//! servers, profile_audience_invalidated to the current viewers) and the
//! friends' notification_create go out through `crate::hub`.

use super::showcase::{self, Showcase};
use super::{Users, UsersResult, bad_request, internal, prefs};
use crate::auth::repo::{random_hex, user_by_id, user_by_username};
use crate::auth::user::User;
use crate::auth::validate::contains_steering_chars;
use crate::gojson::{self, Value};
use crate::goresp::{GoError, Obj, Sentinel, Wrap};
use crate::gotime::{ZERO_TIME, rfc3339_nano};
use crate::hub::{Frame, publish};
use crate::notifications::push as notify;
use crate::social::repo as social;
use sqlx::{PgConnection, Row};

/// smallProfileAudienceServerMax.
const SMALL_SERVER_MAX: i64 = 200;

/// profile_audience_invalidated {"user_id"} to the viewers (BroadcastToUsers:
/// nothing for none).
pub(crate) fn audience_invalidated(viewers: &[String], user: &str) {
    if viewers.is_empty() {
        return;
    }
    publish::to_users(
        viewers,
        Frame {
            op: "profile_audience_invalidated",
            data: &Obj::new().str("user_id", user).finish(),
            ..Frame::default()
        },
    );
}

/// models.UpdateProfileRequest as the PATCH body decodes it: None is a nil
/// pointer (absent or null).
#[derive(Debug, Default, Clone)]
pub struct ProfilePatch {
    pub username: Option<String>,
    pub display_name: Option<String>,
    pub avatar_url: Option<String>,
    pub custom_status: Option<String>,
    pub language: Option<String>,
    pub dm_privacy: Option<String>,
    pub bio: Option<String>,
    pub pronouns: Option<String>,
    pub accent_color: Option<String>,
    // Set only by the avatar and banner uploads (json:"-" in Go).
    pub avatar_animated_url: Option<String>,
    pub banner_url: Option<String>,
    pub banner_animated_url: Option<String>,
    /// ClearBanner wins over banner_url.
    pub clear_banner: bool,
}

const PATCH_FIELDS: [&str; 9] = [
    "username",
    "display_name",
    "avatar_url",
    "custom_status",
    "language",
    "dm_privacy",
    "bio",
    "pronouns",
    "accent_color",
];

impl ProfilePatch {
    /// json.NewDecoder(r.Body).Decode(&req): the first value, a struct of
    /// *string fields. None where Go fails.
    pub fn decode(body: &[u8]) -> Option<ProfilePatch> {
        let gojson::Scan::Complete(end) = gojson::scan_first(body) else {
            return None;
        };
        let mut p = ProfilePatch::default();
        let members = match gojson::parse_document(&body[..end])? {
            Value::Null => return Some(p),
            Value::Object(m) => m,
            _ => return None,
        };
        let mut ok = true;
        for (key, value) in members {
            let index = PATCH_FIELDS.iter().position(|f| *f == key).or_else(|| {
                let folded = gojson::fold(&key);
                PATCH_FIELDS.iter().position(|f| gojson::fold(f) == folded)
            });
            let Some(index) = index else { continue };
            let slot = match index {
                0 => &mut p.username,
                1 => &mut p.display_name,
                2 => &mut p.avatar_url,
                3 => &mut p.custom_status,
                4 => &mut p.language,
                5 => &mut p.dm_privacy,
                6 => &mut p.bio,
                7 => &mut p.pronouns,
                _ => &mut p.accent_color,
            };
            match value {
                Value::Null => *slot = None,
                Value::Str(s) => *slot = Some(s),
                _ => ok = false,
            }
        }
        ok.then_some(p)
    }

    /// UpdateProfileRequest.Validate: normalizes in place; the error text.
    fn validate(&mut self) -> Result<(), String> {
        let runes = |s: &str| s.chars().count();
        let trim = |s: &str| s.trim_matches(char::is_whitespace).to_string();
        if let Some(u) = &mut self.username {
            *u = trim(u);
            if !(3..=32).contains(&runes(u)) {
                return Err("username must be between 3 and 32 characters".into());
            }
            if !u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err("username can only contain letters, numbers, and underscores".into());
            }
        }
        if let Some(d) = &self.display_name {
            if runes(d) > 32 {
                return Err("display name must be at most 32 characters".into());
            }
            if contains_steering_chars(d) {
                return Err(
                    "display name contains disallowed control or formatting characters".into(),
                );
            }
        }
        if let Some(c) = &self.custom_status {
            if runes(c) > 128 {
                return Err("custom status must be at most 128 characters".into());
            }
            if contains_steering_chars(c) {
                return Err(
                    "custom status contains disallowed control or formatting characters".into(),
                );
            }
        }
        if let Some(l) = &self.language
            && l != "en"
            && l != "tr"
        {
            return Err(format!("unsupported language: {l}"));
        }
        if let Some(d) = &self.dm_privacy
            && !["everyone", "message_request", "friends_only"].contains(&d.as_str())
        {
            return Err(format!("unsupported dm_privacy value: {d}"));
        }
        if let Some(b) = &mut self.bio {
            // NormalizeBio.
            let s = trim(&b.replace('\r', ""));
            if runes(&s) > 190 {
                return Err("bio must be at most 190 characters".into());
            }
            if contains_steering_chars(&s.replace(['\n', '\t'], "")) {
                return Err("bio contains disallowed control or formatting characters".into());
            }
            *b = s;
        }
        if let Some(p) = &mut self.pronouns {
            // NormalizePronouns.
            let s = trim(p);
            if runes(&s) > 40 {
                return Err("pronouns must be at most 40 characters".into());
            }
            if contains_steering_chars(&s) {
                return Err("pronouns contain disallowed control or formatting characters".into());
            }
            *p = s;
        }
        if let Some(a) = &mut self.accent_color {
            // NormalizeAccentColor: "" or ^#[0-9a-fA-F]{6}$, lower-cased.
            let valid = a.is_empty()
                || (a.len() == 7
                    && a.starts_with('#')
                    && a[1..].bytes().all(|c| c.is_ascii_hexdigit()));
            if !valid {
                return Err("accent_color must be a #rrggbb hex colour".into());
            }
            *a = a.to_ascii_lowercase();
        }
        Ok(())
    }

    /// hasShareableProfileChange (the media fields are always nil here).
    fn shareable(&self) -> bool {
        self.username.is_some()
            || self.display_name.is_some()
            || self.avatar_url.is_some()
            || self.banner_url.is_some()
            || self.banner_animated_url.is_some()
            || self.clear_banner
            || self.bio.is_some()
            || self.pronouns.is_some()
            || self.accent_color.is_some()
            || self.custom_status.is_some()
    }
}

/// applyClearableText: nil keeps, "" clears, anything else sets.
fn clearable(current: &mut Option<String>, requested: &Option<String>) {
    if let Some(r) = requested {
        *current = (!r.is_empty()).then(|| r.clone());
    }
}

fn time_json(micros: Option<i64>) -> String {
    micros.map(rfc3339_nano).unwrap_or_else(|| ZERO_TIME.into())
}

/// json.Marshal(models.ToMemberWithRoles(user, nil)).
fn member_json(u: &User) -> String {
    crate::servers::members::Member::from_user(u, Vec::new()).to_json()
}

/// json.Marshal(models.ToUserProfile(user)).
fn user_profile_json(u: &User) -> String {
    Obj::new()
        .str("id", &u.id)
        .str("username", &u.username)
        .opt_str("display_name", u.display_name.as_deref())
        .opt_str("avatar_url", u.avatar_url.as_deref())
        .opt_str("avatar_animated_url", u.avatar_animated_url.as_deref())
        .opt_str("banner_url", u.banner_url.as_deref())
        .opt_str("banner_animated_url", u.banner_animated_url.as_deref())
        .opt_str("bio", u.bio.as_deref())
        .opt_str("pronouns", u.pronouns.as_deref())
        .opt_str("accent_color", u.accent_color.as_deref())
        .opt_str("custom_status", u.custom_status.as_deref())
        .bool("is_bot", u.is_bot)
        .str("created_at", &time_json(u.created_at))
        .finish()
}

/// json.Unmarshal(data, &struct{Outer struct{Inner *bool}}) after
/// validPreferenceData: Err for an invalid document or a type error.
fn preference_flag(data: &[u8], outer: &str, inner: &str) -> Result<Option<bool>, ()> {
    let Some(Value::Object(members)) = gojson::parse_document(data) else {
        return Err(());
    };
    let (outer, inner) = (gojson::fold(outer), gojson::fold(inner));
    let (mut flag, mut ok) = (None, true);
    for (key, value) in members {
        if gojson::fold(&key) != outer {
            continue;
        }
        match value {
            Value::Null => {}
            Value::Object(fields) => {
                for (k, v) in fields {
                    if gojson::fold(&k) != inner {
                        continue;
                    }
                    match v {
                        Value::Null => flag = None,
                        Value::Bool(b) => flag = Some(b),
                        _ => ok = false,
                    }
                }
            }
            _ => ok = false,
        }
    }
    if ok { Ok(flag) } else { Err(()) }
}

/// The error Go's notifier reports for preferences `preference_flag`
/// refuses: validPreferenceData's message for a document that is not an
/// object, else encoding/json's first UnmarshalTypeError.
fn preference_flag_error(data: &[u8], outer: &str, inner: &str, who: &str) -> String {
    let kind = |v: &Value| match v {
        Value::Null => "null",
        Value::Bool(_) => "bool",
        Value::Str(_) => "string",
        Value::Num(_) => "number",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    let Some(Value::Object(members)) = gojson::parse_document(data) else {
        return format!("profile update notifier: invalid {who} preferences");
    };
    let (fo, fi) = (gojson::fold(outer), gojson::fold(inner));
    for (key, value) in members {
        if gojson::fold(&key) != fo {
            continue;
        }
        match value {
            Value::Null => {}
            Value::Object(fields) => {
                for (k, v) in fields {
                    if gojson::fold(&k) == fi && !matches!(v, Value::Null | Value::Bool(_)) {
                        return format!(
                            "json: cannot unmarshal {} into Go struct field .{outer}.{inner} of type bool",
                            kind(&v)
                        );
                    }
                }
            }
            v => {
                return format!(
                    "json: cannot unmarshal {} into Go struct field .{outer} of type struct",
                    kind(&v)
                );
            }
        }
    }
    String::new()
}

async fn is_member(db: &mut PgConnection, server: &str, user: &str) -> UsersResult<bool> {
    Ok(
        sqlx::query("SELECT 1 FROM server_members WHERE server_id = $1 AND user_id = $2 LIMIT 1")
            .bind(server)
            .bind(user)
            .fetch_optional(db)
            .await?
            .is_some(),
    )
}

impl Users {
    // ------------------------------------------------------------ audience

    /// profileAudiencePolicy.CanView.
    pub(crate) async fn can_view(
        db: &mut PgConnection,
        viewer: &str,
        target: &str,
    ) -> UsersResult<bool> {
        if viewer.is_empty() || target.is_empty() {
            return Err(internal(
                "profile audience: viewer and target IDs are required",
            ));
        }
        if viewer == target {
            return Ok(true);
        }
        if social::is_blocked(db, viewer, target).await? {
            return Ok(false);
        }
        let (data, _) = Self::read_preferences(db, target).await?;
        let audience = prefs::profile_audience(data.as_bytes())
            .ok_or_else(|| internal("profile audience: invalid target preferences"))?;
        if let Some(f) = social::by_pair(db, viewer, target).await?
            && f.status == "accepted"
        {
            return Ok(true);
        }
        if audience == "friends_only" {
            return Ok(false);
        }
        let viewer_servers = social::user_server_ids(db, viewer).await?;
        let target_servers = social::user_server_ids(db, target).await?;
        for server in viewer_servers.iter().filter(|s| target_servers.contains(s)) {
            if audience == "all_servers" {
                return Ok(true);
            }
            let count: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM server_members WHERE server_id = $1")
                    .bind(server)
                    .fetch_one(&mut *db)
                    .await
                    .wrap("failed to get member count")?;
            if count <= SMALL_SERVER_MAX {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// profileAudiencePolicy.ListProfileAudienceViewers: the sorted users
    /// any of `modes` admits (the target's current audience when empty),
    /// without the target and without anyone in a block with it.
    pub(crate) async fn audience_viewers(
        db: &mut PgConnection,
        target: &str,
        modes: &[&str],
    ) -> UsersResult<Vec<String>> {
        let current;
        let modes = if modes.is_empty() {
            let (data, _) = Self::read_preferences(db, target).await?;
            current = [prefs::profile_audience(data.as_bytes())
                .ok_or_else(|| internal("profile audience: invalid target preferences"))?];
            &current[..]
        } else {
            modes
        };
        let (mut all, mut small, mut friends) = (false, false, false);
        for mode in modes {
            match *mode {
                "all_servers" => (all, friends) = (true, true),
                "small_servers" => (small, friends) = (true, true),
                "friends_only" => friends = true,
                _ => return Err(internal("profile audience: unknown invalidation audience")),
            }
        }
        let mut eligible = std::collections::BTreeSet::new();
        if friends {
            for f in social::list_friends(db, target).await? {
                if f.status == "accepted" && f.user_id != target {
                    eligible.insert(f.user_id);
                }
            }
        }
        if all || small {
            for server in social::user_server_ids(db, target).await? {
                if !all {
                    let count: i64 = sqlx::query_scalar(
                        "SELECT COUNT(*) FROM server_members WHERE server_id = $1",
                    )
                    .bind(&server)
                    .fetch_one(&mut *db)
                    .await
                    .wrap("failed to get member count")?;
                    if count > SMALL_SERVER_MAX {
                        continue;
                    }
                }
                let members: Vec<String> =
                    sqlx::query_scalar("SELECT user_id FROM server_members WHERE server_id = $1")
                        .bind(&server)
                        .fetch_all(&mut *db)
                        .await
                        .wrap("failed to list member ids")?;
                eligible.extend(members.into_iter().filter(|m| m != target));
            }
        }
        if eligible.is_empty() {
            return Ok(Vec::new());
        }
        let candidates: Vec<String> = eligible.into_iter().collect();
        let mut blocked = std::collections::HashSet::new();
        for batch in candidates.chunks(300) {
            let rows = sqlx::query(
                "SELECT user_id, friend_id FROM friendships WHERE status = 'blocked' AND \
                 ((user_id = $1 AND friend_id = ANY($2)) OR (friend_id = $1 AND user_id = ANY($2)))",
            )
            .bind(target)
            .bind(batch)
            .fetch_all(&mut *db)
            .await
            .wrap("list profile audience blocks")?;
            for row in rows {
                let (blocker, blocked_id): (String, String) = (row.try_get(0)?, row.try_get(1)?);
                blocked.insert(if blocker == target {
                    blocked_id
                } else {
                    blocker
                });
            }
        }
        Ok(candidates
            .into_iter()
            .filter(|c| !blocked.contains(c))
            .collect())
    }

    // ------------------------------------------------------------ showcase

    /// sqliteProfileShowcaseRepo.Get.
    async fn showcase_read(
        db: &mut PgConnection,
        user: &str,
        scope: &str,
    ) -> UsersResult<Showcase> {
        let row = sqlx::query(
            "SELECT document, version, CAST(updated_at AS TEXT) FROM profile_showcases \
             WHERE user_id = $1 AND scope_server_id = $2",
        )
        .bind(user)
        .bind(scope)
        .fetch_optional(&mut *db)
        .await?;
        let Some(row) = row else {
            let mut empty = Showcase {
                scope_server_id: scope.into(),
                ..Default::default()
            };
            showcase::normalize(&mut empty);
            return Ok(empty);
        };
        let raw: String = row.try_get(0)?;
        let mut out = showcase::unmarshal(raw.as_bytes())
            .ok_or_else(|| internal("invalid profile showcase document"))?;
        showcase::normalize(&mut out);
        out.scope_server_id = scope.into();
        out.version = row.try_get(1)?;
        out.updated_at = row.try_get(2)?;
        Ok(out)
    }

    /// authorizeScope: a scoped document needs membership of that server.
    async fn authorize_scope(db: &mut PgConnection, user: &str, scope: &str) -> UsersResult<()> {
        if !scope.is_empty() && !is_member(db, scope, user).await? {
            return Err(GoError::bare(Sentinel::Forbidden));
        }
        Ok(())
    }

    pub async fn showcase_get(&self, user: &str, scope: &str) -> UsersResult<String> {
        let mut conn = self.conn().await?;
        Self::authorize_scope(&mut conn, user, scope).await?;
        Ok(showcase::marshal(
            &Self::showcase_read(&mut conn, user, scope).await?,
        ))
    }

    /// profileShowcaseService.GetPublic: hidden and unshared profiles are 404.
    pub async fn showcase_public(
        &self,
        viewer: &str,
        target: &str,
        scope: &str,
    ) -> UsersResult<String> {
        let mut conn = self.conn().await?;
        if !Self::can_view(&mut conn, viewer, target).await? {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        if !scope.is_empty()
            && !(is_member(&mut conn, scope, viewer).await?
                && is_member(&mut conn, scope, target).await?)
        {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let mut out = Self::showcase_read(&mut conn, target, scope).await?;
        if let Some(links) = &mut out.links {
            links.retain(|l| l.visible);
        }
        Ok(showcase::marshal(&out))
    }

    /// profileShowcaseService.Put and the repository's optimistic write.
    /// Ok(None) is pkg.ErrConflict.
    pub async fn showcase_put(
        &self,
        user: &str,
        scope: &str,
        mut doc: Showcase,
        expected: i64,
    ) -> UsersResult<Option<String>> {
        if expected < 0 {
            return Err(GoError::bare(Sentinel::BadRequest));
        }
        let mut conn = self.conn().await?;
        Self::authorize_scope(&mut conn, user, scope).await?;
        doc.scope_server_id.clear();
        doc.version = 0;
        doc.updated_at.clear();
        if !showcase::validate(&mut doc) {
            return Err(GoError::bare(Sentinel::BadRequest));
        }
        let raw = showcase::marshal(&doc);
        let written = if expected == 0 {
            sqlx::query(
                "INSERT INTO profile_showcases(user_id,scope_server_id,document,version,updated_at) \
                 VALUES($1,$2,$3,1,CURRENT_TIMESTAMP) ON CONFLICT(user_id,scope_server_id) DO NOTHING",
            )
            .bind(user)
            .bind(scope)
            .bind(&raw)
            .execute(&mut *conn)
            .await?
        } else {
            sqlx::query(
                "UPDATE profile_showcases SET document=$1,version=version+1,updated_at=CURRENT_TIMESTAMP \
                 WHERE user_id=$2 AND scope_server_id=$3 AND version=$4",
            )
            .bind(&raw)
            .bind(user)
            .bind(scope)
            .bind(expected)
            .execute(&mut *conn)
            .await?
        };
        if written.rows_affected() != 1 {
            return Ok(None);
        }
        let out = Self::showcase_read(&mut conn, user, scope).await?;
        Ok(Some(showcase::marshal(&out)))
    }

    // ------------------------------------------------------------ profile

    /// MemberHandler.GetUserProfile after the viewer checks.
    pub async fn public_profile(&self, viewer: &str, target: &str) -> UsersResult<String> {
        let mut conn = self.conn().await?;
        if !Self::can_view(&mut conn, viewer, target).await? {
            return Err(GoError::bare(Sentinel::NotFound));
        }
        let user = user_by_id(&mut conn, target)
            .await?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        Ok(user_profile_json(&user))
    }

    /// memberService.UpdateProfile; the response is the MemberWithRoles.
    pub async fn update_profile(
        &self,
        user_id: &str,
        mut req: ProfilePatch,
    ) -> UsersResult<String> {
        req.validate().map_err(|e| bad_request(&e))?;
        let mut conn = self.conn().await?;
        let mut user = user_by_id(&mut conn, user_id)
            .await?
            .ok_or_else(|| GoError::bare(Sentinel::NotFound))?;
        let viewers = Self::audience_viewers(&mut conn, user_id, &[])
            .await
            .wrap("resolve profile update recipients")?;
        if let Some(name) = &req.username
            && !name.eq_ignore_ascii_case(&user.username)
        {
            if let Some(existing) = user_by_username(&mut conn, name)
                .await
                .wrap("failed to check username availability")?
                && existing.id != user_id
            {
                return Err(GoError::new(
                    Sentinel::AlreadyExists,
                    "username is already taken",
                ));
            }
            user.username = name.clone();
        }
        if let Some(d) = &req.display_name {
            user.display_name = (!d.is_empty()).then(|| d.clone());
        }
        // Only the avatar and banner uploads set these (the PATCH handler
        // drops avatar_url); a missing animated URL clears the old one.
        if let Some(a) = &req.avatar_url {
            user.avatar_url = Some(a.clone());
            user.avatar_animated_url = req.avatar_animated_url.clone();
        }
        if req.clear_banner {
            user.banner_url = None;
            user.banner_animated_url = None;
        } else if let Some(b) = &req.banner_url {
            user.banner_url = Some(b.clone());
            user.banner_animated_url = req.banner_animated_url.clone();
        }
        clearable(&mut user.bio, &req.bio);
        clearable(&mut user.pronouns, &req.pronouns);
        clearable(&mut user.accent_color, &req.accent_color);
        if let Some(c) = &req.custom_status {
            user.custom_status = (!c.is_empty()).then(|| c.clone());
        }
        if let Some(l) = &req.language {
            user.language = l.clone();
        }
        if let Some(d) = &req.dm_privacy {
            user.dm_privacy = d.clone();
        }
        let updated = sqlx::query(
            "UPDATE users SET username = $1, display_name = $2, avatar_url = $3, custom_status = $4, \
             language = $5, dm_privacy = $6, avatar_animated_url = $7, banner_url = $8, \
             banner_animated_url = $9, bio = $10, pronouns = $11, accent_color = $12 WHERE id = $13",
        )
        .bind(&user.username)
        .bind(&user.display_name)
        .bind(&user.avatar_url)
        .bind(&user.custom_status)
        .bind(&user.language)
        .bind(&user.dm_privacy)
        .bind(&user.avatar_animated_url)
        .bind(&user.banner_url)
        .bind(&user.banner_animated_url)
        .bind(&user.bio)
        .bind(&user.pronouns)
        .bind(&user.accent_color)
        .bind(user_id)
        .execute(&mut *conn)
        .await
        .wrap("failed to update user profile: failed to update user")?;
        if updated.rows_affected() == 0 {
            return Err(GoError::chain(
                Sentinel::NotFound,
                "failed to update user profile: not found",
            ));
        }
        crate::permcache::invalidate_user(user_id);
        self.hub.profile_updated(user_id, || member_json(&user));
        audience_invalidated(&viewers, user_id);
        if req.shareable() {
            // Best effort: Go only logs a failure here.
            if let Err(err) = self.notify_profile_updated(&mut conn, user_id).await {
                crate::logx::Rec::error("service.member", "failed to notify profile update")
                    .str("user_id", user_id)
                    .err("err", &err)
                    .log();
            }
        }
        Ok(member_json(&user))
    }

    /// profileUpdateNotifier.NotifyProfileUpdated: a system notification to
    /// each friend, when the actor shares updates and the friend wants them.
    /// The error is Go's text (errors.Join of the recipients' failures).
    async fn notify_profile_updated(
        &self,
        db: &mut PgConnection,
        actor: &str,
    ) -> Result<(), String> {
        let (data, _) = Self::read_preferences(db, actor)
            .await
            .map_err(|e| e.message())?;
        let share =
            preference_flag(data.as_bytes(), "privacy", "shareProfileUpdates").map_err(|()| {
                preference_flag_error(data.as_bytes(), "privacy", "shareProfileUpdates", "actor")
            })?;
        if share == Some(false) {
            return Ok(());
        }
        let friends = social::list_friends(db, actor)
            .await
            .map_err(|e| crate::logx::err_text(&e))?;
        let mut errors: Vec<String> = Vec::new();
        for friend in friends {
            let data = match Self::read_preferences(db, &friend.user_id).await {
                Ok((data, _)) => data,
                Err(e) => {
                    errors.push(e.message());
                    continue;
                }
            };
            let wanted = preference_flag(
                data.as_bytes(),
                "notifications",
                "profileUpdateNotifications",
            );
            match wanted {
                Err(()) => errors.push(preference_flag_error(
                    data.as_bytes(),
                    "notifications",
                    "profileUpdateNotifications",
                    "recipient",
                )),
                Ok(Some(false)) => {}
                Ok(_) => {
                    let id = random_hex(8);
                    let created = sqlx::query(
                        "INSERT INTO notifications (id, user_id, kind, actor_id, server_id, channel_id, message_id, dm_channel_id, payload) \
                         VALUES ($1, $2, 'system', $3, NULL, NULL, NULL, NULL, '{\"action\":\"profile_update\"}')",
                    )
                    .bind(&id)
                    .bind(&friend.user_id)
                    .bind(actor)
                    .execute(&mut *db)
                    .await;
                    if let Err(e) = &created {
                        // notificationRepo.Create wraps its insert error.
                        errors.push(format!(
                            "failed to create notification: {}",
                            crate::logx::db_err_text(e)
                        ));
                    }
                    // The frame is the struct Create filled. Go never sets
                    // Actor on it, and a failed read-back only leaves
                    // created_at empty.
                    if created.is_ok() {
                        let created_at = notify::stored_created_at(db, &id).await;
                        let n = notify::Built {
                            id: &id,
                            user_id: &friend.user_id,
                            kind: "system",
                            actor_id: Some(actor),
                            payload: r#"{"action":"profile_update"}"#,
                            created_at: &created_at,
                            ..Default::default()
                        };
                        notify::create(&friend.user_id, &n.to_json());
                    }
                }
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors.join("\n"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_decodes_like_go() {
        let p =
            ProfilePatch::decode(br#"{"Username":"a","username":null,"BIO":"b","x":1} trailing"#)
                .unwrap();
        assert_eq!(p.username, None);
        assert_eq!(p.bio.as_deref(), Some("b"));
        assert!(ProfilePatch::decode(b"null").is_some());
        assert!(ProfilePatch::decode(br#"{"avatar_url":1}"#).is_none());
        assert!(ProfilePatch::decode(b"[]").is_none());
        assert!(ProfilePatch::decode(b"").is_none());
        assert!(ProfilePatch::decode(b"{").is_none());
    }

    #[test]
    fn patch_validates_like_go() {
        let mut p = ProfilePatch {
            username: Some("  ab_9  ".into()),
            accent_color: Some("#ABCDEF".into()),
            pronouns: Some(" they ".into()),
            bio: Some(" a\r\nb ".into()),
            ..Default::default()
        };
        assert_eq!(p.validate(), Ok(()));
        assert_eq!(p.username.as_deref(), Some("ab_9"));
        assert_eq!(p.accent_color.as_deref(), Some("#abcdef"));
        assert_eq!(p.pronouns.as_deref(), Some("they"));
        assert_eq!(p.bio.as_deref(), Some("a\nb"));
        let bad = |p: ProfilePatch| p.clone().validate().unwrap_err();
        assert_eq!(
            bad(ProfilePatch {
                username: Some("ab".into()),
                ..Default::default()
            }),
            "username must be between 3 and 32 characters"
        );
        assert_eq!(
            bad(ProfilePatch {
                language: Some("de".into()),
                ..Default::default()
            }),
            "unsupported language: de"
        );
        assert_eq!(
            bad(ProfilePatch {
                accent_color: Some("#abc".into()),
                ..Default::default()
            }),
            "accent_color must be a #rrggbb hex colour"
        );
    }

    #[test]
    fn preference_flags_like_go() {
        let f = |d: &str| preference_flag(d.as_bytes(), "privacy", "shareProfileUpdates");
        assert_eq!(f("{}"), Ok(None));
        assert_eq!(
            f(r#"{"privacy":{"shareProfileUpdates":false}}"#),
            Ok(Some(false))
        );
        assert_eq!(
            f(r#"{"PRIVACY":{"shareprofileupdates":true,"shareProfileUpdates":null}}"#),
            Ok(None)
        );
        assert_eq!(f(r#"{"privacy":{"shareProfileUpdates":"no"}}"#), Err(()));
        assert_eq!(f(r#"{"privacy":[]}"#), Err(()));
        assert_eq!(f("null"), Err(()));
    }
}
