//! server/pkg/crypto, byte for byte: stored secrets and MFA codes written by
//! one server must be readable by the other.
//!
//! - secrets: AES-256-GCM, a random 12-byte nonce prefixed to the sealed text,
//!   standard padded base64;
//! - E2EE backup HMAC: HKDF-SHA256 key, length-prefixed fields, base64;
//! - TOTP: RFC 6238 HMAC-SHA1 over an unpadded base32 secret of at least 20 bytes,
//!   accepting the current, previous and next 30-second step.

use aes_gcm::aead::Aead;
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use hkdf::Hkdf;
use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;
use sha2::Sha256;
use subtle::ConstantTimeEq;

/// base64.StdEncoding: padding required, non-zero trailing bits tolerated,
/// CR and LF ignored by the decoder.
fn std_b64() -> GeneralPurpose {
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
            .with_decode_allow_trailing_bits(true),
    )
}

fn go_b64_decode(s: &str) -> Option<Vec<u8>> {
    let cleaned: String = s.chars().filter(|c| *c != '\r' && *c != '\n').collect();
    std_b64().decode(cleaned).ok()
}

/// The offset in base64.CorruptInputError for an input that
/// [`go_b64_decode`] refuses (Encoding.decodeQuantum, base64.go:307-398).
fn go_b64_corrupt_at(src: &[u8]) -> usize {
    let newlines = |mut si: usize| {
        while matches!(src.get(si), Some(b'\n' | b'\r')) {
            si += 1;
        }
        si
    };
    let (mut si, mut j) = (0, 0);
    loop {
        let Some(c) = src.get(si) else {
            return si - j;
        };
        si += 1;
        match c {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' => j = (j + 1) % 4,
            b'\n' | b'\r' => {}
            b'=' if j == 2 => {
                si = newlines(si);
                return match src.get(si) {
                    None => src.len(),
                    Some(b'=') => newlines(si + 1),
                    Some(_) => si - 1,
                };
            }
            b'=' if j == 3 => return newlines(si),
            _ => return si - 1,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct CryptoError(pub &'static str);

/// crypto.DeriveKey: exactly 64 hex characters.
pub fn derive_key(hex_key: &str) -> Result<[u8; 32], CryptoError> {
    let bytes = decode_hex(hex_key).ok_or(CryptoError("invalid hex key"))?;
    bytes
        .try_into()
        .map_err(|_| CryptoError("key must be exactly 32 bytes (64 hex chars)"))
}

/// encoding/hex.DecodeString: either case, even length.
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

pub fn seal_with_nonce(plaintext: &[u8], key: &[u8; 32], nonce: [u8; 12]) -> String {
    let cipher = Aes256Gcm::new(key.into());
    let sealed = cipher
        .encrypt(&Nonce::from(nonce), plaintext)
        .expect("AES-GCM seal");
    let mut out = nonce.to_vec();
    out.extend_from_slice(&sealed);
    std_b64().encode(out)
}

/// crypto.Encrypt.
pub fn encrypt(plaintext: &str, key: &[u8; 32]) -> String {
    let mut nonce = [0u8; 12];
    getrandom::fill(&mut nonce).expect("OS random generator");
    seal_with_nonce(plaintext.as_bytes(), key, nonce)
}

/// crypto.Decrypt, with its error texts. Go returns the bytes as a string
/// without UTF-8 checks.
pub fn decrypt(encoded: &str, key: &[u8; 32]) -> Result<Vec<u8>, String> {
    let data = go_b64_decode(encoded).ok_or_else(|| {
        format!(
            "base64 decode: illegal base64 data at input byte {}",
            go_b64_corrupt_at(encoded.as_bytes())
        )
    })?;
    if data.len() < 12 {
        return Err("ciphertext too short".to_string());
    }
    let (nonce, sealed) = data.split_at(12);
    let nonce: [u8; 12] = nonce.try_into().expect("12 bytes");
    Aes256Gcm::new(key.into())
        .decrypt(&Nonce::from(nonce), sealed)
        .map_err(|_| {
            "gcm.Open (decryption failed — wrong key or corrupted data): \
             cipher: message authentication failed"
                .to_string()
        })
}

/// crypto.DeriveBackupHMACKey.
pub fn derive_backup_hmac_key(master: &[u8]) -> [u8; 32] {
    let mut key = [0u8; 32];
    Hkdf::<Sha256>::new(None, master)
        .expand(b"hichat-e2ee-backup-hmac-v1", &mut key)
        .expect("32 bytes is a valid HKDF length");
    key
}

fn write_field(mac: &mut Hmac<Sha256>, b: &[u8]) {
    mac.update(&(b.len() as u64).to_be_bytes());
    mac.update(b);
}

/// crypto.BackupHMAC.
pub fn backup_hmac(
    key: &[u8],
    user_id: &str,
    version: i64,
    algorithm: &str,
    encrypted_data: &str,
    nonce: &str,
    salt: &str,
) -> String {
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any key length");
    write_field(&mut mac, user_id.as_bytes());
    mac.update(&(version.max(0) as u64).to_be_bytes());
    for field in [algorithm, encrypted_data, nonce, salt] {
        write_field(&mut mac, field.as_bytes());
    }
    std_b64().encode(mac.finalize().into_bytes())
}

/// crypto.VerifyBackupHMAC.
#[allow(clippy::too_many_arguments, reason = "mirrors the Go signature")]
pub fn verify_backup_hmac(
    key: &[u8],
    expected: &str,
    user_id: &str,
    version: i64,
    algorithm: &str,
    encrypted_data: &str,
    nonce: &str,
    salt: &str,
) -> bool {
    let want = backup_hmac(
        key,
        user_id,
        version,
        algorithm,
        encrypted_data,
        nonce,
        salt,
    );
    match (go_b64_decode(expected), go_b64_decode(&want)) {
        (Some(a), Some(b)) => bool::from(a.ct_eq(&b)),
        _ => false,
    }
}

/// base32.StdEncoding.WithPadding(NoPadding).DecodeString.
fn base32_nopad(s: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let symbols: Vec<u8> = s.bytes().filter(|b| *b != b'\r' && *b != b'\n').collect();
    // Go rejects lengths that cannot come from whole bytes (1, 3 or 6 trailing symbols).
    if matches!(symbols.len() % 8, 1 | 3 | 6) {
        return None;
    }
    let mut out = Vec::with_capacity(symbols.len() * 5 / 8);
    let (mut buffer, mut bits) = (0u64, 0u32);
    for c in symbols {
        let v = ALPHABET.iter().position(|a| *a == c)? as u64;
        buffer = (buffer << 5) | v;
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// crypto.TOTP.
pub fn totp(secret: &str, step: i64, digits: u32) -> Result<String, CryptoError> {
    if step < 0 || (digits != 6 && digits != 8) {
        return Err(CryptoError("invalid TOTP parameters"));
    }
    let key = base32_nopad(secret)
        .filter(|k| k.len() >= 20)
        .ok_or(CryptoError("invalid TOTP secret"))?;
    let mut mac = <Hmac<Sha1> as KeyInit>::new_from_slice(&key).expect("any key length");
    mac.update(&(step as u64).to_be_bytes());
    let sum = mac.finalize().into_bytes();
    let offset = (sum[sum.len() - 1] & 15) as usize;
    let value = u32::from_be_bytes([
        sum[offset],
        sum[offset + 1],
        sum[offset + 2],
        sum[offset + 3],
    ]) & 0x7fff_ffff;
    let modulus = if digits == 8 { 100_000_000 } else { 1_000_000 };
    Ok(format!(
        "{:0width$}",
        value % modulus,
        width = digits as usize
    ))
}

/// crypto.MatchTOTP: returns the matched step.
pub fn match_totp(secret: &str, code: &str, unix: i64) -> Option<i64> {
    let code = code.trim_matches(|c: char| c.is_whitespace());
    if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let step = unix / 30; // Go integer division truncates toward zero
    for delta in [0, -1, 1] {
        if let Ok(candidate) = totp(secret, step + delta, 6)
            && bool::from(candidate.as_bytes().ct_eq(code.as_bytes()))
        {
            return Some(step + delta);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const GO_VECTORS: &str = include_str!("../tests/gocrypto_go_vectors.txt");

    #[test]
    fn matches_go_outputs() {
        let mut seen = 0;
        for line in GO_VECTORS.lines().filter(|l| !l.is_empty()) {
            let f: Vec<&str> = line.split('\t').collect();
            match f[0] {
                "aes-open" => {
                    let key = derive_key(f[1]).unwrap();
                    assert_eq!(
                        hex::encode(decrypt(f[2], &key).unwrap()),
                        f.get(3).copied().unwrap_or(""),
                        "{line}"
                    );
                    // Rust output opens with the same code path.
                    let pt =
                        String::from_utf8(hex::decode(f.get(3).copied().unwrap_or("")).unwrap())
                            .unwrap();
                    assert_eq!(decrypt(&encrypt(&pt, &key), &key).unwrap(), pt.as_bytes());
                }
                "aes-seal" => {
                    let key = derive_key(f[1]).unwrap();
                    let nonce: [u8; 12] = hex::decode(f[2]).unwrap().try_into().unwrap();
                    assert_eq!(
                        seal_with_nonce(&hex::decode(f[3]).unwrap(), &key, nonce),
                        f[4]
                    );
                }
                "aes-bad" => {
                    let input = String::from_utf8(hex::decode(f[1]).unwrap()).unwrap();
                    let key = std::array::from_fn(|i| i as u8);
                    assert_eq!(decrypt(&input, &key).unwrap_err(), f[2], "{input:?}");
                }
                "hmac" => {
                    let key = derive_backup_hmac_key(&hex::decode(f[1]).unwrap());
                    let version: i64 = f[2].parse().unwrap();
                    let got = backup_hmac(
                        &key,
                        "user-1",
                        version,
                        "aes-256-gcm",
                        "ZGF0YQ==",
                        "bm9uY2U=",
                        "c2FsdA==",
                    );
                    assert_eq!(got, f[3], "{line}");
                    assert!(verify_backup_hmac(
                        &key,
                        f[3],
                        "user-1",
                        version,
                        "aes-256-gcm",
                        "ZGF0YQ==",
                        "bm9uY2U=",
                        "c2FsdA=="
                    ));
                    assert!(!verify_backup_hmac(
                        &key,
                        f[3],
                        "user-2",
                        version,
                        "aes-256-gcm",
                        "ZGF0YQ==",
                        "bm9uY2U=",
                        "c2FsdA=="
                    ));
                }
                "totp" => assert_eq!(
                    totp(f[1], f[2].parse().unwrap(), f[3].parse().unwrap()).unwrap(),
                    f[4],
                    "{line}"
                ),
                "totp-bad" => assert_eq!(totp(f[1], 1, 6).is_err(), f[2] == "true", "{line}"),
                other => panic!("unknown vector {other}"),
            }
            seen += 1;
        }
        assert!(seen > 20);
    }

    #[test]
    fn totp_window_and_input_rules() {
        let secret = "JBSWY3DPEHPK3PXPJBSWY3DPEHPK3PXP";
        let now = 1_234_567_890;
        let code = totp(secret, now / 30, 6).unwrap();
        assert_eq!(
            match_totp(secret, &format!(" {code}\n"), now),
            Some(now / 30)
        );
        let prev = totp(secret, now / 30 - 1, 6).unwrap();
        assert_eq!(match_totp(secret, &prev, now), Some(now / 30 - 1));
        assert_eq!(
            match_totp(secret, &totp(secret, now / 30 - 2, 6).unwrap(), now),
            None
        );
        assert_eq!(match_totp(secret, "12345", now), None);
        assert_eq!(match_totp(secret, "12a456", now), None);
        assert!(derive_key("00").is_err());
        assert!(decrypt("AAAA", &[0; 32]).is_err());
    }
}
