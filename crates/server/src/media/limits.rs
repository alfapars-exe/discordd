//! The byte limits config.Load reads: UPLOAD_MAX_SIZE (cfg.Upload.MaxSize)
//! and DATA_EXPORT_MAX_ARCHIVE_BYTES / DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES
//! (cfg.DataExport). Go refuses to start on a bad value; `load` runs at
//! the top of main, where config.Load runs, and every reader (uploads,
//! messages, DMs, group DMs, media, diagnostics, the export archive) takes
//! the value from here.

use std::ffi::OsString;
use std::sync::OnceLock;

pub const DEFAULT_UPLOAD_MAX_SIZE: i64 = 26_214_400;
pub const DEFAULT_EXPORT_MAX_ARCHIVE_BYTES: i64 = 536_870_912;
pub const DEFAULT_EXPORT_MAX_TOTAL_ARCHIVE_BYTES: i64 = 2_147_483_648;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub upload_max_size: i64,
    pub export_max_archive_bytes: i64,
    pub export_max_total_archive_bytes: i64,
}

static LIMITS: OnceLock<Limits> = OnceLock::new();

/// strconv.ParseInt(s, 10, 64) with its error text.
pub fn parse_int64(s: &str) -> Result<i64, String> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let quoted = crate::social::go_quote(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!(
            "strconv.ParseInt: parsing {quoted}: invalid syntax"
        ));
    }
    s.parse::<i64>()
        .map_err(|_| format!("strconv.ParseInt: parsing {quoted}: value out of range"))
}

/// getEnv(key, fallback) through ParseInt. A value that is not UTF-8 can
/// never parse.
fn env_int(raw: Option<OsString>, fallback: i64) -> Result<i64, String> {
    match raw {
        None => Ok(fallback),
        Some(v) => match v.into_string() {
            Ok(s) => parse_int64(&s),
            Err(v) => Err(format!(
                "strconv.ParseInt: parsing {}: invalid syntax",
                quote_os(&v)
            )),
        },
    }
}

/// strconv.Quote of the value os.Getenv returns: on Unix the variable's
/// own bytes, a byte that is not UTF-8 as \xNN; on Windows Go decodes
/// UTF-16 with U+FFFD for an unpaired surrogate.
fn quote_os(v: &std::ffi::OsStr) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        crate::uploads::klipy::go_quote_bytes(v.as_bytes())
    }
    #[cfg(not(unix))]
    {
        crate::social::go_quote(&v.to_string_lossy())
    }
}

/// The three values in config.Load's order, with its error texts.
pub fn parse(get: impl Fn(&str) -> Option<OsString>) -> Result<Limits, String> {
    let upload_max_size = env_int(get("UPLOAD_MAX_SIZE"), DEFAULT_UPLOAD_MAX_SIZE)
        .map_err(|e| format!("invalid UPLOAD_MAX_SIZE: {e}"))?;
    let archive = env_int(
        get("DATA_EXPORT_MAX_ARCHIVE_BYTES"),
        DEFAULT_EXPORT_MAX_ARCHIVE_BYTES,
    );
    let export_max_archive_bytes = archive
        .ok()
        .filter(|n| *n > 0)
        .ok_or("DATA_EXPORT_MAX_ARCHIVE_BYTES must be a positive byte count")?;
    let total = env_int(
        get("DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES"),
        DEFAULT_EXPORT_MAX_TOTAL_ARCHIVE_BYTES,
    );
    let export_max_total_archive_bytes = total
        .ok()
        .filter(|n| *n > 0)
        .ok_or("DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES must be a positive byte count")?;
    Ok(Limits {
        upload_max_size,
        export_max_archive_bytes,
        export_max_total_archive_bytes,
    })
}

/// config.Load's part: Err is the text after "failed to load config".
pub fn load() -> Result<Limits, String> {
    let limits = parse(|k| std::env::var_os(k))?;
    let _ = LIMITS.set(limits);
    Ok(limits)
}

/// The loaded limits; before `load` (unit tests) the environment is read
/// again and a bad value keeps the defaults.
pub fn get() -> Limits {
    if let Some(l) = LIMITS.get() {
        return *l;
    }
    parse(|k| std::env::var_os(k)).unwrap_or(Limits {
        upload_max_size: DEFAULT_UPLOAD_MAX_SIZE,
        export_max_archive_bytes: DEFAULT_EXPORT_MAX_ARCHIVE_BYTES,
        export_max_total_archive_bytes: DEFAULT_EXPORT_MAX_TOTAL_ARCHIVE_BYTES,
    })
}

/// cfg.Upload.MaxSize.
pub fn upload_max_size() -> i64 {
    get().upload_max_size
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Result<Limits, String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        parse(move |k| {
            pairs
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| OsString::from(v))
        })
    }

    #[test]
    fn parses_like_config_load() {
        let d = with(&[]).unwrap();
        assert_eq!(d.upload_max_size, DEFAULT_UPLOAD_MAX_SIZE);
        assert_eq!(d.export_max_total_archive_bytes, 2 << 30);
        assert_eq!(
            with(&[("UPLOAD_MAX_SIZE", "+5")]).unwrap().upload_max_size,
            5
        );
        assert_eq!(
            with(&[("UPLOAD_MAX_SIZE", "-5")]).unwrap().upload_max_size,
            -5
        );
        assert_eq!(
            with(&[("UPLOAD_MAX_SIZE", "")]).unwrap_err(),
            "invalid UPLOAD_MAX_SIZE: strconv.ParseInt: parsing \"\": invalid syntax"
        );
        assert_eq!(
            with(&[("UPLOAD_MAX_SIZE", "99999999999999999999")]).unwrap_err(),
            "invalid UPLOAD_MAX_SIZE: strconv.ParseInt: parsing \"99999999999999999999\": value out of range"
        );
        assert!(with(&[("UPLOAD_MAX_SIZE", " 5")]).is_err());
        assert_eq!(
            with(&[("DATA_EXPORT_MAX_ARCHIVE_BYTES", "0")]).unwrap_err(),
            "DATA_EXPORT_MAX_ARCHIVE_BYTES must be a positive byte count"
        );
        assert_eq!(
            with(&[("DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES", "x")]).unwrap_err(),
            "DATA_EXPORT_MAX_TOTAL_ARCHIVE_BYTES must be a positive byte count"
        );
        // UPLOAD first, as config.Load.
        assert!(
            with(&[
                ("UPLOAD_MAX_SIZE", "x"),
                ("DATA_EXPORT_MAX_ARCHIVE_BYTES", "0")
            ])
            .unwrap_err()
            .starts_with("invalid UPLOAD_MAX_SIZE")
        );
    }

    /// A value that is not UTF-8: Go quotes the variable's own bytes.
    #[cfg(unix)]
    #[test]
    fn a_value_that_is_not_utf8_is_quoted_byte_for_byte() {
        use std::os::unix::ffi::OsStringExt;
        let err =
            parse(|k| (k == "UPLOAD_MAX_SIZE").then(|| OsString::from_vec(b"1\xff\xfe2".to_vec())))
                .unwrap_err();
        assert_eq!(
            err,
            "invalid UPLOAD_MAX_SIZE: strconv.ParseInt: parsing \"1\\xff\\xfe2\": invalid syntax"
        );
    }
}
