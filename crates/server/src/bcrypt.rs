//! bcrypt exactly as golang.org/x/crypto/bcrypt v0.60.0 does it, ported from
//! that package and its blowfish dependency (Copyright 2010 The Go Authors,
//! BSD-3-Clause; see LICENSE-GO-CRYPTO). Stored password hashes must verify
//! identically across the Go and Rust servers, including the edge cases:
//!
//! - hashing refuses passwords over 72 bytes (ErrPasswordTooLong);
//! - comparing does not, and only the first 72 bytes of the key take effect;
//! - new hashes are `$2a$`, cost below 4 becomes 10;
//! - comparison re-encodes the stored hash and compares in constant time.

use crate::blowfish_tables::{P, S0, S1, S2, S3};
use base64::Engine;
use base64::alphabet::Alphabet;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use subtle::ConstantTimeEq;

pub const MIN_COST: u32 = 4;
pub const MAX_COST: u32 = 31;
pub const DEFAULT_COST: u32 = 10;
const ENCODED_SALT_SIZE: usize = 22;
const ENCODED_HASH_SIZE: usize = 31;
const MIN_HASH_SIZE: usize = 59;
const MAGIC: &[u8; 24] = b"OrpheanBeholderScryDoubt";

#[derive(Debug, PartialEq, Eq)]
pub enum BcryptError {
    PasswordTooLong,
    Mismatched,
    HashTooShort,
    InvalidPrefix,
    VersionTooNew,
    InvalidCost,
    Malformed,
}

/// Go's text of what hashing a password can fail with; the rest is never
/// shown.
impl std::fmt::Display for BcryptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::PasswordTooLong => f.write_str("bcrypt: password length exceeds 72 bytes"),
            other => write!(f, "crypto/bcrypt: {other:?}"),
        }
    }
}

fn engine() -> GeneralPurpose {
    let alphabet =
        Alphabet::new("./ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789")
            .expect("bcrypt alphabet");
    // Go's base64.NewEncoding is padded and strict about trailing bits only
    // when Strict() is set; it is not here, so non-canonical trailing bits pass.
    GeneralPurpose::new(
        &alphabet,
        GeneralPurposeConfig::new()
            .with_encode_padding(false)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    )
}

struct Cipher {
    p: [u32; 18],
    s: [[u32; 256]; 4],
}

impl Cipher {
    fn new() -> Box<Cipher> {
        Box::new(Cipher {
            p: P,
            s: [S0, S1, S2, S3],
        })
    }

    #[inline(always)]
    fn f(&self, x: u32) -> u32 {
        (self.s[0][(x >> 24) as usize].wrapping_add(self.s[1][((x >> 16) & 0xff) as usize])
            ^ self.s[2][((x >> 8) & 0xff) as usize])
            .wrapping_add(self.s[3][(x & 0xff) as usize])
    }

    fn encrypt_block(&self, l: u32, r: u32) -> (u32, u32) {
        let (mut xl, mut xr) = (l, r);
        xl ^= self.p[0];
        let mut i = 1;
        while i < 17 {
            xr ^= self.f(xl) ^ self.p[i];
            xl ^= self.f(xr) ^ self.p[i + 1];
            i += 2;
        }
        xr ^= self.p[17];
        (xr, xl)
    }

    fn refill(&mut self, mut next: impl FnMut() -> (u32, u32)) {
        let (mut l, mut r) = (0u32, 0u32);
        for i in (0..18).step_by(2) {
            let (a, b) = next();
            (l, r) = self.encrypt_block(l ^ a, r ^ b);
            self.p[i] = l;
            self.p[i + 1] = r;
        }
        for box_index in 0..4 {
            for i in (0..256).step_by(2) {
                let (a, b) = next();
                (l, r) = self.encrypt_block(l ^ a, r ^ b);
                self.s[box_index][i] = l;
                self.s[box_index][i + 1] = r;
            }
        }
    }

    fn xor_key(&mut self, key: &[u8]) {
        let mut j = 0;
        for i in 0..18 {
            self.p[i] ^= next_word(key, &mut j);
        }
    }

    /// blowfish.ExpandKey
    fn expand_key(&mut self, key: &[u8]) {
        self.xor_key(key);
        self.refill(|| (0, 0));
    }

    /// blowfish expandKeyWithSalt
    fn expand_key_with_salt(&mut self, key: &[u8], salt: &[u8]) {
        self.xor_key(key);
        let mut j = 0;
        self.refill(|| {
            let a = next_word(salt, &mut j);
            (a, next_word(salt, &mut j))
        });
    }
}

fn next_word(b: &[u8], pos: &mut usize) -> u32 {
    let mut w = 0u32;
    for _ in 0..4 {
        w = (w << 8) | b[*pos] as u32;
        *pos += 1;
        if *pos >= b.len() {
            *pos = 0;
        }
    }
    w
}

fn raw_hash(password: &[u8], cost: u32, encoded_salt: &[u8]) -> Result<String, BcryptError> {
    let salt = engine()
        .decode(encoded_salt)
        .map_err(|_| BcryptError::Malformed)?;
    let mut key = password.to_vec();
    key.push(0);
    let mut c = Cipher::new();
    if salt.is_empty() {
        // NewSaltedCipher falls back to NewCipher, which caps the key at 56 bytes.
        if key.len() > 56 {
            return Err(BcryptError::Malformed);
        }
        c.expand_key(&key);
    } else {
        c.expand_key_with_salt(&key, &salt);
    }
    let rounds: u64 = 1u64 << cost;
    for _ in 0..rounds {
        c.expand_key(&key);
        if !salt.is_empty() {
            c.expand_key(&salt);
        }
    }
    let mut data = *MAGIC;
    for block in data.as_chunks_mut::<8>().0 {
        let mut l = u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
        let mut r = u32::from_be_bytes([block[4], block[5], block[6], block[7]]);
        for _ in 0..64 {
            (l, r) = c.encrypt_block(l, r);
        }
        block[..4].copy_from_slice(&l.to_be_bytes());
        block[4..].copy_from_slice(&r.to_be_bytes());
    }
    Ok(engine().encode(&data[..23]))
}

struct Hashed {
    hash: Vec<u8>,
    salt: Vec<u8>,
    cost: u32,
    major: u8,
    minor: u8,
}

impl Hashed {
    /// hashed.Hash: a 60-byte buffer; minor omitted when zero.
    fn encode(&self) -> Vec<u8> {
        let mut out = vec![b'$', self.major];
        if self.minor != 0 {
            out.push(self.minor);
        }
        out.push(b'$');
        out.extend_from_slice(format!("{:02}", self.cost).as_bytes());
        out.push(b'$');
        let mut salt = self.salt.clone();
        salt.resize(ENCODED_SALT_SIZE, 0);
        out.extend_from_slice(&salt);
        let mut hash = self.hash.clone();
        hash.resize(ENCODED_HASH_SIZE, 0);
        out.extend_from_slice(&hash);
        out.truncate(60);
        out
    }

    fn decode(stored: &[u8]) -> Result<Hashed, BcryptError> {
        if stored.len() < MIN_HASH_SIZE {
            return Err(BcryptError::HashTooShort);
        }
        if stored[0] != b'$' {
            return Err(BcryptError::InvalidPrefix);
        }
        if stored[1] > b'2' {
            return Err(BcryptError::VersionTooNew);
        }
        let major = stored[1];
        let (minor, mut n) = if stored[2] != b'$' {
            (stored[2], 4)
        } else {
            (0, 3)
        };
        let cost = parse_go_atoi(&stored[n..n + 2]).ok_or(BcryptError::Malformed)?;
        if !(MIN_COST as i64..=MAX_COST as i64).contains(&cost) {
            return Err(BcryptError::InvalidCost);
        }
        n += 3;
        let salt = stored[n..n + ENCODED_SALT_SIZE].to_vec();
        let hash = stored[n + ENCODED_SALT_SIZE..].to_vec();
        Ok(Hashed {
            hash,
            salt,
            cost: cost as u32,
            major,
            minor,
        })
    }
}

/// strconv.Atoi on two bytes: an optional sign and digits.
fn parse_go_atoi(b: &[u8]) -> Option<i64> {
    std::str::from_utf8(b).ok()?.parse::<i64>().ok()
}

/// bcrypt.GenerateFromPassword with a caller-supplied 16-byte salt source.
pub fn hash_with_salt(password: &[u8], cost: u32, salt16: [u8; 16]) -> Result<String, BcryptError> {
    if password.len() > 72 {
        return Err(BcryptError::PasswordTooLong);
    }
    let cost = if cost < MIN_COST { DEFAULT_COST } else { cost };
    if cost > MAX_COST {
        return Err(BcryptError::InvalidCost);
    }
    let salt = engine().encode(salt16).into_bytes();
    let hash = raw_hash(password, cost, &salt)?.into_bytes();
    let p = Hashed {
        hash,
        salt,
        cost,
        major: b'2',
        minor: b'a',
    };
    Ok(String::from_utf8(p.encode()).expect("ascii"))
}

/// bcrypt.GenerateFromPassword.
pub fn hash(password: &[u8], cost: u32) -> Result<String, BcryptError> {
    let mut salt = [0u8; 16];
    getrandom_fill(&mut salt);
    hash_with_salt(password, cost, salt)
}

fn getrandom_fill(buf: &mut [u8]) {
    getrandom::fill(buf).expect("OS random generator");
}

/// bcrypt.CompareHashAndPassword.
pub fn verify(stored: &[u8], password: &[u8]) -> Result<(), BcryptError> {
    let p = Hashed::decode(stored)?;
    let other = raw_hash(password, p.cost, &p.salt)?.into_bytes();
    let other = Hashed {
        hash: other,
        salt: p.salt.clone(),
        cost: p.cost,
        major: p.major,
        minor: p.minor,
    };
    if bool::from(p.encode().ct_eq(&other.encode())) {
        Ok(())
    } else {
        Err(BcryptError::Mismatched)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Produced by Go's golang.org/x/crypto/bcrypt v0.60.0 (tools/bcrypt-vectors.go).
    const GO_VECTORS: &str = include_str!("../tests/bcrypt_go_vectors.txt");

    #[test]
    fn matches_go_hashes() {
        let mut checked = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let mut parts = line.split('\t');
            let (kind, password_hex, a, b) = (
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap(),
                parts.next().unwrap_or(""),
            );
            let password = hex::decode(password_hex).unwrap();
            match kind {
                // salt16 hex, cost, expected hash
                "gen" => {
                    let salt: [u8; 16] = hex::decode(a).unwrap().try_into().unwrap();
                    let (cost, want) = b.split_once(' ').unwrap();
                    assert_eq!(
                        hash_with_salt(&password, cost.parse().unwrap(), salt).unwrap(),
                        want,
                        "{line}"
                    );
                }
                // stored hash, "ok" or the Go error
                "cmp" => {
                    let got = verify(a.as_bytes(), &password);
                    assert_eq!(got.is_ok(), b == "ok", "{line}: {got:?}");
                }
                _ => panic!("bad vector {line}"),
            }
            checked += 1;
        }
        assert!(checked > 10);
    }

    #[test]
    fn refuses_long_passwords_only_when_hashing() {
        assert_eq!(
            hash_with_salt(&[b'a'; 73], 4, [0; 16]),
            Err(BcryptError::PasswordTooLong)
        );
        let h = hash_with_salt(&[b'a'; 72], 4, [7; 16]).unwrap();
        assert!(
            verify(h.as_bytes(), &[b'a'; 80]).is_ok(),
            "bytes past 72 are ignored"
        );
        assert!(hash(b"pw", 4).unwrap().starts_with("$2a$04$"));
    }
}
