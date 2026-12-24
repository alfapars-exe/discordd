//! encoding/json v1 into the device and group request structs, which hold
//! slices (`[]OTPKey`, `[]string`) besides flat fields.
//!
//! The flat-field rules are gojson's: the exact key first, then simple case
//! folding, the last duplicate wins, `null` leaves a value field alone and
//! resets a pointer, a type error still fills the other fields. A slice keeps
//! Go's backing-array reuse: a repeated key decodes into the elements the
//! earlier array left, so an element (or element field) the later array
//! omits or sets to `null` keeps its earlier value; an empty array or `null`
//! resets it. Vectors from Go itself: tools/device-decode-vectors.go.

use crate::gojson::{Value, field_index, go_int};

/// What decoding one struct value found.
pub(crate) struct Walk {
    /// No type error.
    pub ok: bool,
    /// A key matched no field (DisallowUnknownFields refuses it).
    pub unknown: bool,
}

/// Decodes a struct `value`: `set(index, value)` for every member whose key
/// names a field (false is a type error). `null` leaves the struct as it is;
/// anything but an object is a type error.
pub(crate) fn walk(
    value: Value,
    names: &[&str],
    mut set: impl FnMut(usize, Value) -> bool,
) -> Walk {
    let mut w = Walk {
        ok: true,
        unknown: false,
    };
    match value {
        Value::Null => {}
        Value::Object(members) => {
            for (key, v) in members {
                match field_index(names, &key) {
                    None => w.unknown = true,
                    Some(i) => {
                        if !set(i, v) {
                            w.ok = false;
                        }
                    }
                }
            }
        }
        _ => w.ok = false,
    }
    w
}

/// A `string` field.
pub(crate) fn str(slot: &mut String, v: Value) -> bool {
    match v {
        Value::Null => true,
        Value::Str(s) => {
            *slot = s;
            true
        }
        _ => false,
    }
}

/// A `*string` field.
pub(crate) fn opt_str(slot: &mut Option<String>, v: Value) -> bool {
    match v {
        Value::Null => {
            *slot = None;
            true
        }
        Value::Str(s) => {
            *slot = Some(s);
            true
        }
        _ => false,
    }
}

/// An `int`/`int64` field: strconv.ParseInt over the literal.
pub(crate) fn int(slot: &mut i64, v: Value) -> bool {
    match v {
        Value::Null => true,
        Value::Num(n) => match go_int(&n) {
            Some(x) => {
                *slot = x;
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// An `*int64` field.
pub(crate) fn opt_int(slot: &mut Option<i64>, v: Value) -> bool {
    match v {
        Value::Null => {
            *slot = None;
            true
        }
        Value::Num(n) => match go_int(&n) {
            Some(x) => {
                *slot = Some(x);
                true
            }
            None => false,
        },
        _ => false,
    }
}

/// A `*bool` field.
pub(crate) fn opt_bool(slot: &mut Option<bool>, v: Value) -> bool {
    match v {
        Value::Null => {
            *slot = None;
            true
        }
        Value::Bool(b) => {
            *slot = Some(b);
            true
        }
        _ => false,
    }
}

/// A slice field with its backing array as far as it was ever written.
pub(crate) struct Slice<T> {
    backing: Vec<T>,
    len: usize,
}

impl<T: Default> Slice<T> {
    pub fn new() -> Self {
        Slice {
            backing: Vec::new(),
            len: 0,
        }
    }

    /// Decodes one occurrence of the field; `elem` fills one existing element.
    pub fn set(&mut self, v: Value, mut elem: impl FnMut(&mut T, Value) -> bool) -> bool {
        match v {
            Value::Null => {
                self.backing.clear();
                self.len = 0;
                true
            }
            Value::Array(items) => {
                if items.is_empty() {
                    self.backing.clear();
                }
                self.len = 0;
                let mut ok = true;
                for item in items {
                    if self.len >= self.backing.len() {
                        self.backing.push(T::default());
                    }
                    ok &= elem(&mut self.backing[self.len], item);
                    self.len += 1;
                }
                ok
            }
            _ => false,
        }
    }

    pub fn finish(mut self) -> Vec<T> {
        self.backing.truncate(self.len);
        self.backing
    }
}

/// A `[]string` element: `null` keeps what the backing array held.
pub(crate) fn string_elem(slot: &mut String, v: Value) -> bool {
    str(slot, v)
}
