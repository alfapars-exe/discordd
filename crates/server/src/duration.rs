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

#[cfg(test)]
mod tests {
    use super::parse_go;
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
}
