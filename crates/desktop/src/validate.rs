//! Checks on renderer input. Port of electron/ipc-input-validation.ts; the
//! messages are kept, so a client that shows or logs them sees no change.
use serde_json::Value;

/// JavaScript's `typeof` for a value that arrived as JSON.
pub fn type_of(value: &Value) -> &'static str {
    match value {
        Value::String(_) => "string",
        Value::Number(_) => "number",
        Value::Bool(_) => "boolean",
        Value::Null | Value::Array(_) | Value::Object(_) => "object",
    }
}

/// `max` counts UTF-16 units, as `String.length` does.
pub fn string<'a>(value: &'a Value, name: &str, max: usize) -> Result<&'a str, String> {
    let Value::String(text) = value else {
        return Err(format!("{name} must be a string, got {}", type_of(value)));
    };
    if text.encode_utf16().count() > max {
        return Err(format!("{name} exceeds max length {max}"));
    }
    Ok(text)
}

pub fn finite_number(value: &Value, name: &str, min: f64, max: f64) -> Result<f64, String> {
    let number = value
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| format!("{name} must be a finite number"))?;
    if number < min || number > max {
        return Err(format!("{name} must be in [{min}, {max}]"));
    }
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn strings() {
        assert_eq!(string(&json!("abc"), "x", 3), Ok("abc"));
        assert_eq!(
            string(&json!("abcd"), "x", 3).unwrap_err(),
            "x exceeds max length 3"
        );
        // One emoji is two UTF-16 units.
        assert!(string(&json!("😀"), "x", 1).is_err());
        assert_eq!(
            string(&json!(5), "x", 3).unwrap_err(),
            "x must be a string, got number"
        );
        assert_eq!(
            string(&json!(null), "x", 3).unwrap_err(),
            "x must be a string, got object"
        );
    }

    #[test]
    fn numbers() {
        assert_eq!(finite_number(&json!(5), "n", 0.0, 9.0), Ok(5.0));
        assert_eq!(
            finite_number(&json!(10), "n", 0.0, 9.0).unwrap_err(),
            "n must be in [0, 9]"
        );
        assert_eq!(
            finite_number(&json!(-1), "n", 0.0, 9.0).unwrap_err(),
            "n must be in [0, 9]"
        );
        assert_eq!(
            finite_number(&json!("5"), "n", 0.0, 9.0).unwrap_err(),
            "n must be a finite number"
        );
        assert!(finite_number(&json!(null), "n", 0.0, 9.0).is_err());
    }
}
