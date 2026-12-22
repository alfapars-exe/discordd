//! Go's time.ParseDuration, for settings shared with the Go server.

use std::time::Duration;

/// Parses a Go duration ("300ms", "1.5h", "2h45m", "0"). Negative values and
/// overflow return None, since no shared setting accepts them.
pub fn parse_go(input: &str) -> Option<Duration> {
    let mut s = input.strip_prefix('+').unwrap_or(input);
    if s.starts_with('-') {
        return None;
    }
    if s == "0" {
        return Some(Duration::ZERO);
    }
    if s.is_empty() {
        return None;
    }
    let mut total: f64 = 0.0;
    while !s.is_empty() {
        let number_end = s
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(s.len());
        let number = &s[..number_end];
        if number.is_empty() || number == "." || number.matches('.').count() > 1 {
            return None;
        }
        let value: f64 = number.parse().ok()?;
        s = &s[number_end..];
        let unit_end = s
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(s.len());
        let nanos_per_unit = match &s[..unit_end] {
            "ns" => 1.0,
            "us" | "\u{b5}s" | "\u{3bc}s" => 1e3,
            "ms" => 1e6,
            "s" => 1e9,
            "m" => 60e9,
            "h" => 3600e9,
            _ => return None,
        };
        s = &s[unit_end..];
        total += value * nanos_per_unit;
    }
    (total <= i64::MAX as f64).then(|| Duration::from_nanos(total.round() as u64))
}

/// time.Duration.String of a signed count of nanoseconds: a negative one
/// is its magnitude with a leading "-" (i64::MIN included).
pub fn format_go_nanos(nanos: i64) -> String {
    let magnitude = format_go(Duration::from_nanos(nanos.unsigned_abs()));
    if nanos < 0 {
        format!("-{magnitude}")
    } else {
        magnitude
    }
}

/// time.Duration.String: "0s", "1.5s", "3m0s", "1h0m0s", "500ms", "1.5µs".
pub fn format_go(d: Duration) -> String {
    let nanos = d.as_nanos();
    if nanos == 0 {
        return "0s".into();
    }
    // Below a second: the largest of ns, µs, ms that keeps a whole part.
    let frac = |whole: u128, rest: u128, digits: usize| -> String {
        let mut f = format!("{rest:0digits$}");
        while f.ends_with('0') {
            f.pop();
        }
        if f.is_empty() {
            whole.to_string()
        } else {
            format!("{whole}.{f}")
        }
    };
    if nanos < 1_000 {
        return format!("{nanos}ns");
    }
    if nanos < 1_000_000 {
        return format!("{}\u{b5}s", frac(nanos / 1_000, nanos % 1_000, 3));
    }
    if nanos < 1_000_000_000 {
        return format!("{}ms", frac(nanos / 1_000_000, nanos % 1_000_000, 6));
    }
    let secs = nanos / 1_000_000_000;
    let s = frac(secs % 60, nanos % 1_000_000_000, 9);
    let (mins, hours) = ((secs / 60) % 60, secs / 3600);
    if hours > 0 {
        format!("{hours}h{mins}m{s}s")
    } else if secs >= 60 {
        format!("{mins}m{s}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::{format_go, parse_go};
    use std::time::Duration;

    #[test]
    fn matches_go_parse_duration() {
        let ok = [
            ("0", 0),
            ("3m", 180_000),
            ("1m30s", 90_000),
            ("1.5h", 5_400_000),
            ("300ms", 300),
            ("2h45m", 9_900_000),
            ("+5s", 5_000),
            (".5s", 500),
            ("1s500ms", 1_500),
        ];
        for (input, millis) in ok {
            assert_eq!(
                parse_go(input),
                Some(Duration::from_millis(millis)),
                "{input}"
            );
        }
        for bad in ["", "90", "-1s", "5 m", "1d", "s", "1..5s", "abc", "1m-5s"] {
            assert_eq!(parse_go(bad), None, "{bad}");
        }
    }

    #[test]
    fn formats_like_go_duration_string() {
        for (nanos, text) in [
            (0u64, "0s"),
            (1, "1ns"),
            (1_500, "1.5\u{b5}s"),
            (500_000_000, "500ms"),
            (1_500_000_000, "1.5s"),
            (7_000_000_000, "7s"),
            (90_000_000_000, "1m30s"),
            (180_000_000_000, "3m0s"),
            (1_800_000_000_000, "30m0s"),
            (3_600_000_000_000, "1h0m0s"),
            (5_430_500_000_000, "1h30m30.5s"),
        ] {
            assert_eq!(format_go(Duration::from_nanos(nanos)), text, "{nanos}");
        }
    }
}
