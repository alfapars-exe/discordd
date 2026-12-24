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

    /// Every caller of local time against Go, in twelve zones, around each
    /// change of offset of 2026 and each month's end: the date the quota
    /// year and month are read from, the days until the reset, the app log
    /// cutoff seven calendar days back, and the history cutoff's text
    /// (tools/localtime-callers-vectors.go).
    #[test]
    fn callers_match_go_across_month_ends_and_offset_changes() {
        const ZONES: &str = include_str!("../../tests/localtime_go_vectors.txt");
        const VECTORS: &str = include_str!("../../tests/localtime_callers_go_vectors.txt");
        const NANOS: i128 = 1_000_000_000;
        let utc = Zone::utc();
        let mut zone = None;
        // Checks made, and those of them a server that reads UTC would fail.
        let (mut checked, mut not_utc, mut short_or_long) = (0, 0, 0);
        for line in VECTORS.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            if f[0] == "zone" {
                let file = ZONES
                    .lines()
                    .find(|l| l.starts_with(&format!("zone {} ", f[1])))
                    .and_then(|l| l.split(' ').nth(3))
                    .unwrap_or_else(|| panic!("no zone file for {}", f[1]));
                zone = Some(Zone::from_tzif(&hex::decode(file).unwrap(), 0).unwrap());
                continue;
            }
            let z = zone.as_ref().unwrap();
            let unix: i64 = f[1].parse().unwrap();
            match f[0] {
                "day" => {
                    let n: Vec<i64> = f[2..].iter().map(|v| v.parse().unwrap()).collect();
                    let (y, m, d, hh, mm, ss) = z.fields(unix);
                    assert_eq!(
                        (y, i64::from(m), i64::from(d)),
                        (n[0], n[1], n[2]),
                        "{line}"
                    );
                    let days = days_until_reset_in(z, (y, m, d), (hh, mm, ss), n[3]);
                    assert_eq!(days, n[4], "{line}");
                    let (uy, um, ud, uh, umin, us) = utc.fields(unix);
                    if (uy, um) != (y, m)
                        || days_until_reset_in(&utc, (uy, um, ud), (uh, umin, us), n[3]) != n[4]
                    {
                        not_utc += 1;
                    }
                    // The same days counted on the calendar, which Go does
                    // not do: where they differ an hour was lost on the way.
                    let reset = n[3].clamp(1, 28);
                    if reset < n[2] {
                        let (ny, nm) = if n[1] == 12 {
                            (y + 1, 1)
                        } else {
                            (y, n[1] + 1)
                        };
                        let calendar =
                            utc.date(ny, nm, reset, 0, 0, 0) - utc.date(y, n[1], n[2], 0, 0, 0);
                        if calendar / 86_400 != n[4] {
                            short_or_long += 1;
                        }
                    }
                }
                "cut" => {
                    let want: i64 = f[2].parse().unwrap();
                    let got = zone::add_days_in(z, i128::from(unix) * NANOS + 7, -7);
                    assert_eq!(got, i128::from(want) * NANOS + 7, "{line}");
                    if want != unix - 7 * 86_400 {
                        not_utc += 1;
                    }
                }
                "ago" => {
                    let secs: i64 = f[2].parse().unwrap();
                    let got = zone::sql_text_in(z, unix - secs);
                    assert_eq!(got, f[3..].join(" "), "{line}");
                    if got != zone::sql_text_in(&utc, unix - secs) {
                        not_utc += 1;
                    }
                }
                other => panic!("{other}"),
            }
            checked += 1;
        }
        assert!(checked > 5000, "{checked}");
        assert!(not_utc > 1500, "{not_utc}");
        assert!(short_or_long > 20, "{short_or_long}");
    }

    #[test]
    fn sql_text_formats_utc() {
        assert_eq!(sql_text(86_400 + 3661, false), "1970-01-02 01:01:01");
    }
}
