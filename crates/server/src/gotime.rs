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
pub(crate) fn civil(days: i64) -> (i64, u32, u32) {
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

/// Days since 1970-01-01 of a civil date (the inverse of `civil`); a day
/// past the month's end rolls over as Go's time.Date normalizes it.
pub(crate) fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(m);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn days_in(month: u32, year: i64) -> u32 {
    match month {
        2 if year % 4 == 0 && (year % 100 != 0 || year % 400 == 0) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

const NANOS: i128 = 1_000_000_000;

/// `time.Parse(time.RFC3339Nano, s)` as nanoseconds since the epoch.
///
/// Go tries a strict RFC 3339 reader first and falls back to its general
/// layout parser; the fallback accepts everything the strict one does, with
/// the same result, and also a one-digit hour, a comma before the fraction
/// and a zone offset of up to 24 hours or 60 minutes. That fallback is what
/// this reads. Fraction digits past the ninth are dropped, not rounded.
pub fn parse_rfc3339(s: &str) -> Option<i128> {
    let b = s.as_bytes();
    let digit = |k: usize| b.get(k).is_some_and(u8::is_ascii_digit);
    let two = |k: usize| -> Option<u32> {
        (digit(k) && digit(k + 1)).then(|| u32::from(b[k] - b'0') * 10 + u32::from(b[k + 1] - b'0'))
    };
    let lit = |k: usize, c: u8| b.get(k) == Some(&c);
    if !(digit(0) && digit(1) && digit(2) && digit(3)) {
        return None;
    }
    let year = i64::from(two(0)? * 100 + two(2)?);
    if !lit(4, b'-') {
        return None;
    }
    let month = two(5)?;
    if !(1..=12).contains(&month) || !lit(7, b'-') {
        return None;
    }
    let day = two(8)?;
    if !lit(10, b'T') || !digit(11) {
        return None;
    }
    let (hour, mut i) = if digit(12) {
        (two(11)?, 13)
    } else {
        (u32::from(b[11] - b'0'), 12)
    };
    if hour >= 24 || !lit(i, b':') {
        return None;
    }
    let min = two(i + 1)?;
    if min >= 60 || !lit(i + 3, b':') {
        return None;
    }
    let sec = two(i + 4)?;
    if sec >= 60 {
        return None;
    }
    i += 6;
    let mut nsec: i128 = 0;
    if (lit(i, b'.') || lit(i, b',')) && digit(i + 1) {
        let mut j = i + 1;
        while digit(j) {
            j += 1;
        }
        let kept = &s[i + 1..j.min(i + 10)];
        nsec = kept.parse::<i128>().ok()? * 10i128.pow(9 - kept.len() as u32);
        i = j;
    }
    let offset: i64 = if lit(i, b'Z') {
        i += 1;
        0
    } else {
        if b.len() < i + 6 || !lit(i + 3, b':') {
            return None;
        }
        let (hr, mm) = (two(i + 1)?, two(i + 4)?);
        if hr > 24 || mm > 60 {
            return None;
        }
        let off = i64::from(hr * 60 + mm) * 60;
        let off = match b[i] {
            b'+' => off,
            b'-' => -off,
            _ => return None,
        };
        i += 6;
        off
    };
    if i != b.len() || day < 1 || day > days_in(month, year) {
        return None;
    }
    let secs = days_from_civil(year, month, day) * 86_400 + i64::from(hour * 3600 + min * 60 + sec)
        - offset;
    Some(i128::from(secs) * NANOS + nsec)
}

/// The UTC year of a time, as Go's Format prints it.
pub fn utc_year(nanos: i128) -> i64 {
    let secs = nanos.div_euclid(NANOS) as i64;
    civil(secs.div_euclid(86_400)).0
}

/// `t.UTC().Format("2006-01-02T15:04:05.000000000Z")`: nine fraction digits
/// always.
pub fn fixed_nanos(nanos: i128) -> String {
    let secs = nanos.div_euclid(NANOS) as i64;
    let base = rfc3339_nano(secs * 1_000_000);
    format!(
        "{}.{:09}Z",
        &base[..base.len() - 1],
        nanos.rem_euclid(NANOS)
    )
}

/// `t.AddDate(1, 0, 0)` for a UTC time: 29 February becomes 1 March.
pub fn add_year(nanos: i128) -> i128 {
    let secs = nanos.div_euclid(NANOS) as i64;
    let (y, m, d) = civil(secs.div_euclid(86_400));
    let days = days_from_civil(y + 1, m, 1) + i64::from(d) - 1;
    i128::from(days * 86_400 + secs.rem_euclid(86_400)) * NANOS + nanos.rem_euclid(NANOS)
}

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
