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
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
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

/// models.TokenClaims as golang-jwt encodes it: the HiChat fields, then the
/// embedded RegisteredClaims HiChat sets (iss, exp, iat), each omitted when
/// empty except `user_id` and `username`. Decoding is as lenient as Go's:
/// missing or null fields become zero values, NumericDate accepts fractions.
#[derive(Debug, Default, PartialEq, serde::Deserialize, Serialize)]
pub struct TokenClaims {
    #[serde(
        default,
        rename = "sid",
        skip_serializing_if = "String::is_empty",
        deserialize_with = "go_string"
    )]
    pub session_id: String,
    #[serde(default, deserialize_with = "go_string")]
    pub user_id: String,
    #[serde(default, deserialize_with = "go_string")]
    pub username: String,
    #[serde(
        default,
        rename = "tv",
        skip_serializing_if = "is_zero",
        deserialize_with = "go_int"
    )]
    pub token_version: i64,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "go_string"
    )]
    pub scope: String,
    #[serde(
        default,
        skip_serializing_if = "String::is_empty",
        deserialize_with = "go_string"
    )]
    pub iss: String,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "numeric_date"
    )]
    pub exp: Option<i64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "numeric_date"
    )]
    pub iat: Option<i64>,
}

/// The issuer the Go server writes into every token.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used when login and refresh are ported")
)]
pub const ISSUER: &str = "mqvi";

fn is_zero(v: &i64) -> bool {
    *v == 0
}

fn go_string<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

fn go_int<'de, D: serde::Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    Ok(Option::<i64>::deserialize(d)?.unwrap_or_default())
}

fn numeric_date<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Ok(Option::<f64>::deserialize(d)?.map(|v| v.floor() as i64))
}

/// Signs claims with HS256 (the Go server's SigningMethodHS256): header
/// `{"alg":"HS256","typ":"JWT"}`, payload as json.Marshal writes it.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used as the auth and domain handlers are ported")
)]
pub fn sign_hs256<C: Serialize>(claims: &C, key: &[u8]) -> String {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let json = crate::goresp::go_escape(serde_json::to_string(claims).expect("claims serialize"));
    let payload = URL_SAFE_NO_PAD.encode(json);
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

    /// Tokens signed by golang-jwt through models.TokenClaims (tools/jwt-vectors.go).
    const GO_VECTORS: &str = include_str!("../tests/jwt_go_vectors.txt");

    #[test]
    fn signs_byte_identical_to_go() {
        let secret = b"hichat-playwright-e2e-secret-key-not-for-production-use";
        let mut n = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            let claims = TokenClaims {
                session_id: f[0].into(),
                user_id: f[1].into(),
                username: f[2].into(),
                token_version: f[3].parse().unwrap(),
                scope: f[4].into(),
                iss: ISSUER.into(),
                exp: Some(1_800_000_900),
                iat: Some(1_800_000_000),
            };
            assert_eq!(sign_hs256(&claims, secret), f[5], "{line}");
            assert_eq!(
                parse::<TokenClaims>(f[5], secret, 1_800_000_899.0).unwrap(),
                claims
            );
            n += 1;
        }
        assert_eq!(n, 4);
    }

    #[test]
    fn decodes_as_leniently_as_go() {
        let key = b"k";
        let token = sign_hs256(&json!({"user_id": null, "tv": null, "exp": 2000.5}), key);
        let c: TokenClaims = parse(&token, key, 1.0).unwrap();
        assert_eq!(
            (
                c.user_id.as_str(),
                c.username.as_str(),
                c.token_version,
                c.exp
            ),
            ("", "", 0, Some(2000))
        );
        let token = sign_hs256(&json!({"tv": 1.5}), key);
        assert!(
            parse::<TokenClaims>(&token, key, 1.0).is_err(),
            "Go cannot put 1.5 into an int"
        );
    }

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
