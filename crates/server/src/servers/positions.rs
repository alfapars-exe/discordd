//! `{"items": [models.PositionUpdate]}`, the body of the reorder endpoints,
//! decoded as encoding/json v1 decodes it into the handler's struct.
//!
//! Beyond the flat-struct rules of gojson, a slice has two quirks this keeps:
//! a repeated `items` key decodes into the elements the earlier array left
//! (a field the later element omits keeps its earlier value), and an element
//! that is `null` is left as it was. An empty array or `null` resets the
//! slice. Vectors from Go itself: tools/positions-vectors.go.

use crate::gojson::{self, Value, field_index, go_int};

/// models.PositionUpdate.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PositionUpdate {
    pub id: String,
    pub position: i64,
    pub category_id: Option<String>,
}

/// The decoded items, or None when Decode returned an error (the handlers
/// answer "invalid request body").
pub fn decode(body: &[u8]) -> Option<Vec<PositionUpdate>> {
    slice_field(body, "items", element_into)
}

/// `{"role_ids": []string}`, models.RoleModifyRequest, with the same slice
/// rules: a `null` element keeps what the backing array held at its index.
/// Vectors from Go itself: tools/roleids-vectors.go.
pub fn decode_role_ids(body: &[u8]) -> Option<Vec<String>> {
    slice_field(
        body,
        "role_ids",
        |slot: &mut String, element| match element {
            Value::Null => true,
            Value::Str(s) => {
                *slot = s;
                true
            }
            _ => false,
        },
    )
}

/// A body that is one object with one slice field, decoded as encoding/json
/// v1 decodes it into a struct: `element` fills one existing element and
/// reports a type error with false.
fn slice_field<T: Default>(
    body: &[u8],
    name: &str,
    mut element: impl FnMut(&mut T, Value) -> bool,
) -> Option<Vec<T>> {
    let value = gojson::first_value(body).ok()?;
    let mut ok = true;
    // The slice's backing array as far as it was ever written, and its
    // length.
    let mut backing: Vec<T> = Vec::new();
    let mut len = 0;
    match value {
        Value::Null => {}
        Value::Object(members) => {
            for (key, value) in members {
                if field_index(&[name], &key).is_none() {
                    continue;
                }
                match value {
                    Value::Null => {
                        backing.clear();
                        len = 0;
                    }
                    Value::Array(elements) => {
                        if elements.is_empty() {
                            backing.clear();
                        }
                        len = 0;
                        for value in elements {
                            if len >= backing.len() {
                                backing.push(T::default());
                            }
                            ok &= element(&mut backing[len], value);
                            len += 1;
                        }
                    }
                    _ => ok = false,
                }
            }
        }
        _ => ok = false,
    }
    backing.truncate(len);
    ok.then_some(backing)
}

/// One element into an existing PositionUpdate; false on a type error (the
/// other fields are still filled, as Go goes on decoding).
fn element_into(item: &mut PositionUpdate, element: Value) -> bool {
    let members = match element {
        Value::Null => return true,
        Value::Object(m) => m,
        _ => return false,
    };
    let mut ok = true;
    for (key, value) in members {
        match (field_index(&["id", "position", "category_id"], &key), value) {
            (None, _) => {}
            (Some(2), Value::Null) => item.category_id = None,
            (Some(_), Value::Null) => {}
            (Some(0), Value::Str(s)) => item.id = s,
            (Some(1), Value::Num(n)) => match go_int(&n) {
                Some(v) => item.position = v,
                None => ok = false,
            },
            (Some(2), Value::Str(s)) => item.category_id = Some(s),
            (Some(_), _) => ok = false,
        }
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tools/positions-vectors.go: the reorder handlers' Decode.
    #[test]
    fn position_updates_decode_like_go() {
        let vectors = include_str!("../../tests/positions_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = hex::decode(f[0]).unwrap();
            let got = decode(&body);
            assert_eq!(got.is_some(), f[1] == "ok", "{line}");
            if let Some(items) = got {
                let shown: Vec<String> = items
                    .iter()
                    .map(|i| {
                        format!(
                            "{}:{}:{}",
                            hex::encode(&i.id),
                            i.position,
                            i.category_id
                                .as_deref()
                                .map_or("nil".to_string(), hex::encode)
                        )
                    })
                    .collect();
                assert_eq!(shown.join(","), f.get(2).copied().unwrap_or(""), "{line}");
            }
            n += 1;
        }
        assert!(n > 40, "{n}");
    }

    /// tools/roleids-vectors.go: ModifyRoles' Decode.
    #[test]
    fn role_ids_decode_like_go() {
        let vectors = include_str!("../../tests/roleids_go_vectors.txt");
        let mut n = 0;
        for line in vectors.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let body = hex::decode(f[0]).unwrap();
            let got = decode_role_ids(&body);
            assert_eq!(got.is_some(), f[1] == "ok", "{line}");
            if let Some(ids) = got {
                assert_eq!(ids.len().to_string(), f[2], "{line}");
                let shown: Vec<String> = ids.iter().map(hex::encode).collect();
                assert_eq!(shown.join(","), f.get(3).copied().unwrap_or(""), "{line}");
            }
            n += 1;
        }
        assert!(n > 40, "{n}");
    }
}
