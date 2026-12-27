//! What the main page may ask the overlay to show. Port of
//! electron/voice-overlay-contract.ts: a snapshot is taken apart field by
//! field, and one wrong field refuses all of it.
use std::collections::HashSet;

use serde::Serialize;
use serde_json::{Map, Value};
use url::Url;

/// Longest time a notice may stay, in milliseconds.
pub const NOTICE_LIFE: i64 = 20_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Desktop,
    Game,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Position {
    TopLeft,
    CenterLeft,
    BottomLeft,
    TopRight,
    BottomRight,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AvatarSize {
    Small,
    Large,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NameDisplay {
    Always,
    Speaking,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    Mention,
    Reply,
    FriendRequest,
    DmRequest,
    System,
    Message,
}

/// Loading is for notifications only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Loading,
    Ready,
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    GameActivity,
    NowPlaying,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameNotice {
    pub notice_id: String,
    pub label: String,
    pub game_name: String,
    pub kind: NoticeKind,
    pub expires_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Participant {
    pub id: String,
    pub name: String,
    pub avatar_url: String,
    pub speaking: bool,
    pub muted: bool,
    pub deafened: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Notification {
    pub id: String,
    pub category: Category,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatMessage {
    pub id: String,
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameCard {
    pub user_id: String,
    pub label: String,
    pub game_name: String,
}

/// Field names are the page's. An option that is None is absent in the page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_mode: Option<Mode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_pinned: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_quick_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_clickable_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_compatibility: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_video: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_streams: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_activity: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_game_activity_notifications: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_now_playing_notifications: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_activity_notices: Option<Vec<GameNotice>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_welcome: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_go_live: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub go_live_eligible: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub go_live_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlay_notification_duration_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activities: Option<Vec<GameCard>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_notifications: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_notification_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_status: Option<Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notifications: Option<Vec<Notification>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_chat: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_chat_actions: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_overlay_chat_compose: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_status: Option<Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_messages: Option<Vec<ChatMessage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_action_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_compose_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chat_compose_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_action_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_action_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_reply_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notification_reply_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_muted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub self_deafened: Option<bool>,
    pub participants: Vec<Participant>,
    pub speaking_opacity: f64,
    pub idle_opacity: f64,
    pub scale: f64,
    pub position: Position,
    pub speaking_only: bool,
    pub voice_overlay_avatar_size: AvatarSize,
    pub voice_overlay_name_display: NameDisplay,
    pub voice_overlay_max_participants: u32,
}

pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, byte)| match at {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

/// `=== true` of an optional flag.
pub fn on(flag: Option<bool>) -> bool {
    flag == Some(true)
}

/// Length as `String.length` counts it.
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Empty after JavaScript's `trim`.
pub fn blank(text: &str) -> bool {
    text.chars()
        .all(|c| c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}'))
}

fn plain(text: &str) -> bool {
    !text.chars().any(|c| c < ' ' || c == '\u{7f}')
}

fn text(value: Option<&Value>, max: usize) -> Option<&str> {
    let text = value?.as_str()?;
    (units(text) <= max && !blank(text) && plain(text)).then_some(text)
}

fn owned(value: Option<&Value>, max: usize) -> Option<String> {
    text(value, max).map(str::to_owned)
}

/// None is a refusal; Some(None) a field that is not there.
fn optional<T>(value: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    value.map_or(Some(None), |value| read(value).map(Some))
}

fn within(value: Option<&Value>, min: f64, max: f64) -> Option<f64> {
    value?.as_f64().filter(|n| (min..=max).contains(n))
}

fn whole(value: Option<&Value>, min: f64, max: f64) -> Option<i64> {
    // In range of every caller, so nothing is lost.
    #[allow(clippy::cast_possible_truncation)]
    within(value, min, max)
        .filter(|n| n.fract() == 0.0)
        .map(|n| n as i64)
}

/// At most `max` entries, each read by `read` and named by `key` only once.
fn rows<T>(
    value: &Value,
    max: usize,
    read: impl Fn(&Map<String, Value>) -> Option<T>,
    key: impl Fn(&T) -> &str,
) -> Option<Vec<T>> {
    let entries = value.as_array().filter(|list| list.len() <= max)?;
    let rows: Vec<T> = entries
        .iter()
        .map(|entry| read(entry.as_object()?))
        .collect::<Option<_>>()?;
    let mut seen = HashSet::new();
    rows.iter().all(|row| seen.insert(key(row))).then_some(rows)
}

/// No identifiers or ways to navigate cross this display-only boundary.
/// Expired notices are dropped, not refused.
pub fn parse_notices(value: Option<&Value>, now: i64) -> Option<Vec<GameNotice>> {
    let Some(value) = value else {
        return Some(Vec::new());
    };
    const MAX_SAFE: f64 = 9_007_199_254_740_991.0;
    let read = |entry: &Map<String, Value>| {
        (entry.len() == 5).then_some(())?;
        let notice_id = entry.get("noticeId")?.as_str().filter(|id| is_uuid(id))?;
        Some(GameNotice {
            notice_id: notice_id.to_owned(),
            label: owned(entry.get("label"), 80)?,
            game_name: owned(entry.get("gameName"), 80)?,
            kind: match entry.get("kind")?.as_str()? {
                "game_activity" => NoticeKind::GameActivity,
                "now_playing" => NoticeKind::NowPlaying,
                _ => return None,
            },
            expires_at: whole(entry.get("expiresAt"), -MAX_SAFE, MAX_SAFE)
                .filter(|at| *at <= now + NOTICE_LIFE)?,
        })
    };
    let mut notices = rows(value, 3, read, |notice| &notice.notice_id)?;
    notices.retain(|notice| notice.expires_at > now);
    Some(notices)
}

fn avatar(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    if units(text) > 2048 || !plain(text) {
        return None;
    }
    let own = text.starts_with('/') && !text.starts_with("//") && !text.contains('\\');
    let web = || {
        Url::parse(text).is_ok_and(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().unwrap_or_default().is_empty()
        })
    };
    (text.is_empty() || own || web()).then(|| text.to_owned())
}

fn notification_category(value: &Value) -> Option<Category> {
    Some(match value.as_str()? {
        "mention" => Category::Mention,
        "reply" => Category::Reply,
        "friend_request" => Category::FriendRequest,
        "dm_request" => Category::DmRequest,
        "system" => Category::System,
        "message" => Category::Message,
        _ => return None,
    })
}

fn chat_message(entry: &Map<String, Value>) -> Option<ChatMessage> {
    (entry.len() == 3).then_some(())?;
    let raw = entry.get("text")?.as_str()?;
    if units(raw) > 500 || blank(raw) {
        return None;
    }
    let text = raw.replace("\r\n", "\n").replace('\r', "\n");
    if !plain(&text.replace(['\t', '\n'], "")) {
        return None;
    }
    Some(ChatMessage {
        id: owned(entry.get("id"), 128)?,
        author: owned(entry.get("author"), 128)?,
        text,
    })
}

fn participant(entry: &Map<String, Value>) -> Option<Participant> {
    let flag = |key| entry.get(key)?.as_bool();
    Some(Participant {
        id: owned(entry.get("id"), 128)?,
        name: owned(entry.get("name"), 128)?,
        avatar_url: avatar(entry.get("avatarUrl"))?,
        speaking: flag("speaking")?,
        muted: flag("muted")?,
        deafened: flag("deafened")?,
    })
}

/// Fields only the shell may set in what an overlay page receives.
const SHELL_ONLY: [&str; 5] = [
    "welcome",
    "welcomeHeight",
    "goLive",
    "goLiveHeight",
    "notificationReplyButtons",
];

impl Snapshot {
    pub fn parse(raw: &Value, now: i64) -> Option<Self> {
        let raw = raw.as_object()?;
        if SHELL_ONLY.iter().any(|key| raw.contains_key(*key)) {
            return None;
        }
        let get = |key: &str| raw.get(key);
        let flag = |key: &str| optional(raw.get(key), Value::as_bool);
        let session = |key: &str| optional(raw.get(key), |value| owned(Some(value), 256));
        let word = |key: &str| raw.get(key).map(|value| value.as_str().unwrap_or_default());

        let snapshot = Self {
            enabled: get("enabled")?.as_bool()?,
            voice_overlay_mode: match word("voiceOverlayMode") {
                None => None,
                Some("desktop") => Some(Mode::Desktop),
                Some("game") => Some(Mode::Game),
                _ => return None,
            },
            voice_overlay_pinned: flag("voiceOverlayPinned")?,
            voice_overlay_quick_actions: flag("voiceOverlayQuickActions")?,
            voice_overlay_clickable_actions: flag("voiceOverlayClickableActions")?,
            voice_overlay_compatibility: flag("voiceOverlayCompatibility")?,
            voice_overlay_video: flag("voiceOverlayVideo")?,
            voice_overlay_streams: flag("voiceOverlayStreams")?,
            voice_overlay_activity: flag("voiceOverlayActivity")?,
            voice_overlay_game_activity_notifications: flag(
                "voiceOverlayGameActivityNotifications",
            )?,
            voice_overlay_now_playing_notifications: flag("voiceOverlayNowPlayingNotifications")?,
            game_activity_notices: optional(get("gameActivityNotices"), |value| {
                parse_notices(Some(value), now)
            })?,
            voice_overlay_welcome: flag("voiceOverlayWelcome")?,
            voice_overlay_go_live: flag("voiceOverlayGoLive")?,
            go_live_eligible: flag("goLiveEligible")?,
            go_live_session: session("goLiveSession")?,
            overlay_notification_duration_ms: optional(
                get("overlayNotificationDurationMs"),
                |value| whole(Some(value), 3000.0, 20000.0),
            )?,
            activities: optional(get("activities"), |value| {
                let read = |entry: &Map<String, Value>| {
                    Some(GameCard {
                        user_id: owned(entry.get("userId"), 128)?,
                        label: owned(entry.get("label"), 128)?,
                        game_name: owned(entry.get("gameName"), 128)?,
                    })
                };
                rows(value, 5, read, |card| &card.user_id)
            })?,
            voice_overlay_notifications: flag("voiceOverlayNotifications")?,
            voice_overlay_notification_actions: flag("voiceOverlayNotificationActions")?,
            notification_status: match word("notificationStatus") {
                None => None,
                Some("loading") => Some(Status::Loading),
                Some("ready") => Some(Status::Ready),
                Some("unavailable") => Some(Status::Unavailable),
                _ => return None,
            },
            notifications: optional(get("notifications"), |value| {
                let read = |entry: &Map<String, Value>| {
                    Some(Notification {
                        id: owned(entry.get("id"), 128)?,
                        category: notification_category(entry.get("category")?)?,
                    })
                };
                rows(value, 3, read, |notification| &notification.id)
            })?,
            voice_overlay_chat: flag("voiceOverlayChat")?,
            voice_overlay_chat_actions: flag("voiceOverlayChatActions")?,
            voice_overlay_chat_compose: flag("voiceOverlayChatCompose")?,
            chat_status: match word("chatStatus") {
                None => None,
                Some("ready") => Some(Status::Ready),
                Some("unavailable") => Some(Status::Unavailable),
                _ => return None,
            },
            chat_messages: optional(get("chatMessages"), |value| {
                rows(value, 5, chat_message, |message| &message.id)
            })?,
            chat_action_session: session("chatActionSession")?,
            chat_compose_session: session("chatComposeSession")?,
            chat_compose_label: optional(get("chatComposeLabel"), |value| {
                owned(Some(value), 128)
                    .filter(|label| !label.contains(|c| ('\u{80}'..='\u{9f}').contains(&c)))
            })?,
            voice_action_session: session("voiceActionSession")?,
            notification_action_session: session("notificationActionSession")?,
            notification_reply_session: session("notificationReplySession")?,
            notification_reply_ids: optional(get("notificationReplyIds"), |value| {
                let ids: Option<Vec<String>> = value
                    .as_array()
                    .filter(|ids| ids.len() <= 3)?
                    .iter()
                    .map(|id| owned(Some(id), 128))
                    .collect();
                ids.filter(|ids| ids.iter().collect::<HashSet<_>>().len() == ids.len())
            })?,
            self_muted: flag("selfMuted")?,
            self_deafened: flag("selfDeafened")?,
            participants: rows(get("participants")?, 64, participant, |person| &person.id)?,
            speaking_opacity: within(get("speakingOpacity"), 20.0, 100.0)?,
            idle_opacity: within(get("idleOpacity"), 0.0, 100.0)?,
            scale: within(get("scale"), 75.0, 150.0)?,
            position: match word("position")? {
                "top-left" => Position::TopLeft,
                "center-left" => Position::CenterLeft,
                "bottom-left" => Position::BottomLeft,
                "top-right" => Position::TopRight,
                "bottom-right" => Position::BottomRight,
                _ => return None,
            },
            speaking_only: get("speakingOnly")?.as_bool()?,
            voice_overlay_avatar_size: match word("voiceOverlayAvatarSize") {
                None | Some("small") => AvatarSize::Small,
                Some("large") => AvatarSize::Large,
                _ => return None,
            },
            voice_overlay_name_display: match word("voiceOverlayNameDisplay") {
                None | Some("always") => NameDisplay::Always,
                Some("speaking") => NameDisplay::Speaking,
                Some("never") => NameDisplay::Never,
                _ => return None,
            },
            voice_overlay_max_participants: match get("voiceOverlayMaxParticipants") {
                None => 25,
                value => u32::try_from(whole(value, 0.0, 25.0)?).ok()?,
            },
        };
        snapshot.consistent().then(|| {
            let notices = snapshot.game_activity_notices.is_some();
            let game_activity_notices = notices.then(|| snapshot.visible_notices(now));
            Self {
                game_activity_notices,
                ..snapshot
            }
        })
    }

    /// The rules between fields: data comes only with the setting that asks
    /// for it, and a session only with something it can act on.
    fn consistent(&self) -> bool {
        let notifications = on(self.voice_overlay_notifications);
        let listed = self.notifications.as_deref().unwrap_or_default();
        let notifications_ready = self.notification_status == Some(Status::Ready);
        let may_act =
            notifications && on(self.voice_overlay_notification_actions) && notifications_ready;
        let replies = self.notification_reply_ids.as_deref().unwrap_or_default();
        let answerable = |id: &String| {
            listed.iter().any(|item| {
                item.id == *id
                    && matches!(
                        item.category,
                        Category::Mention | Category::Reply | Category::Message
                    )
            })
        };
        let chat = on(self.voice_overlay_chat);
        let chat_ready = self.chat_status == Some(Status::Ready);
        let chat_acts = chat && on(self.voice_overlay_chat_actions) && chat_ready;
        let composes = on(self.voice_overlay_chat_compose);
        let messages = self.chat_messages.as_deref().unwrap_or_default();
        let rules = [
            !on(self.go_live_eligible)
                || (on(self.voice_overlay_go_live) && self.go_live_session.is_some()),
            (self.notification_status.is_none() && self.notifications.is_none()) || notifications,
            listed.is_empty() || notifications_ready,
            replies.iter().all(answerable),
            self.notification_reply_session.is_none() || (may_act && !replies.is_empty()),
            replies.is_empty() || self.notification_reply_session.is_some(),
            (self.chat_status.is_none() && self.chat_messages.is_none()) || chat,
            messages.is_empty() || chat_ready,
            self.chat_action_session.is_none() || chat_acts,
            !composes || (self.chat_compose_session.is_some() && chat_acts),
            self.chat_compose_session.is_none() || (composes && chat_acts),
            self.chat_compose_label.is_none() || (composes && self.chat_compose_session.is_some()),
            self.notification_action_session.is_none() || (may_act && !listed.is_empty()),
        ];
        rules.iter().all(|kept| *kept)
    }

    pub fn is_game(&self) -> bool {
        self.voice_overlay_mode == Some(Mode::Game)
    }

    /// The notices that are neither expired nor turned off.
    pub fn visible_notices(&self, now: i64) -> Vec<GameNotice> {
        let notices = self.game_activity_notices.iter().flatten();
        notices
            .filter(|notice| {
                notice.expires_at > now
                    && notice.expires_at <= now + NOTICE_LIFE
                    && match notice.kind {
                        NoticeKind::GameActivity => {
                            on(self.voice_overlay_game_activity_notifications)
                        }
                        NoticeKind::NowPlaying => on(self.voice_overlay_now_playing_notifications),
                    }
            })
            .cloned()
            .collect()
    }

    pub fn has_content(&self, now: i64) -> bool {
        self.enabled
            && ((self.voice_overlay_max_participants > 0 && !self.participants.is_empty())
                || (on(self.voice_overlay_quick_actions) && self.voice_action_session.is_some())
                || on(self.voice_overlay_activity)
                || !self.visible_notices(now).is_empty()
                || on(self.voice_overlay_notifications)
                || on(self.voice_overlay_chat)
                || on(self.voice_overlay_video)
                || on(self.voice_overlay_streams))
    }
}

#[cfg(test)]
#[path = "contract_tests.rs"]
pub mod tests;
