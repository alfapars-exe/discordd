//! HMAC JWTs with golang-jwt/jwt v5 semantics, as the Go server uses them
//! (services/auth_service.go ValidateAccessToken):
//!
//! - any HMAC algorithm (HS256/384/512) is accepted, anything else rejected;
//! - `exp` and `nbf` are checked with zero leeway when present; neither is
//!   required, and `iat` is not checked;
//! - segments are unpadded base64url.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use sha2::{Sha256, Sha384, Sha512};

#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;

fn verify(alg: &str, key: &[u8], signing_input: &[u8], signature: &[u8]) -> bool {
    macro_rules! check {
        ($hash:ty) => {{
            let Ok(mut mac) = <Hmac<$hash> as KeyInit>::new_from_slice(key) else {
                return false;
            };
            mac.update(signing_input);
            mac.verify_slice(signature).is_ok()
        }};
    }
    match alg {
        "HS256" => check!(Sha256),
        "HS384" => check!(Sha384),
        "HS512" => check!(Sha512),
        _ => false,
    }
}

fn numeric(v: Option<&Value>) -> Result<Option<f64>, Invalid> {
    match v {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_f64().map(Some).ok_or(Invalid),
        Some(_) => Err(Invalid),
    }
}

/// Verifies `token` with `key` at `now_unix` and decodes its claims.
pub fn parse<C: DeserializeOwned>(token: &str, key: &[u8], now_unix: f64) -> Result<C, Invalid> {
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Invalid);
    };
    let header: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(h).map_err(|_| Invalid)?)
        .map_err(|_| Invalid)?;
    let alg = header.get("alg").and_then(Value::as_str).ok_or(Invalid)?;
    let signature = URL_SAFE_NO_PAD.decode(s).map_err(|_| Invalid)?;
    if !verify(
        alg,
        key,
        &token.as_bytes()[..h.len() + 1 + p.len()],
        &signature,
    ) {
        return Err(Invalid);
    }
    let claims: Value = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(p).map_err(|_| Invalid)?)
        .map_err(|_| Invalid)?;
    if let Some(exp) = numeric(claims.get("exp"))?
        && now_unix >= exp
    {
        return Err(Invalid);
    }
    if let Some(nbf) = numeric(claims.get("nbf"))?
        && now_unix < nbf
    {
        return Err(Invalid);
    }
    serde_json::from_value(claims).map_err(|_| Invalid)
}

/// Signs claims with HS256 (the Go server's SigningMethodHS256).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used as the auth and domain handlers are ported")
)]
pub fn sign_hs256<C: Serialize>(claims: &C, key: &[u8]) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).expect("claims serialize"));
    let input = format!("{header}.{payload}");
    let mut mac =
        <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("hmac accepts any key length");
    mac.update(input.as_bytes());
    let sig = URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes());
    format!("{input}.{sig}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn round_trip_and_rejections() {
        let key = b"secret";
        let token = sign_hs256(&json!({"user_id": "u", "exp": 2000}), key);
        let claims: Value = parse(&token, key, 1999.0).unwrap();
        assert_eq!(claims["user_id"], "u");
        assert_eq!(
            parse::<Value>(&token, key, 2000.0),
            Err(Invalid),
            "zero leeway at exp"
        );
        assert_eq!(parse::<Value>(&token, b"other", 1.0), Err(Invalid));
        assert_eq!(parse::<Value>(&format!("{token}x"), key, 1.0), Err(Invalid));
        assert_eq!(parse::<Value>("not-a-jwt", key, 1.0), Err(Invalid));
        let future = sign_hs256(&json!({"nbf": 50}), key);
        assert_eq!(parse::<Value>(&future, key, 49.0), Err(Invalid));
        assert!(parse::<Value>(&future, key, 50.0).is_ok());
        // alg "none" with an empty signature is refused.
        let none = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#),
            URL_SAFE_NO_PAD.encode(b"{}")
        );
        assert_eq!(parse::<Value>(&none, key, 1.0), Err(Invalid));
    }
}
