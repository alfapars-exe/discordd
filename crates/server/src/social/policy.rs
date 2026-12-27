//! The preference reads behind a friend request, decoded the way Go decodes
//! them:
//!
//! - services/friend_request_policy.go and server_dm_policy.go unmarshal the
//!   stored preferences into structs. FilterDeviceLocalPreferences first
//!   reads the document as a map, so duplicate top-level keys keep the last
//!   value and the keys are then walked in sorted order. Struct fields match
//!   exactly or case-insensitively, a repeated object merges into what an
//!   earlier one set, `null` leaves a value alone (and empties a pointer or
//!   a map), and any type error fails the whole read.
//! - repository/sqlite_email_delivery.go emailCategoryAllowed for the social
//!   category: plain maps, so exact keys only.

use crate::gojson::{Items, Members, Value, fold, parse_document};
use std::collections::{BTreeMap, HashMap};

/// A type error or a document that is not a JSON object: Go's ErrInternal.
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;

fn named(key: &str, field: &str) -> bool {
    key == field || fold(key) == fold(field)
}

/// FilterDeviceLocalPreferences' map: last duplicate wins, keys sorted.
fn top_members(raw: &str) -> Result<BTreeMap<String, Value>, Invalid> {
    match parse_document(raw.as_bytes()) {
        Some(Value::Object(members)) => Ok(members.into_iter().collect()),
        _ => Err(Invalid),
    }
}

/// Each `privacy` object of the document, in decoding order.
fn privacy_objects(raw: &str) -> Result<Vec<Members>, Invalid> {
    let mut out = Vec::new();
    for (key, value) in top_members(raw)? {
        if !named(&key, "privacy") {
            continue;
        }
        match value {
            Value::Null => {}
            Value::Object(m) => out.push(m),
            _ => return Err(Invalid),
        }
    }
    Ok(out)
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct FriendRequestRules {
    pub everyone: bool,
    pub mutual: bool,
    pub server: bool,
}

/// privacy.friendRequests; None is the nil pointer (everyone may send).
pub fn friend_request_rules(raw: &str) -> Result<Option<FriendRequestRules>, Invalid> {
    let mut rules: Option<FriendRequestRules> = None;
    for privacy in privacy_objects(raw)? {
        for (key, value) in privacy {
            if !named(&key, "friendRequests") {
                continue;
            }
            match value {
                Value::Null => rules = None,
                Value::Object(m) => {
                    let r = rules.get_or_insert_default();
                    for (k, v) in m {
                        let slot = if named(&k, "everyone") {
                            &mut r.everyone
                        } else if named(&k, "mutual") {
                            &mut r.mutual
                        } else if named(&k, "server") {
                            &mut r.server
                        } else {
                            continue;
                        };
                        match v {
                            Value::Null => {}
                            Value::Bool(b) => *slot = b,
                            _ => return Err(Invalid),
                        }
                    }
                }
                _ => return Err(Invalid),
            }
        }
    }
    Ok(rules)
}

/// serverDMPreferences.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServerDmPrefs {
    pub default: Option<bool>,
    pub overrides: HashMap<String, bool>,
}

impl ServerDmPrefs {
    /// serverDMAllowed.
    pub fn allowed(&self, server_id: &str) -> bool {
        match self.overrides.get(server_id) {
            Some(v) => *v,
            None => self.default.unwrap_or(true),
        }
    }
}

pub fn server_dm_prefs(raw: &str) -> Result<ServerDmPrefs, Invalid> {
    let mut prefs = ServerDmPrefs::default();
    for privacy in privacy_objects(raw)? {
        for (key, value) in privacy {
            if named(&key, "serverDMDefault") {
                prefs.default = match value {
                    Value::Null => None,
                    Value::Bool(b) => Some(b),
                    _ => return Err(Invalid),
                };
            } else if named(&key, "serverDMOverrides") {
                match value {
                    Value::Null => prefs.overrides.clear(),
                    Value::Object(m) => {
                        for (k, v) in m {
                            match v {
                                // No choice for this server, never "deny".
                                Value::Null => prefs.overrides.remove(&k),
                                Value::Bool(b) => prefs.overrides.insert(k, b),
                                _ => return Err(Invalid),
                            };
                        }
                    }
                    _ => return Err(Invalid),
                }
            }
        }
    }
    Ok(prefs)
}

/// sharedAllowedServer's `allowed`.
pub fn shared_allowed_server(sender: &[String], target: &[String], prefs: &ServerDmPrefs) -> bool {
    target
        .iter()
        .any(|id| sender.contains(id) && prefs.allowed(id))
}

/// emailCategoryAllowed(raw, "social").
pub fn social_email_allowed(raw: Option<&str>) -> bool {
    let Some(raw) = raw else { return true };
    let Some(Value::Object(root)) = parse_document(raw.as_bytes()) else {
        return false;
    };
    let root: HashMap<String, Value> = root.into_iter().collect();
    let values: HashMap<String, Value> = match root.get("email_preferences") {
        None => HashMap::new(),
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), v.shallow())).collect(),
        Some(_) => return false,
    };
    if let Some(v) = values.get("marketingUnsubscribed") {
        match v {
            Value::Bool(false) => {}
            _ => return false,
        }
    }
    match values.get("social") {
        None | Some(Value::Bool(true)) => true,
        Some(_) => false,
    }
}

impl Value {
    /// The scalar part of a value; containers become an empty array.
    fn shallow(&self) -> Value {
        match self {
            Value::Null => Value::Null,
            Value::Bool(b) => Value::Bool(*b),
            Value::Str(s) => Value::Str(s.clone()),
            Value::Num(n) => Value::Num(n.clone()),
            Value::Array(_) | Value::Object(_) => Value::Array(Items::default()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (document, Go's CanSend inputs) checked against Go 1.26 by
    /// tools/social-policy-vectors.go.
    fn rules(raw: &str) -> String {
        match friend_request_rules(raw) {
            Err(Invalid) => "error".into(),
            Ok(None) => "nil".into(),
            Ok(Some(r)) => format!("{}{}{}", r.everyone as u8, r.mutual as u8, r.server as u8),
        }
    }

    fn dm(raw: &str) -> String {
        match server_dm_prefs(raw) {
            Err(Invalid) => "error".into(),
            Ok(p) => {
                let mut o: Vec<_> = p
                    .overrides
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect();
                o.sort();
                format!("{:?} {}", p.default, o.join(","))
            }
        }
    }

    #[test]
    fn friend_request_rules_like_go() {
        for (raw, want) in [
            ("{}", "nil"),
            ("null", "error"),
            ("[]", "error"),
            ("{\"privacy\":null}", "nil"),
            ("{\"privacy\":1}", "error"),
            ("{\"privacy\":{\"friendRequests\":null}}", "nil"),
            ("{\"privacy\":{\"friendRequests\":{}}}", "000"),
            (
                "{\"privacy\":{\"friendRequests\":{\"everyone\":false,\"mutual\":true}}}",
                "010",
            ),
            (
                "{\"Privacy\":{\"FRIENDREQUESTS\":{\"Server\":true}}}",
                "001",
            ),
            (
                "{\"privacy\":{\"friendRequests\":{\"everyone\":\"yes\"}}}",
                "error",
            ),
            (
                "{\"privacy\":{\"friendRequests\":{\"mutual\":true}},\"privacy\":{\"friendRequests\":{\"server\":true}}}",
                "001",
            ),
            (
                "{\"Privacy\":{\"friendRequests\":{\"mutual\":true}},\"privacy\":{\"friendRequests\":{\"server\":true}}}",
                "011",
            ),
            (
                "{\"Privacy\":{\"friendRequests\":{\"mutual\":true}},\"privacy\":{\"friendRequests\":null}}",
                "nil",
            ),
            (
                "{\"privacy\":{\"friendRequests\":{\"mutual\":true,\"mutual\":null}}}",
                "010",
            ),
            (
                "{\"privacy\":{\"friendRequeſts\":{\"ſerver\":true}}}",
                "001",
            ),
            (
                "{\"privacy\":{\"friendRequests\":{\"everyone\":true}}} x",
                "error",
            ),
        ] {
            assert_eq!(rules(raw), want, "{raw}");
        }
    }

    #[test]
    fn server_dm_prefs_like_go() {
        for (raw, want) in [
            ("{}", "None "),
            ("{\"privacy\":{\"serverDMDefault\":false}}", "Some(false) "),
            (
                "{\"privacy\":{\"serverDMDefault\":false,\"serverDMDefault\":null}}",
                "None ",
            ),
            (
                "{\"privacy\":{\"serverDMOverrides\":{\"a\":true,\"b\":null}}}",
                "None a=true",
            ),
            (
                "{\"Privacy\":{\"serverDMOverrides\":{\"a\":true}},\"privacy\":{\"serverDMOverrides\":{\"c\":false}}}",
                "None a=true,c=false",
            ),
            (
                "{\"Privacy\":{\"serverDMOverrides\":{\"a\":true}},\"privacy\":{\"serverDMOverrides\":null}}",
                "None ",
            ),
            (
                "{\"Privacy\":{\"serverDMOverrides\":{\"a\":true,\"b\":true}},\"privacy\":{\"serverDMOverrides\":{\"a\":null}}}",
                "None b=true",
            ),
            (
                "{\"privacy\":{\"serverdmoverrides\":{\"A\":true}}}",
                "None A=true",
            ),
            ("{\"privacy\":{\"serverDMOverrides\":[]}}", "error"),
            ("{\"privacy\":{\"serverDMDefault\":0}}", "error"),
        ] {
            assert_eq!(dm(raw), want, "{raw}");
        }
    }

    #[test]
    fn social_email_like_go() {
        for (raw, want) in [
            (None, true),
            (Some("{}"), true),
            (Some("null"), false),
            (Some("{\"email_preferences\":null}"), false),
            (Some("{\"email_preferences\":{\"social\":false}}"), false),
            (
                Some("{\"email_preferences\":{\"social\":true,\"marketingUnsubscribed\":false}}"),
                true,
            ),
            (
                Some("{\"email_preferences\":{\"marketingUnsubscribed\":true}}"),
                false,
            ),
            (Some("{\"email_preferences\":{\"Social\":false}}"), true),
            (Some("{\"email_preferences\":{\"social\":null}}"), false),
            (
                Some("{\"email_preferences\":{\"social\":false,\"social\":true}}"),
                true,
            ),
            (Some("{\"Email_Preferences\":{\"social\":false}}"), true),
        ] {
            assert_eq!(social_email_allowed(raw), want, "{raw:?}");
        }
    }
}
