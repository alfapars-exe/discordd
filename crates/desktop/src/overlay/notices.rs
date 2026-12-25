//! The short-lived things the overlay says by itself. Port of
//! electron/overlay-welcome.ts and electron/overlay-game-notices.ts.
use std::collections::HashMap;

use serde::Serialize;

use super::contract::{GameNotice, NOTICE_LIFE, Snapshot};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Greeting {
    pub id: u32,
    pub expires_at: i64,
}

/// Said once each time the overlay really appears somewhere, not each time a
/// page says it is on.
#[derive(Default)]
pub struct Greeter {
    context: Option<String>,
    sequence: u32,
    greeting: Option<Greeting>,
}

impl Greeter {
    pub fn shown(
        &mut self,
        context: &str,
        enabled: bool,
        now: i64,
        duration: Option<i64>,
    ) -> Option<Greeting> {
        if self.context.as_deref() != Some(context) {
            self.context = Some(context.to_owned());
            self.greeting = enabled.then(|| {
                self.sequence += 1;
                Greeting {
                    id: self.sequence,
                    expires_at: now + duration.unwrap_or(5000).clamp(3000, 20_000),
                }
            });
        }
        if !enabled {
            self.greeting = None;
        }
        self.current(now)
    }

    pub fn current(&self, now: i64) -> Option<Greeting> {
        self.greeting.filter(|greeting| greeting.expires_at > now)
    }

    pub fn dismiss(&mut self) {
        self.greeting = None;
    }

    pub fn hide(&mut self) {
        self.context = None;
        self.greeting = None;
    }
}

/// Remembers cleared game notices for as long as they could have lived, so
/// that a late snapshot does not bring them back.
#[derive(Default)]
pub struct Cleared {
    revoked: HashMap<String, i64>,
    blocked_until: i64,
}

impl Cleared {
    pub fn current(&mut self, snapshot: &Snapshot, now: i64) -> Vec<GameNotice> {
        self.revoked.retain(|_, expires| *expires > now);
        if now < self.blocked_until {
            return Vec::new();
        }
        let mut notices = snapshot.visible_notices(now);
        notices.retain(|notice| !self.revoked.contains_key(&notice.notice_id));
        notices
    }

    pub fn revoke<'a>(&mut self, notices: impl IntoIterator<Item = &'a GameNotice>, now: i64) {
        self.revoked.retain(|_, expires| *expires > now);
        for notice in notices {
            if notice.expires_at > now && notice.expires_at <= now + NOTICE_LIFE {
                self.revoked
                    .insert(notice.notice_id.clone(), notice.expires_at);
            }
        }
        // Too many to remember: nothing is shown until all of them are over.
        if self.revoked.len() > 256 {
            let last = self.revoked.values().copied().max().unwrap_or_default();
            self.blocked_until = self.blocked_until.max(last);
            self.revoked.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::contract::parse_notices;
    use super::super::contract::tests::{NOW, notice, snapshot};
    use super::*;

    #[test]
    fn a_greeting_comes_once_per_appearance_and_ends_by_itself() {
        let mut greeter = Greeter::default();
        assert_eq!(greeter.current(0), None);
        let first = greeter.shown("game:a", true, 1000, None);
        let expected = Greeting {
            id: 1,
            expires_at: 6000,
        };
        assert_eq!(first, Some(expected));
        assert_eq!(greeter.shown("game:a", true, 5000, None), first);
        assert_eq!(greeter.current(6000), None);
        assert_eq!(greeter.shown("game:a", true, 7000, None), None);
        assert_eq!(greeter.shown("game:b", true, 8000, None).unwrap().id, 2);
        greeter.hide();
        assert_eq!(greeter.current(8000), None);
        assert_eq!(greeter.shown("game:b", true, 9000, None).unwrap().id, 3);
    }

    #[test]
    fn turning_the_setting_on_later_is_not_an_appearance() {
        let mut greeter = Greeter::default();
        assert_eq!(greeter.shown("desktop", false, 1000, None), None);
        assert_eq!(greeter.shown("desktop", true, 2000, None), None);
        greeter.hide();
        let long = greeter.shown("desktop", true, 3000, Some(20_000)).unwrap();
        assert_eq!(long.expires_at, 23_000);
        assert_eq!(greeter.shown("desktop", false, 4000, None), None);
        assert_eq!(greeter.shown("desktop", true, 5000, None), None);
    }

    fn showing(number: u32, expires: i64) -> Snapshot {
        let mut entry = notice("game_activity", number);
        entry["expiresAt"] = json!(expires);
        snapshot(&json!({
            "voiceOverlayGameActivityNotifications": true, "gameActivityNotices": [entry],
        }))
    }

    #[test]
    fn a_cleared_notice_does_not_come_back() {
        let mut cleared = Cleared::default();
        let source = showing(1, NOW + 10_000);
        assert_eq!(cleared.current(&source, NOW).len(), 1);
        cleared.revoke(source.game_activity_notices.iter().flatten(), NOW);
        assert!(cleared.current(&source, NOW + 1).is_empty());
        assert_eq!(cleared.current(&showing(2, NOW + 10_000), NOW + 1).len(), 1);
        assert!(cleared.current(&source, NOW + 10_000).is_empty());
    }

    #[test]
    fn too_many_cleared_notices_stop_all_for_a_short_time() {
        let mut cleared = Cleared::default();
        let many: Vec<GameNotice> = (1..=257)
            .flat_map(|n| parse_notices(Some(&json!([notice("game_activity", n)])), NOW).unwrap())
            .collect();
        cleared.revoke(&many, NOW);
        assert!(
            cleared
                .current(&showing(1000, NOW + 10_000), NOW + 1)
                .is_empty()
        );
        assert_eq!(
            cleared
                .current(&showing(1001, NOW + 20_000), NOW + 10_000)
                .len(),
            1
        );
    }
}
