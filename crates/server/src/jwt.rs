//! HMAC JWTs with golang-jwt/jwt v5 semantics, as the Go server uses them
//! (services/auth_service.go ValidateAccessToken):
//!
//! - any HMAC algorithm (HS256/384/512) is accepted, anything else rejected;
//! - `exp` and `nbf` are checked with zero leeway when present; neither is
//!   required, and `iat` is not checked;
//! - segments are unpadded base64url.

use crate::gojson::{Members, Step, Value, fold, go_int, parse_document};
use base64::engine::general_purpose::{GeneralPurpose, NO_PAD, URL_SAFE_NO_PAD};
use base64::{Engine, alphabet};
use hmac::{Hmac, KeyInit, Mac};
use serde::Serialize;
use sha2::{Sha256, Sha384, Sha512};

#[derive(Debug, PartialEq, Eq)]
pub struct Invalid;

/// Parser.DecodeSegment: base64.RawURLEncoding, which skips line breaks and
/// does not look at the bits left over in the last character.
fn segment(text: &str) -> Option<Vec<u8>> {
    const RAW_URL: GeneralPurpose = GeneralPurpose::new(
        &alphabet::URL_SAFE,
        NO_PAD.with_decode_allow_trailing_bits(true),
    );
    if text.contains(['\r', '\n']) {
        return RAW_URL.decode(text.replace(['\r', '\n'], "")).ok();
    }
    RAW_URL.decode(text).ok()
}

/// A token as Parser.ParseUnverified leaves it.
pub struct Token {
    pub alg: String,
    pub claims: Members,
    signing_input: String,
    signature: Vec<u8>,
}

/// The algorithms golang-jwt registers.
const ALGORITHMS: [&str; 14] = [
    "HS256", "HS384", "HS512", "RS256", "RS384", "RS512", "ES256", "ES384", "ES512", "PS256",
    "PS384", "PS512", "EdDSA", "none",
];

/// Parser.ParseUnverified, but for the types of the claims.
pub fn read(raw: &str) -> Option<Token> {
    let mut parts = raw.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    // The header is a map[string]any: any number in it has to be a float64.
    let header = parse_document(&segment(h)?)?;
    let overflows = |step| matches!(step, Step::Num(n) if float(n).is_none());
    if header.steps().any(overflows) {
        return None;
    }
    let Value::Object(header) = header else {
        return None;
    };
    let alg = match &header.iter().rfind(|(k, _)| k == "alg")?.1 {
        Value::Str(alg) if ALGORITHMS.contains(&alg.as_str()) => alg.clone(),
        _ => return None,
    };
    let claims = match parse_document(&segment(p)?)? {
        Value::Object(claims) => claims,
        Value::Null => Members::default(),
        _ => return None,
    };
    Some(Token {
        alg,
        claims,
        signing_input: raw[..h.len() + 1 + p.len()].to_string(),
        signature: segment(s)?,
    })
}

impl Token {
    /// Whether an HMAC with `key` signed it; no other method is known here.
    pub fn signed_with(&self, key: &[u8]) -> bool {
        macro_rules! check {
            ($hash:ty) => {{
                let Ok(mut mac) = <Hmac<$hash> as KeyInit>::new_from_slice(key) else {
                    return false;
                };
                mac.update(self.signing_input.as_bytes());
                mac.verify_slice(&self.signature).is_ok()
            }};
        }
        match self.alg.as_str() {
            "HS256" => check!(Sha256),
            "HS384" => check!(Sha384),
            "HS512" => check!(Sha512),
            _ => false,
        }
    }
}

/// The values that fill the claim `name`, in turn: Go's struct fields match
/// without regard to case, and a later member writes over an earlier one.
fn claim<'a>(claims: &'a Members, name: &'a str) -> impl Iterator<Item = &'a Value> {
    claims
        .iter()
        .filter(move |(k, _)| k == name || fold(k) == fold(name))
        .map(|(_, v)| v)
}

/// A string claim, empty if there is none; None if it has another type.
pub fn string(claims: &Members, name: &str) -> Option<String> {
    let mut out = "";
    for v in claim(claims, name) {
        match v {
            Value::Null => {}
            Value::Str(s) => out = s,
            _ => return None,
        }
    }
    Some(out.to_string())
}

fn int(claims: &Members, name: &str) -> Option<i64> {
    let mut out = 0;
    for v in claim(claims, name) {
        match v {
            Value::Null => {}
            Value::Num(n) => out = go_int(n)?,
            _ => return None,
        }
    }
    Some(out)
}

/// strconv.ParseFloat of a JSON number: out of range is an error.
fn float(n: &str) -> Option<f64> {
    n.parse::<f64>().ok().filter(|f| f.is_finite())
}

/// A *jwt.NumericDate: seconds, a fraction cut off downwards. A json.Number
/// may stand in quotes.
fn date(claims: &Members, name: &str) -> Option<Option<i64>> {
    let mut out = None;
    for v in claim(claims, name) {
        out = match v {
            Value::Null => None,
            Value::Num(n) => Some(float(n)?),
            Value::Str(s) => match parse_document(s.as_bytes())? {
                Value::Num(n) if n.len() == s.len() => Some(float(&n)?),
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(out.map(|f| {
        // int64(f) of a float64 out of range is the lowest one on amd64.
        const END: f64 = 9_223_372_036_854_775_808.0;
        let f = f.floor();
        if (-END..END).contains(&f) {
            f as i64
        } else {
            i64::MIN
        }
    }))
}

/// time.Time keeps seconds from the year 1, so the last of them wrap around.
fn instant(unix: i64) -> i64 {
    unix.wrapping_add(62_135_596_800)
}

/// jwt.RegisteredClaims; `aud` and `sub` are only checked for their types.
pub struct Registered {
    pub iss: String,
    pub exp: Option<i64>,
    pub nbf: Option<i64>,
    pub iat: Option<i64>,
}

pub fn registered(claims: &Members) -> Option<Registered> {
    string(claims, "sub")?;
    string(claims, "jti")?;
    for aud in claim(claims, "aud") {
        match aud {
            Value::Null | Value::Str(_) => {}
            Value::Array(all) if all.iter().all(|v| matches!(v, Value::Str(_))) => {}
            _ => return None,
        }
    }
    Some(Registered {
        iss: string(claims, "iss")?,
        exp: date(claims, "exp")?,
        nbf: date(claims, "nbf")?,
        iat: date(claims, "iat")?,
    })
}

impl Registered {
    /// Validator: now < exp + leeway and now >= nbf - leeway, for those there
    /// are. Dates are whole seconds, so the fraction of now does not matter.
    pub fn in_time(&self, now: i64, leeway: i64) -> bool {
        let now = instant(now);
        self.exp
            .is_none_or(|t| now < instant(t).saturating_add(leeway))
            && self
                .nbf
                .is_none_or(|t| now >= instant(t).saturating_sub(leeway))
    }
}

/// Verifies an access token with `key` at `now` and decodes its claims.
pub fn parse(token: &str, key: &[u8], now: i64) -> Result<TokenClaims, Invalid> {
    let token = read(token).ok_or(Invalid)?;
    if !token.signed_with(key) {
        return Err(Invalid);
    }
    let claims = TokenClaims::of(&token.claims).ok_or(Invalid)?;
    let registered = registered(&token.claims).ok_or(Invalid)?;
    if !registered.in_time(now, 0) {
        return Err(Invalid);
    }
    Ok(TokenClaims {
        iss: registered.iss,
        exp: registered.exp,
        iat: registered.iat,
        ..claims
    })
}

/// models.TokenClaims as golang-jwt encodes it: the HiChat fields, then the
/// embedded RegisteredClaims HiChat sets (iss, exp, iat), each omitted when
/// empty except `user_id` and `username`.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct TokenClaims {
    #[serde(rename = "sid", skip_serializing_if = "String::is_empty")]
    pub session_id: String,
    pub user_id: String,
    pub username: String,
    #[serde(rename = "tv", skip_serializing_if = "is_zero")]
    pub token_version: i64,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub scope: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub iss: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exp: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iat: Option<i64>,
}

/// The issuer the Go server writes into every token.
pub const ISSUER: &str = "mqvi";

fn is_zero(v: &i64) -> bool {
    *v == 0
}

impl TokenClaims {
    /// The fields of TokenClaims itself.
    fn of(claims: &Members) -> Option<TokenClaims> {
        Some(TokenClaims {
            session_id: string(claims, "sid")?,
            user_id: string(claims, "user_id")?,
            username: string(claims, "username")?,
            token_version: int(claims, "tv")?,
            scope: string(claims, "scope")?,
            ..TokenClaims::default()
        })
    }
}

/// Signs claims with HS256 (the Go server's SigningMethodHS256): header
/// `{"alg":"HS256","typ":"JWT"}`, payload as json.Marshal writes it.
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
pub(crate) mod tests {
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
            assert_eq!(parse(f[5], secret, 1_800_000_899).unwrap(), claims);
            n += 1;
        }
        assert_eq!(n, 4);
    }

    /// The lines of one kind that tools/jwt-claims-vectors.go wrote.
    pub(crate) fn claims_vectors(kind: &str) -> Vec<Vec<String>> {
        include_str!("../tests/jwt_claims_go_vectors.txt")
            .lines()
            .map(|l| l.split('\t').map(String::from).collect::<Vec<_>>())
            .filter(|f| f[0] == kind)
            .collect()
    }

    /// sign() there: "@200@" is 200 arrays, and the key "k".
    pub(crate) fn signed(header: &str, claims: &str) -> String {
        let part = |text: &str| {
            let mut out = String::new();
            for (i, piece) in text.split('@').enumerate() {
                match piece.parse() {
                    Ok(n) if i % 2 == 1 => out += &("[".repeat(n) + &"]".repeat(n)),
                    _ => out += piece,
                }
            }
            URL_SAFE_NO_PAD.encode(out)
        };
        let input = format!("{}.{}", part(header), part(claims));
        macro_rules! mac {
            ($hash:ty) => {{
                let mut mac = <Hmac<$hash> as KeyInit>::new_from_slice(b"k").unwrap();
                mac.update(input.as_bytes());
                URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes())
            }};
        }
        let signature = if header.contains("HS512") {
            mac!(Sha512)
        } else {
            mac!(Sha256)
        };
        format!("{input}.{signature}")
    }

    #[test]
    fn reads_claims_like_go() {
        let mut n = 0;
        for f in claims_vectors("access") {
            let date = |d: Option<i64>| d.map_or("nil".into(), |d| d.to_string());
            let got = match parse(&signed(&f[1], &f[2]), b"k", 1_900_000_000) {
                Err(Invalid) => "refused".into(),
                Ok(c) => format!(
                    "ok\t{}\t{:?}\t{}\t{}\t{}\t{}\t{}\t{}",
                    c.session_id,
                    c.user_id,
                    c.username,
                    c.token_version,
                    c.scope,
                    c.iss,
                    date(c.exp),
                    date(c.iat)
                ),
            };
            assert_eq!(got, f[3..].join("\t"), "{} {}", f[1], f[2]);
            n += 1;
        }
        assert_eq!(n, 155);
        for f in claims_vectors("segment") {
            let text: String = serde_json::from_str(&f[1].replace("\\x00", "\\u0000")).unwrap();
            let got = segment(&text).map_or("refused".into(), hex::encode);
            assert_eq!(got, f[2], "{}", f[1]);
        }
    }

    #[test]
    fn rejections() {
        let key = b"secret";
        let token = sign_hs256(&json!({"user_id": "u", "exp": 2000}), key);
        assert_eq!(parse(&token, key, 1999).unwrap().user_id, "u");
        assert_eq!(parse(&token, key, 2000), Err(Invalid), "zero leeway at exp");
        assert_eq!(parse(&token, b"other", 1), Err(Invalid));
        assert_eq!(parse(&format!("{token}x"), key, 1), Err(Invalid));
        assert_eq!(parse(&format!("{token}."), key, 1), Err(Invalid));
        assert_eq!(parse("not-a-jwt", key, 1), Err(Invalid));
    }
}
