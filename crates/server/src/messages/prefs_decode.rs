//! json.Unmarshal of a filtered preference document into the two small
//! structs the notification paths read (encoding/json v1): keys match the
//! field name exactly, else under simple case folding, and a later key
//! decodes over an earlier one; `null` leaves a struct, bool or string
//! alone but resets a map; a value of the wrong type is an error that does
//! not stop decoding, but fails the whole call.

use crate::gojson::{self, Value};
use std::collections::HashMap;

/// The members of an object the struct field `name` takes, in order.
fn members_for<'a>(members: &'a [(String, Value)], name: &str) -> Vec<&'a Value> {
    members
        .iter()
        .filter(|(k, _)| gojson::field_index(&[name], k).is_some())
        .map(|(_, v)| v)
        .collect()
}

/// A nested struct field: each object occurrence merges into it.
fn nested<'a>(values: Vec<&'a Value>, failed: &mut bool) -> Vec<&'a [(String, Value)]> {
    let mut out = Vec::new();
    for v in values {
        match v {
            Value::Null => {}
            Value::Object(m) => out.push(m.as_slice()),
            _ => *failed = true,
        }
    }
    out
}

/// services.channelNotificationPreferences: the opt-in and the ignored
/// users, or None when json.Unmarshal fails.
pub fn channel_notifications(data: &str) -> Option<(bool, Option<HashMap<String, bool>>)> {
    let Some(Value::Object(top)) = gojson::parse_document(data.as_bytes()) else {
        // A filtered document is always an object; anything else is {}.
        return Some((false, None));
    };
    let mut failed = false;
    let mut opt_in = false;
    for n in nested(members_for(&top, "notifications"), &mut failed) {
        for v in members_for(n, "channelMessageNotifications") {
            match v {
                Value::Null => {}
                Value::Bool(b) => opt_in = *b,
                _ => failed = true,
            }
        }
    }
    let mut ignored: Option<HashMap<String, bool>> = None;
    for p in nested(members_for(&top, "privacy"), &mut failed) {
        for v in members_for(p, "ignoredUsers") {
            match v {
                Value::Null => ignored = None,
                Value::Object(entries) => {
                    let map = ignored.get_or_insert_with(HashMap::new);
                    for (k, v) in entries {
                        match v {
                            Value::Bool(b) => {
                                map.insert(k.clone(), *b);
                            }
                            Value::Null => {
                                map.insert(k.clone(), false);
                            }
                            _ => failed = true,
                        }
                    }
                }
                _ => failed = true,
            }
        }
    }
    (!failed).then_some((opt_in, ignored))
}

/// deliverReactionNotification's notifications.reactionMode: Some only when
/// json.Unmarshal succeeds ("" when unset).
pub fn reaction_mode(data: &str) -> Option<String> {
    let Some(Value::Object(top)) = gojson::parse_document(data.as_bytes()) else {
        return None;
    };
    let mut failed = false;
    let mut mode = String::new();
    for n in nested(members_for(&top, "notifications"), &mut failed) {
        for v in members_for(n, "reactionMode") {
            match v {
                Value::Null => {}
                Value::Str(s) => mode = s.clone(),
                _ => failed = true,
            }
        }
    }
    (!failed).then_some(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eligible(data: &str, actor: &str) -> bool {
        let filtered = crate::users::prefs::filter(data.as_bytes()).unwrap_or("{}".into());
        match channel_notifications(&filtered) {
            Some((true, m)) => !m.and_then(|m| m.get(actor).copied()).unwrap_or(false),
            _ => false,
        }
    }

    #[test]
    fn channel_opt_in_follows_unmarshal() {
        assert!(eligible(
            r#"{"notifications":{"channelMessageNotifications":true}}"#,
            "a"
        ));
        assert!(!eligible(
            r#"{"notifications":{"channelMessageNotifications":"true"}}"#,
            "a"
        ));
        assert!(eligible(
            r#"{"NOTIFICATIONS":{"channelmessagenotifications":true}}"#,
            "a"
        ));
        // Sorted keys after the filter: the lowercase key decodes last.
        assert!(!eligible(
            r#"{"notifications":{"channelMessageNotifications":false},"Notifications":{"channelMessageNotifications":true}}"#,
            "a"
        ));
        assert!(!eligible(
            r#"{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"a":true}}}"#,
            "a"
        ));
        assert!(eligible(
            r#"{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"A":true,"a":null}}}"#,
            "a"
        ));
        assert!(!eligible(
            r#"{"notifications":{"channelMessageNotifications":true},"privacy":{"ignoredUsers":{"b":1}}}"#,
            "a"
        ));
        assert!(!eligible(
            r#"{"notifications":{"channelMessageNotifications":true},"privacy":[]}"#,
            "a"
        ));
        assert!(eligible(
            r#"{"notifications":{"channelMessageNotifications":true},"privacy":null,"x":[1]}"#,
            "a"
        ));
        assert!(!eligible("[1]", "a"));
        assert!(!eligible("{", "a"));
    }

    #[test]
    fn reaction_mode_follows_unmarshal() {
        assert_eq!(
            reaction_mode(r#"{"notifications":{"reactionMode":"all"}}"#).as_deref(),
            Some("all")
        );
        assert_eq!(
            reaction_mode(r#"{"notifications":null}"#).as_deref(),
            Some("")
        );
        assert_eq!(
            reaction_mode(r#"{"notifications":{"reactionMode":1}}"#),
            None
        );
        assert_eq!(reaction_mode(r#"{"notifications":"x"}"#), None);
    }
}
