//! What the two inbound game ops read from a client frame.
//!
//! Go never decodes `d` directly: ws.Event.Data is an `any`, so the frame's
//! `d` was first decoded into maps, float64 numbers and strings, and the
//! handlers decode `json.Marshal(event.Data)`. `remarshal` reproduces that
//! round trip (duplicate keys collapse to the last, keys sorted, numbers
//! printed as float64, strings HTML-escaped, no `d` is `null`), and the
//! decoders below read its output as Go's typed decoders do.

use super::recipe::{self, Recipe};
use crate::gojson::{self, Value};
use crate::goresp::json_string;

/// json.Marshal of the `any` that json.Unmarshal made of `raw`; None when
/// that decode fails (a number out of the float64 range).
pub fn remarshal(raw: Option<&str>) -> Option<String> {
    let Some(raw) = raw else {
        return Some("null".into());
    };
    let value = gojson::parse_document(raw.as_bytes())?;
    let mut out = String::new();
    write(&value, &mut out)?;
    Some(out)
}

fn write(v: &Value, out: &mut String) -> Option<()> {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Num(n) => out.push_str(&go_float(n.parse::<f64>().ok().filter(|f| f.is_finite())?)),
        Value::Str(s) => out.push_str(&json_string(s)),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write(item, out)?;
            }
            out.push(']');
        }
        Value::Object(members) => {
            let mut map: std::collections::BTreeMap<&str, &Value> = Default::default();
            for (k, v) in members {
                map.insert(k, v);
            }
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&json_string(k));
                out.push(':');
                write(v, out)?;
            }
            out.push('}');
        }
    }
    Some(())
}

/// encoding/json's float64 encoder: 'f' with the shortest digits, 'e' for
/// magnitudes below 1e-6 or from 1e21 up, with a two-digit negative
/// exponent cleaned to one digit.
fn go_float(f: f64) -> String {
    let abs = f.abs();
    if abs != 0.0 && !(1e-6..1e21).contains(&abs) {
        let s = format!("{f:e}");
        let (mantissa, exp) = s.split_once('e').unwrap_or((&s, "0"));
        return if exp.starts_with('-') {
            format!("{mantissa}e{exp}")
        } else {
            format!("{mantissa}e+{exp}")
        };
    }
    format!("{f}")
}

/// uuid.Parse (google/uuid): the 36-character form, with braces, with an
/// `urn:uuid:` prefix, or 32 bare hex digits.
pub fn uuid_parse(s: &str) -> bool {
    let b = s.as_bytes();
    let body = match b.len() {
        36 => b,
        45 if s.is_char_boundary(9) && s[..9].eq_ignore_ascii_case("urn:uuid:") => &b[9..],
        38 if b[0] == b'{' && b[37] == b'}' => &b[1..37],
        32 => return b.iter().all(u8::is_ascii_hexdigit),
        _ => return false,
    };
    body.iter().enumerate().all(|(i, c)| match i {
        8 | 13 | 18 | 23 => *c == b'-',
        _ => c.is_ascii_hexdigit(),
    })
}

/// ws.GameActivityClientGame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientGame {
    pub id: String,
    pub name: String,
    pub canonical_game_id: String,
}

/// handleGameActivityUpdate's decode: GameActivityClientUpdate with
/// DisallowUnknownFields, then validGameActivityInput. None drops the
/// frame; Some(None) clears the connection's activity.
pub fn decode_update(normalized: &str) -> Option<Option<ClientGame>> {
    let mut game: Option<ClientGame> = None;
    match gojson::parse_document(normalized.as_bytes())? {
        Value::Null => {}
        Value::Object(members) => {
            for (key, value) in members {
                gojson::field_index(&["game"], &key)?;
                match value {
                    Value::Null => game = None,
                    Value::Object(fields) => {
                        let g = game.get_or_insert_with(ClientGame::default);
                        for (k, v) in fields {
                            let dst = match gojson::field_index(
                                &["id", "name", "canonical_game_id"],
                                &k,
                            )? {
                                0 => &mut g.id,
                                1 => &mut g.name,
                                _ => &mut g.canonical_game_id,
                            };
                            match v {
                                Value::Null => {}
                                Value::Str(s) => *dst = s,
                                _ => return None,
                            }
                        }
                    }
                    _ => return None,
                }
            }
        }
        _ => return None,
    }
    if let Some(g) = &game
        && !valid_game(g)
    {
        return None;
    }
    Some(game)
}

/// validGameActivityInput.
fn valid_game(g: &ClientGame) -> bool {
    if !g.canonical_game_id.is_empty() && g.canonical_game_id != recipe::CS2_CANONICAL_GAME_ID {
        return false;
    }
    if g.id.len() != 36 || g.name.is_empty() || g.name.len() > 80 || !uuid_parse(&g.id) {
        return false;
    }
    if g.id.trim() != g.id || g.name.trim() != g.name {
        return false;
    }
    [&g.id, &g.name].iter().all(|v| {
        !v.chars()
            .any(|r| matches!(r, '/' | '\\' | ':') || r.is_control())
    })
}

/// services.GameJoinOfferInput.
#[derive(Clone, Debug, Default)]
pub struct OfferInput {
    pub request_id: String,
    pub activity_epoch: String,
    pub source_game_id: String,
    pub canonical_game_id: String,
    pub offer_revision: u64,
    pub recipe: Option<Recipe>,
}

const OFFER_FIELDS: [&str; 6] = [
    "request_id",
    "activity_epoch",
    "source_game_id",
    "canonical_game_id",
    "offer_revision",
    "recipe",
];

/// gameJoinOfferCallback + GameJoinOfferInput.UnmarshalJSON over the
/// re-marshalled data: None means no answer frame.
pub fn decode_offer(normalized: &str) -> Option<OfferInput> {
    if normalized.len() > 2048 {
        return None;
    }
    // map[string]json.RawMessage: six distinct keys, all known (exact).
    let spans = gojson::object_spans(normalized.as_bytes())?;
    if spans.len() != 6
        || spans
            .iter()
            .any(|(k, _)| !OFFER_FIELDS.contains(&k.as_str()))
    {
        return None;
    }
    let Value::Object(members) = gojson::parse_document(normalized.as_bytes())? else {
        return None;
    };
    let mut input = OfferInput::default();
    let mut recipe_raw = "null";
    for ((key, value), (_, range)) in members.into_iter().zip(spans.iter()) {
        let index = gojson::field_index(&OFFER_FIELDS, &key)?;
        match (index, value) {
            (_, Value::Null) if index != 5 => {}
            (0..=3, Value::Str(s)) => {
                *[
                    &mut input.request_id,
                    &mut input.activity_epoch,
                    &mut input.source_game_id,
                    &mut input.canonical_game_id,
                ][index] = s
            }
            (4, Value::Num(n)) => input.offer_revision = n.parse::<u64>().ok()?,
            (5, Value::Null) => recipe_raw = "null",
            (5, Value::Object(fields)) => {
                // The plain decode first: string fields, others ignored.
                for (k, v) in fields {
                    if gojson::field_index(&["adapter", "lobbyId", "inviterId"], &k).is_some()
                        && !matches!(v, Value::Null | Value::Str(_))
                    {
                        return None;
                    }
                }
                recipe_raw = &normalized[range.clone()];
            }
            _ => return None,
        }
    }
    if recipe_raw != "null" {
        input.recipe = Some(recipe::decode(recipe_raw.as_bytes())?);
    }
    Some(input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remarshal_like_go() {
        assert_eq!(remarshal(None).as_deref(), Some("null"));
        assert_eq!(
            remarshal(Some(
                r#"{"b":1,"a":"<x>","b":2.50,"c":[1e0,-0,1e21,1e-7,0.000001]}"#
            ))
            .as_deref(),
            Some(r#"{"a":"\u003cx\u003e","b":2.5,"c":[1,-0,1e+21,1e-7,0.000001]}"#)
        );
        assert_eq!(
            remarshal(Some("9007199254740993")).as_deref(),
            Some("9007199254740992")
        );
        assert_eq!(
            remarshal(Some("18446744073709551615")).as_deref(),
            Some("18446744073709552000")
        );
        assert_eq!(remarshal(Some("1e400")), None);
    }

    #[test]
    fn uuids() {
        let u = "123e4567-e89b-12d3-a456-426614174000";
        assert!(uuid_parse(u));
        assert!(uuid_parse(&format!("{{{u}}}")));
        assert!(uuid_parse(&format!("URN:uuid:{u}")));
        assert!(uuid_parse("123e4567e89b12d3a456426614174000"));
        assert!(!uuid_parse("123e4567-e89b-12d3-a456_426614174000"));
        assert!(!uuid_parse(""));
    }

    #[test]
    fn updates() {
        let id = "123e4567-e89b-12d3-a456-426614174000";
        let ok = format!(r#"{{"game":{{"id":"{id}","name":"CS"}}}}"#);
        assert_eq!(decode_update(&ok).unwrap().unwrap().name, "CS");
        assert_eq!(decode_update("null"), Some(None));
        assert_eq!(decode_update(r#"{"game":null}"#), Some(None));
        assert_eq!(decode_update(r#"{"x":1}"#), None);
        assert_eq!(decode_update(r#"{"game":{}}"#), None);
        assert_eq!(decode_update("1"), None);
        let bad = format!(r#"{{"game":{{"id":"{id}","name":"a:b"}}}}"#);
        assert_eq!(decode_update(&bad), None);
        let canon =
            format!(r#"{{"game":{{"canonical_game_id":"steam:1","id":"{id}","name":"x"}}}}"#);
        assert_eq!(decode_update(&canon), None);
        let upper = format!(r#"{{"GAME":{{"ID":"{id}","Name":"x"}}}}"#);
        assert!(decode_update(&upper).unwrap().is_some());
    }

    #[test]
    fn offers() {
        let base = r#"{"activity_epoch":"e","canonical_game_id":"steam:730","offer_revision":3,"recipe":null,"request_id":"r","source_game_id":"s"}"#;
        let o = decode_offer(base).unwrap();
        assert_eq!(o.offer_revision, 3);
        assert!(o.recipe.is_none());
        assert!(decode_offer(&base.replace("3", "1.5")).is_none());
        assert!(decode_offer(&base.replace("\"recipe\":null,", "")).is_none());
        assert!(decode_offer(&base.replace("\"r\"", "5")).is_none());
        let with = base.replace(
            "null",
            r#"{"adapter":"cs2-steam","inviterId":"76561197960265729","lobbyId":"109212290963734529"}"#,
        );
        assert!(decode_offer(&with).unwrap().recipe.is_some());
        assert!(decode_offer(&with.replace("cs2-steam", "x")).is_none());
    }
}
