//! time.Now() in time.Local: the year, month and day Go's quota and usage
//! paths read. Windows asks the system for the current bias; elsewhere the
//! zone is taken as UTC (the server containers run in UTC).

use std::time::{SystemTime, UNIX_EPOCH};

#[cfg(windows)]
fn offset_seconds() -> i64 {
    #[repr(C)]
    struct TimeZoneInformation {
        bias: i32,
        standard_name: [u16; 32],
        standard_date: [u16; 8],
        standard_bias: i32,
        daylight_name: [u16; 32],
        daylight_date: [u16; 8],
        daylight_bias: i32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetTimeZoneInformation(info: *mut TimeZoneInformation) -> u32;
    }
    let mut info = TimeZoneInformation {
        bias: 0,
        standard_name: [0; 32],
        standard_date: [0; 8],
        standard_bias: 0,
        daylight_name: [0; 32],
        daylight_date: [0; 8],
        daylight_bias: 0,
    };
    // SAFETY: the struct has the layout of TIME_ZONE_INFORMATION and lives
    // for the whole call.
    let id = unsafe { GetTimeZoneInformation(&mut info) };
    let bias = match id {
        2 => info.bias + info.daylight_bias,
        0xFFFF_FFFF => return 0,
        _ => info.bias + info.standard_bias,
    };
    -i64::from(bias) * 60
}

#[cfg(not(windows))]
fn offset_seconds() -> i64 {
    0
}

/// (year, month, day) of a Unix time in the local zone.
pub fn date_of(unix: i64) -> (i64, u32, u32) {
    crate::gotime::civil((unix + offset_seconds()).div_euclid(86_400))
}

/// time.Now().Date().
pub fn today() -> (i64, u32, u32) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    date_of(now)
}

/// daysUntilNextReset: calendar days from today to the next reset day
/// (clamped to 1..28); the same day is 0.
pub fn days_until_reset(today: (i64, u32, u32), reset_day: i64) -> i64 {
    let reset = reset_day.clamp(1, 28);
    let (y, m, d) = today;
    if reset >= i64::from(d) {
        return reset - i64::from(d);
    }
    // today.AddDate(0, 1, 0): day overflow normalises into the month after.
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    let next = crate::gotime::days_from_civil(ny, nm, 1) + i64::from(d) - 1;
    let (ty, tm, _) = crate::gotime::civil(next);
    crate::gotime::days_from_civil(ty, tm, reset as u32) - crate::gotime::days_from_civil(y, m, d)
}

/// Unix seconds now.
fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// t.Format("2006-01-02 15:04:05") of a Unix time, in the local zone
/// (`local`) or in UTC.
pub fn sql_text(unix: i64, local: bool) -> String {
    let t = if local { unix + offset_seconds() } else { unix };
    let (y, m, d) = crate::gotime::civil(t.div_euclid(86_400));
    let sod = t.rem_euclid(86_400);
    format!(
        "{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    )
}

/// json.Marshal of a time.Now() taken now (nanoseconds since the epoch):
/// RFC 3339 with the fraction trimmed and the local zone's offset, "Z"
/// when that is zero.
pub fn rfc3339_now_local(nanos: i128) -> String {
    let offset = offset_seconds();
    let shifted = crate::gotime::rfc3339_nanos(nanos + i128::from(offset) * 1_000_000_000);
    if offset == 0 {
        return shifted;
    }
    let sign = if offset < 0 { '-' } else { '+' };
    let abs = offset.abs();
    format!(
        "{}{sign}{:02}:{:02}",
        &shifted[..shifted.len() - 1],
        abs / 3600,
        abs / 60 % 60
    )
}

/// time.Now().Add(-secs) formatted as sql_text in the local zone.
pub fn local_text_ago(secs: i64) -> String {
    sql_text(now_unix() - secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_days_follow_go() {
        assert_eq!(days_until_reset((2026, 3, 1), 1), 0);
        assert_eq!(days_until_reset((2026, 3, 5), 1), 27);
        assert_eq!(days_until_reset((2026, 1, 31), 1), 29);
        assert_eq!(days_until_reset((2026, 12, 20), 40), 8);
    }

    #[test]
    fn sql_text_formats_utc() {
        assert_eq!(sql_text(86_400 + 3661, false), "1970-01-02 01:01:01");
    }
}
