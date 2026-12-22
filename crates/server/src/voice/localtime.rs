//! time.Now() in time.Local: the year, month and day Go's quota and usage
//! paths read, and the cutoff text of the metrics history. The zone is
//! Go's `time.Local` on every platform (`crate::localtime`).

use crate::localtime::{self as zone, Zone};
use std::time::{SystemTime, UNIX_EPOCH};

/// (year, month, day) of a Unix time in the local zone.
pub fn date_of(unix: i64) -> (i64, u32, u32) {
    let (y, m, d, ..) = zone::local().fields(unix);
    (y, m, d)
}

/// time.Now().Date().
pub fn today() -> (i64, u32, u32) {
    date_of(now_unix())
}

/// daysUntilNextReset: calendar days from today to the next reset day
/// (clamped to 1..28); the same day is 0.
pub fn days_until_reset(today: (i64, u32, u32), reset_day: i64) -> i64 {
    // Go adds the month to `now` itself, clock included. The clock only
    // matters where a daylight saving gap swallows it, so the current one
    // is read here.
    let (_, _, _, hh, mm, ss) = zone::local().fields(now_unix());
    days_until_reset_in(zone::local(), today, (hh, mm, ss), reset_day)
}

fn days_until_reset_in(
    zone: &Zone,
    today: (i64, u32, u32),
    clock: (i64, i64, i64),
    reset_day: i64,
) -> i64 {
    let reset = reset_day.clamp(1, 28);
    let (y, m, d) = today;
    let (m, d) = (i64::from(m), i64::from(d));
    if reset >= d {
        return reset - d;
    }
    // today.AddDate(0, 1, 0): a day past the month's end normalizes into
    // the month after.
    let next = zone.date(y, m + 1, d, clock.0, clock.1, clock.2);
    let (ny, nm, ..) = zone.fields(next);
    // Both midnights in the local zone, then int(target.Sub(cur).Hours() / 24):
    // a daylight saving change in between makes the span an hour short or
    // long, and the short one truncates to a day less.
    let target = zone.date(ny, i64::from(nm), reset, 0, 0, 0);
    let cur = zone.date(y, m, d, 0, 0, 0);
    let secs = target - cur;
    let hours = (secs / 3600) as f64 + ((secs % 3600) as f64 * 1e9) / (60.0 * 60.0 * 1e9);
    (hours / 24.0) as i64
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
    if local {
        zone::sql_text_in(zone::local(), unix)
    } else {
        zone::sql_text_in(&Zone::utc(), unix)
    }
}

/// time.Now().Add(-secs) formatted as sql_text in the local zone: the
/// wall clock of that earlier instant, under the offset in force then.
pub fn local_text_ago(secs: i64) -> String {
    sql_text(now_unix() - secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::localtime::{SystemTime as Rule, WindowsZone};

    #[test]
    fn reset_days_follow_go() {
        let utc = Zone::utc();
        let days = |today, reset| days_until_reset_in(&utc, today, (12, 0, 0), reset);
        assert_eq!(days((2026, 3, 1), 1), 0);
        assert_eq!(days((2026, 3, 5), 1), 27);
        assert_eq!(days((2026, 1, 31), 1), 29);
        assert_eq!(days((2026, 12, 20), 40), 8);
    }

    /// Go measures the span between two local midnights in hours. Across
    /// the spring change it is an hour short of whole days and truncates
    /// down; across the autumn change it is an hour long.
    #[test]
    fn reset_days_across_a_daylight_saving_change() {
        let rule = |month, day, hour| Rule {
            month,
            day_of_week: 0,
            day,
            hour,
            minute: 0,
            second: 0,
        };
        // US Pacific: daylight time from the second Sunday of March to the
        // first Sunday of November.
        let pacific = Zone::from_windows(
            &WindowsZone {
                bias: 480,
                standard_date: rule(11, 1, 2),
                standard_bias: 0,
                daylight_date: rule(3, 2, 2),
                daylight_bias: -60,
            },
            2026,
        );
        let days = |today, reset| days_until_reset_in(&pacific, today, (12, 0, 0), reset);
        // 2026-02-20 to 2026-03-15: 23 days less the hour lost on 8 March.
        assert_eq!(days((2026, 2, 20), 15), 22);
        // 2026-02-20 to 2026-03-05: no change in between.
        assert_eq!(days((2026, 2, 20), 5), 13);
        // 2026-10-20 to 2026-11-15: 26 days and an hour.
        assert_eq!(days((2026, 10, 20), 15), 26);
        assert_eq!(days((2026, 3, 9), 9), 0);
    }

    #[test]
    fn sql_text_formats_utc() {
        assert_eq!(sql_text(86_400 + 3661, false), "1970-01-02 01:01:01");
    }
}
