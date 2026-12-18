//! Go's `time.Time` JSON form for UTC times: RFC 3339 with up to nine fraction
//! digits and the trailing zeros dropped ("2026-12-17T10:00:00.1Z"). PostgreSQL
//! keeps microseconds, so times travel as microseconds since the Unix epoch.

/// SQL that reads a timestamptz column as exact microseconds since the epoch.
#[macro_export]
macro_rules! epoch_micros {
    ($col:literal) => {
        concat!("(EXTRACT(EPOCH FROM ", $col, ") * 1000000)::bigint")
    };
}

/// Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// time.Time.MarshalJSON content (without quotes) for a UTC time.
pub fn rfc3339_nano(micros: i64) -> String {
    let secs = micros.div_euclid(1_000_000);
    let frac = micros.rem_euclid(1_000_000);
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let sod = secs.rem_euclid(86_400);
    let mut s = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    );
    if frac != 0 {
        let digits = format!("{frac:06}");
        s.push('.');
        s.push_str(digits.trim_end_matches('0'));
    }
    s.push('Z');
    s
}

/// time.Time.MarshalJSON content for a UTC wall time with nanoseconds, as
/// a freshly taken time.Now().UTC() prints before it is stored.
pub fn rfc3339_nanos(nanos: i128) -> String {
    let micros = nanos.div_euclid(1000) as i64;
    let base = rfc3339_nano(micros.div_euclid(1_000_000) * 1_000_000);
    let frac = nanos.rem_euclid(1_000_000_000);
    if frac == 0 {
        return base;
    }
    let digits = format!("{frac:09}");
    format!(
        "{}.{}Z",
        &base[..base.len() - 1],
        digits.trim_end_matches('0')
    )
}

/// Now as nanoseconds since the Unix epoch.
pub fn now_nanos() -> i128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i128)
}

/// Go's zero time.Time, which a failed read-back leaves in place.
pub const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nanos_like_go() {
        assert_eq!(
            rfc3339_nanos(1_797_514_748_123_456_700),
            "2026-12-17T13:39:08.1234567Z"
        );
        assert_eq!(
            rfc3339_nanos(1_797_514_748_000_000_000),
            "2026-12-17T13:39:08Z"
        );
    }

    #[test]
    fn formats_like_go() {
        assert_eq!(rfc3339_nano(0), "1970-01-01T00:00:00Z");
        assert_eq!(
            rfc3339_nano(1_797_514_748_100_000),
            "2026-12-17T13:39:08.1Z"
        );
        assert_eq!(
            rfc3339_nano(1_797_514_748_123_456),
            "2026-12-17T13:39:08.123456Z"
        );
        assert_eq!(
            rfc3339_nano(951_782_400_000_001),
            "2000-02-29T00:00:00.000001Z"
        );
        assert_eq!(rfc3339_nano(-1), "1969-12-31T23:59:59.999999Z");
    }
}
