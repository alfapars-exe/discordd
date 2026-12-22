//! Go's `time.Local`: the zone a `time.Now()` without `.UTC()` carries, and
//! so the zone of every time Go prints, splits into a date or does calendar
//! arithmetic on without converting first.
//!
//! The zone is resolved once, as Go's `initLocal` does:
//!
//! - Unix (`zoneinfo_unix.go`): `TZ` unset reads `/etc/localtime`; `TZ=""`
//!   and `TZ="UTC"` are UTC; an absolute path (after an optional `:`) is
//!   read as a TZif file; any other name is looked up in
//!   `/usr/share/zoneinfo/`, `/usr/share/lib/zoneinfo/`,
//!   `/usr/lib/locale/TZ/` and `/etc/zoneinfo`. Anything that fails to load
//!   is UTC. Go's last resort, `$GOROOT/lib/time/zoneinfo.zip`, is not read.
//! - Windows (`zoneinfo_windows.go`): `GetTimeZoneInformation`, with this
//!   year's daylight rule applied to the hundred years before and after.
//!   `TZ` is ignored there, as in Go.
//!
//! Lookups follow `Location.lookup`, including the POSIX rule string that
//! extends a TZif file past its last transition (`tzset`) and the cache Go
//! fills for the moment the zone was loaded.

use crate::gotime::{civil, days_from_civil};
use std::sync::OnceLock;

/// Go's alpha and omega: the bounds of a zone that never changes.
const ALPHA: i64 = i64::MIN;
const OMEGA: i64 = i64::MAX;
const DAY: i64 = 86_400;
const NANOS: i128 = 1_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ZoneInfo {
    /// Seconds east of UTC.
    offset: i64,
    is_dst: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Trans {
    when: i64,
    index: u8,
}

/// time.Location.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Zone {
    zone: Vec<ZoneInfo>,
    tx: Vec<Trans>,
    /// The TZ string after the last transition, without its newlines.
    extend: Vec<u8>,
    /// cacheStart, cacheEnd and the cached zone's offset.
    cache: Option<(i64, i64, i64)>,
}

/// TIME_ZONE_INFORMATION, reduced to what Go reads.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowsZone {
    pub bias: i32,
    pub standard_date: SystemTime,
    pub standard_bias: i32,
    pub daylight_date: SystemTime,
    pub daylight_bias: i32,
}

/// SYSTEMTIME as a daylight rule: `day` is the week within the month (5 is
/// the last), `day_of_week` counts from Sunday.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemTime {
    pub month: u16,
    pub day_of_week: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

fn is_leap(year: i64) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

/// daysIn; a month outside 1..=12 counts as 31 days.
fn days_in(month: i64, year: i64) -> i64 {
    match month {
        2 if is_leap(year) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// daysBefore: the days of a common year before the month.
fn days_before(month: i64) -> i64 {
    const BEFORE: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    BEFORE[(month.clamp(1, 12) - 1) as usize]
}

/// norm: `hi` and `lo` with `lo` brought into [0, base).
fn norm(hi: i64, lo: i64, base: i64) -> (i64, i64) {
    (hi + lo.div_euclid(base), lo.rem_euclid(base))
}

/// The Unix time of a civil date and clock read as UTC, every field
/// normalized as time.Date normalizes it.
fn utc_unix(year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> i64 {
    let (year, m) = norm(year, month - 1, 12);
    let (min, sec) = norm(min, sec, 60);
    let (hour, min) = norm(hour, min, 60);
    let (day, hour) = norm(day, hour, 24);
    (days_from_civil(year, (m + 1) as u32, 1) + day - 1) * DAY + hour * 3600 + min * 60 + sec
}

// ------------------------------------------------------------ tzset

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleKind {
    Julian,
    Doy,
    MonthWeekDay,
}

#[derive(Debug, Clone, Copy)]
struct Rule {
    kind: RuleKind,
    day: i64,
    week: i64,
    mon: i64,
    time: i64,
}

/// tzsetName: the rest of the string after a zone name.
fn tzset_name(s: &[u8]) -> Option<&[u8]> {
    if s.is_empty() {
        return None;
    }
    if s[0] != b'<' {
        for (i, c) in s.iter().enumerate() {
            if matches!(c, b'0'..=b'9' | b',' | b'-' | b'+') {
                return (i >= 3).then(|| &s[i..]);
            }
        }
        return (s.len() >= 3).then_some(&s[s.len()..]);
    }
    s.iter().position(|&c| c == b'>').map(|i| &s[i + 1..])
}

/// tzsetNum.
fn tzset_num(s: &[u8], min: i64, max: i64) -> Option<(i64, &[u8])> {
    if s.is_empty() {
        return None;
    }
    let mut num: i64 = 0;
    for (i, &c) in s.iter().enumerate() {
        if !c.is_ascii_digit() {
            if i == 0 || num < min {
                return None;
            }
            return Some((num, &s[i..]));
        }
        num = num * 10 + i64::from(c - b'0');
        if num > max {
            return None;
        }
    }
    (num >= min).then_some((num, &s[s.len()..]))
}

/// tzsetOffset: seconds, and the rest.
fn tzset_offset(s: &[u8]) -> Option<(i64, &[u8])> {
    if s.is_empty() {
        return None;
    }
    let (neg, s) = match s[0] {
        b'+' => (false, &s[1..]),
        b'-' => (true, &s[1..]),
        _ => (false, s),
    };
    let sign = |off: i64| if neg { -off } else { off };
    let (hours, s) = tzset_num(s, 0, 24 * 7)?;
    let mut off = hours * 3600;
    if s.first() != Some(&b':') {
        return Some((sign(off), s));
    }
    let (mins, s) = tzset_num(&s[1..], 0, 59)?;
    off += mins * 60;
    if s.first() != Some(&b':') {
        return Some((sign(off), s));
    }
    let (secs, s) = tzset_num(&s[1..], 0, 59)?;
    off += secs;
    Some((sign(off), s))
}

/// tzsetRule.
fn tzset_rule(s: &[u8]) -> Option<(Rule, &[u8])> {
    let mut r = Rule {
        kind: RuleKind::Doy,
        day: 0,
        week: 0,
        mon: 0,
        time: 0,
    };
    let s = match *s.first()? {
        b'J' => {
            let (jday, s) = tzset_num(&s[1..], 1, 365)?;
            r.kind = RuleKind::Julian;
            r.day = jday;
            s
        }
        b'M' => {
            let (mon, s) = tzset_num(&s[1..], 1, 12)?;
            if s.first() != Some(&b'.') {
                return None;
            }
            let (week, s) = tzset_num(&s[1..], 1, 5)?;
            if s.first() != Some(&b'.') {
                return None;
            }
            let (day, s) = tzset_num(&s[1..], 0, 6)?;
            r.kind = RuleKind::MonthWeekDay;
            r.day = day;
            r.week = week;
            r.mon = mon;
            s
        }
        _ => {
            let (day, s) = tzset_num(s, 0, 365)?;
            r.day = day;
            s
        }
    };
    if s.first() != Some(&b'/') {
        r.time = 2 * 3600;
        return Some((r, s));
    }
    let (offset, s) = tzset_offset(&s[1..])?;
    r.time = offset;
    Some((r, s))
}

/// tzruleTime: seconds from the start of the year (UTC) to the rule.
fn tzrule_time(year: i64, r: Rule, off: i64) -> i64 {
    let s = match r.kind {
        RuleKind::Julian => {
            let mut s = (r.day - 1) * DAY;
            if is_leap(year) && r.day >= 60 {
                s += DAY;
            }
            s
        }
        RuleKind::Doy => r.day * DAY,
        RuleKind::MonthWeekDay => {
            // Zeller's congruence, with Go's truncating division.
            let m1 = (r.mon + 9) % 12 + 1;
            let yy0 = if r.mon <= 2 { year - 1 } else { year };
            let yy1 = yy0 / 100;
            let yy2 = yy0 % 100;
            let mut dow = ((26 * m1 - 2) / 10 + 1 + yy2 + yy2 / 4 + yy1 / 4 - 2 * yy1) % 7;
            if dow < 0 {
                dow += 7;
            }
            let mut d = r.day - dow;
            if d < 0 {
                d += 7;
            }
            for _ in 1..r.week {
                if d + 7 >= days_in(r.mon, year) {
                    break;
                }
                d += 7;
            }
            d += days_before(r.mon);
            if is_leap(year) && r.mon > 2 {
                d += 1;
            }
            d * DAY
        }
    };
    s + r.time - off
}

/// tzset: the offset in force at `sec` under a POSIX TZ string, and the
/// span Go reports with it. None when the string does not parse.
fn tzset(s: &[u8], last_tx_sec: i64, sec: i64) -> Option<(i64, i64, i64, bool)> {
    let s = tzset_name(s)?;
    let (std_offset, s) = tzset_offset(s)?;
    // The string's numbers are added to local time; Go's offsets to UTC.
    let mut std_offset = -std_offset;
    if s.is_empty() || s[0] == b',' {
        return Some((std_offset, last_tx_sec, OMEGA, false));
    }
    let s = tzset_name(s)?;
    let (mut dst_offset, s) = if s.is_empty() || s[0] == b',' {
        (std_offset + 3600, s)
    } else {
        let (off, s) = tzset_offset(s)?;
        (-off, s)
    };
    let s: &[u8] = if s.is_empty() { b",M3.2.0,M11.1.0" } else { s };
    if s[0] != b',' && s[0] != b';' {
        return None;
    }
    let (start_rule, s) = tzset_rule(&s[1..])?;
    if s.first() != Some(&b',') {
        return None;
    }
    let (end_rule, s) = tzset_rule(&s[1..])?;
    if !s.is_empty() {
        return None;
    }

    let days = sec.div_euclid(DAY);
    let (year, _, _) = civil(days);
    let yday = days - days_from_civil(year, 1, 1);
    // Go's `sec%secondsPerDay` truncates toward zero, as `%` does here.
    let ysec = yday * DAY + sec % DAY;
    let ystart = sec - ysec;

    let mut start_sec = tzrule_time(year, start_rule, std_offset);
    let mut end_sec = tzrule_time(year, end_rule, dst_offset);
    let (mut dst_is_dst, mut std_is_dst) = (true, false);
    if end_sec < start_sec {
        std::mem::swap(&mut start_sec, &mut end_sec);
        std::mem::swap(&mut std_offset, &mut dst_offset);
        std::mem::swap(&mut std_is_dst, &mut dst_is_dst);
    }
    if ysec < start_sec {
        Some((std_offset, ystart, start_sec + ystart, std_is_dst))
    } else if ysec >= end_sec {
        let mut yend = ystart + 365 * DAY;
        if is_leap(year) {
            yend += DAY;
        }
        Some((std_offset, end_sec + ystart, yend, std_is_dst))
    } else {
        Some((dst_offset, start_sec + ystart, end_sec + ystart, dst_is_dst))
    }
}

// ------------------------------------------------------------ TZif

/// dataIO: a reader that remembers running out of data.
struct Data<'a> {
    p: &'a [u8],
    error: bool,
}

impl<'a> Data<'a> {
    fn read(&mut self, n: usize) -> &'a [u8] {
        if self.p.len() < n {
            self.p = &[];
            self.error = true;
            return &[];
        }
        let (head, tail) = self.p.split_at(n);
        self.p = tail;
        head
    }

    fn big4(&mut self) -> Option<u32> {
        let p = self.read(4);
        if p.len() < 4 {
            self.error = true;
            return None;
        }
        Some(u32::from_be_bytes([p[0], p[1], p[2], p[3]]))
    }

    fn big8(&mut self) -> Option<u64> {
        let hi = self.big4()?;
        let lo = self.big4()?;
        Some((u64::from(hi) << 32) | u64::from(lo))
    }

    fn byte(&mut self) -> Option<u8> {
        let p = self.read(1);
        if p.is_empty() {
            self.error = true;
            return None;
        }
        Some(p[0])
    }
}

impl Zone {
    /// The UTC location: no zones, so every lookup answers offset 0.
    pub fn utc() -> Zone {
        Zone::default()
    }

    /// LoadLocationFromTZData; `now` is the Unix time the cache is filled
    /// for. None is Go's errBadData.
    pub fn from_tzif(data: &[u8], now: i64) -> Option<Zone> {
        let mut d = Data {
            p: data,
            error: false,
        };
        if d.read(4) != b"TZif" {
            return None;
        }
        let p = d.read(16);
        if p.len() != 16 {
            return None;
        }
        let version = match p[0] {
            0 => 1,
            b'2' => 2,
            b'3' => 3,
            _ => return None,
        };
        // UTC/local, standard/wall, leap, transition, zone and
        // abbreviation counts.
        let mut n = [0usize; 6];
        for slot in &mut n {
            *slot = d.big4()? as usize;
        }
        let mut is64 = false;
        if version > 1 {
            // Skip the 32-bit block and the second header.
            let skip = n[3] * 4 + n[3] + n[4] * 6 + n[5] + n[2] * 8 + n[1] + n[0] + 4 + 16;
            d.read(skip);
            is64 = true;
            for slot in &mut n {
                *slot = d.big4()? as usize;
            }
        }
        let size = if is64 { 8 } else { 4 };
        let mut txtimes = Data {
            p: d.read(n[3] * size),
            error: false,
        };
        let txzones = d.read(n[3]);
        let mut zonedata = Data {
            p: d.read(n[4] * 6),
            error: false,
        };
        let abbrev = d.read(n[5]);
        d.read(n[2] * (size + 4));
        d.read(n[1]);
        d.read(n[0]);
        if d.error {
            return None;
        }
        let rest = d.p;
        let extend = if rest.len() > 2 && rest[0] == b'\n' && rest[rest.len() - 1] == b'\n' {
            rest[1..rest.len() - 1].to_vec()
        } else {
            Vec::new()
        };
        if n[4] == 0 {
            return None;
        }
        let mut zone = Vec::with_capacity(n[4]);
        for _ in 0..n[4] {
            let offset = i64::from(zonedata.big4()? as i32);
            let is_dst = zonedata.byte()? != 0;
            if usize::from(zonedata.byte()?) >= abbrev.len() {
                return None;
            }
            zone.push(ZoneInfo { offset, is_dst });
        }
        let mut tx = Vec::with_capacity(n[3].max(1));
        for &index in txzones {
            let when = if is64 {
                txtimes.big8()? as i64
            } else {
                i64::from(txtimes.big4()? as i32)
            };
            if usize::from(index) >= zone.len() {
                return None;
            }
            tx.push(Trans { when, index });
        }
        if tx.is_empty() {
            tx.push(Trans {
                when: ALPHA,
                index: 0,
            });
        }
        let mut z = Zone {
            zone,
            tx,
            extend,
            cache: None,
        };
        // The cache for the moment of loading: the most common lookup.
        for i in 0..z.tx.len() {
            let last = i + 1 == z.tx.len();
            if z.tx[i].when <= now && (last || now < z.tx[i + 1].when) {
                let mut cache = (
                    z.tx[i].when,
                    OMEGA,
                    z.zone[usize::from(z.tx[i].index)].offset,
                );
                if !last {
                    cache.1 = z.tx[i + 1].when;
                } else if !z.extend.is_empty()
                    && let Some((offset, start, end, _)) = tzset(&z.extend, cache.0, now)
                {
                    cache = (start, end, offset);
                }
                z.cache = Some(cache);
                break;
            }
        }
        Some(z)
    }

    /// initLocalFromTZI; `year` is the current UTC year.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn from_windows(i: &WindowsZone, year: i64) -> Zone {
        if i.standard_date.month == 0 {
            // No daylight saving time: StandardBias is ignored.
            let offset = -i64::from(i.bias) * 60;
            return Zone {
                zone: vec![ZoneInfo {
                    offset,
                    is_dst: false,
                }],
                tx: vec![Trans {
                    when: ALPHA,
                    index: 0,
                }],
                extend: Vec::new(),
                cache: Some((ALPHA, OMEGA, offset)),
            };
        }
        let zone = vec![
            ZoneInfo {
                offset: -i64::from(i.bias + i.standard_bias) * 60,
                is_dst: false,
            },
            ZoneInfo {
                offset: -i64::from(i.bias + i.daylight_bias) * 60,
                is_dst: true,
            },
        ];
        // d0 is the first transition of the year, i0 the zone after it.
        let (mut d0, mut d1) = (&i.standard_date, &i.daylight_date);
        let (mut i0, mut i1) = (0u8, 1u8);
        if d0.month > d1.month {
            std::mem::swap(&mut d0, &mut d1);
            std::mem::swap(&mut i0, &mut i1);
        }
        let mut tx = Vec::with_capacity(400);
        for y in year - 100..year + 100 {
            tx.push(Trans {
                when: pseudo_unix(y, d0) - zone[usize::from(i1)].offset,
                index: i0,
            });
            tx.push(Trans {
                when: pseudo_unix(y, d1) - zone[usize::from(i0)].offset,
                index: i1,
            });
        }
        Zone {
            zone,
            tx,
            extend: Vec::new(),
            cache: None,
        }
    }

    /// lookupFirstZone.
    fn first_zone(&self) -> usize {
        if !self.tx.iter().any(|t| t.index == 0) {
            return 0;
        }
        if let Some(first) = self.tx.first()
            && self.zone[usize::from(first.index)].is_dst
        {
            for zi in (0..usize::from(first.index)).rev() {
                if !self.zone[zi].is_dst {
                    return zi;
                }
            }
        }
        self.zone.iter().position(|z| !z.is_dst).unwrap_or(0)
    }

    /// Location.lookup: the offset east of UTC at `sec`, and the span
    /// [start, end) Go reports for it.
    pub fn lookup(&self, sec: i64) -> (i64, i64, i64) {
        if self.zone.is_empty() {
            return (0, ALPHA, OMEGA);
        }
        if let Some((start, end, offset)) = self.cache
            && start <= sec
            && sec < end
        {
            return (offset, start, end);
        }
        if self.tx.is_empty() || sec < self.tx[0].when {
            let end = self.tx.first().map_or(OMEGA, |t| t.when);
            return (self.zone[self.first_zone()].offset, ALPHA, end);
        }
        let (mut lo, mut hi) = (0usize, self.tx.len());
        let mut end = OMEGA;
        while hi - lo > 1 {
            let m = (lo + hi) / 2;
            let lim = self.tx[m].when;
            if sec < lim {
                end = lim;
                hi = m;
            } else {
                lo = m;
            }
        }
        let start = self.tx[lo].when;
        if lo == self.tx.len() - 1
            && !self.extend.is_empty()
            && let Some((offset, start, end, _)) = tzset(&self.extend, start, sec)
        {
            return (offset, start, end);
        }
        (self.zone[usize::from(self.tx[lo].index)].offset, start, end)
    }

    /// The offset east of UTC at a Unix time.
    pub fn offset(&self, sec: i64) -> i64 {
        self.lookup(sec).0
    }

    /// time.Date(year, month, day, hour, min, sec, 0, loc).Unix(): fields
    /// out of range are normalized, a wall time that does not exist or
    /// exists twice resolves as Go resolves it.
    pub fn date(&self, year: i64, month: i64, day: i64, hour: i64, min: i64, sec: i64) -> i64 {
        let mut unix = utc_unix(year, month, day, hour, min, sec);
        let (mut offset, start, end) = self.lookup(unix);
        if offset != 0 {
            let utc = unix - offset;
            if utc < start || utc >= end {
                offset = self.lookup(utc).0;
            }
            unix -= offset;
        }
        unix
    }

    /// t.Date() and t.Clock() of a Unix time in this zone.
    pub fn fields(&self, sec: i64) -> (i64, u32, u32, i64, i64, i64) {
        let local = sec + self.offset(sec);
        let (y, m, d) = civil(local.div_euclid(DAY));
        let sod = local.rem_euclid(DAY);
        (y, m, d, sod / 3600, sod / 60 % 60, sod % 60)
    }

    /// t.AddDate(years, months, days) on a Unix time in this zone.
    pub fn add_date(&self, sec: i64, years: i64, months: i64, days: i64) -> i64 {
        let (y, m, d, hh, mm, ss) = self.fields(sec);
        self.date(
            y + years,
            i64::from(m) + months,
            i64::from(d) + days,
            hh,
            mm,
            ss,
        )
    }
}

/// pseudoUnix: the rule date of a year as seconds since 1970 in local time.
fn pseudo_unix(year: i64, d: &SystemTime) -> i64 {
    let month = i64::from(d.month);
    let t = utc_unix(
        year,
        month,
        1,
        i64::from(d.hour),
        i64::from(d.minute),
        i64::from(d.second),
    );
    // 1970-01-01 was a Thursday.
    let weekday = (t.div_euclid(DAY) + 4).rem_euclid(7);
    let mut i = i64::from(d.day_of_week) - weekday;
    if i < 0 {
        i += 7;
    }
    let mut day = 1 + i;
    let week = i64::from(d.day) - 1;
    if week < 4 {
        day += week * 7;
    } else {
        // The last such weekday of the month.
        day += 4 * 7;
        if day > days_in(month, year) {
            day -= 7;
        }
    }
    t + (day - 1) * DAY
}

// ------------------------------------------------------------ the process zone

fn now_unix() -> i64 {
    crate::gotime::now_nanos().div_euclid(NANOS) as i64
}

/// initLocal on Unix, with the environment and the file system passed in:
/// `tz` is `$TZ` (None when unset), `read` returns a file's bytes.
#[cfg_attr(not(unix), allow(dead_code))]
fn init_unix(tz: Option<&[u8]>, read: &dyn Fn(&[u8]) -> Option<Vec<u8>>, now: i64) -> Zone {
    const SOURCES: [&[u8]; 4] = [
        b"/usr/share/zoneinfo/",
        b"/usr/share/lib/zoneinfo/",
        b"/usr/lib/locale/TZ/",
        b"/etc/zoneinfo",
    ];
    let load = |path: &[u8]| read(path).and_then(|data| Zone::from_tzif(&data, now));
    match tz {
        None => load(b"/etc/localtime"),
        Some(tz) => {
            let tz = tz.strip_prefix(b":").unwrap_or(tz);
            if tz.first() == Some(&b'/') {
                load(tz)
            } else if !tz.is_empty() && tz != b"UTC" {
                SOURCES.iter().find_map(|dir| {
                    let mut path = dir.to_vec();
                    path.push(b'/');
                    path.extend_from_slice(tz);
                    load(&path)
                })
            } else {
                None
            }
        }
    }
    .unwrap_or_else(Zone::utc)
}

#[cfg(unix)]
fn init_local() -> Zone {
    use std::io::Read;
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    // readFile: at most 10 MiB.
    const MAX: u64 = 10 << 20;
    let read = |path: &[u8]| -> Option<Vec<u8>> {
        let file = std::fs::File::open(std::ffi::OsStr::from_bytes(path)).ok()?;
        let mut data = Vec::new();
        file.take(MAX + 1).read_to_end(&mut data).ok()?;
        (data.len() as u64 <= MAX).then_some(data)
    };
    let tz = std::env::var_os("TZ").map(|v| v.into_vec());
    init_unix(tz.as_deref(), &read, now_unix())
}

#[cfg(windows)]
fn init_local() -> Zone {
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
    if unsafe { GetTimeZoneInformation(&mut info) } == 0xFFFF_FFFF {
        return Zone::utc();
    }
    // SYSTEMTIME: year, month, day of week, day, hour, minute, second, ms.
    let date = |d: &[u16; 8]| SystemTime {
        month: d[1],
        day_of_week: d[2],
        day: d[3],
        hour: d[4],
        minute: d[5],
        second: d[6],
    };
    let zone = WindowsZone {
        bias: info.bias,
        standard_date: date(&info.standard_date),
        standard_bias: info.standard_bias,
        daylight_date: date(&info.daylight_date),
        daylight_bias: info.daylight_bias,
    };
    let (year, _, _) = civil(now_unix().div_euclid(DAY));
    Zone::from_windows(&zone, year)
}

#[cfg(not(any(unix, windows)))]
fn init_local() -> Zone {
    Zone::utc()
}

/// time.Local, resolved at first use and kept for the life of the process.
pub fn local() -> &'static Zone {
    static LOCAL: OnceLock<Zone> = OnceLock::new();
    LOCAL.get_or_init(init_local)
}

// ------------------------------------------------------------ formats

/// Time.MarshalJSON's content (RFC 3339, up to nine fraction digits with
/// the trailing zeros dropped) for a time carrying `zone`: "Z" at offset
/// zero, "+hh:mm" otherwise, the offset's seconds dropped.
pub fn rfc3339_nano_in(zone: &Zone, nanos: i128) -> String {
    let sec = nanos.div_euclid(NANOS) as i64;
    let frac = nanos.rem_euclid(NANOS);
    let offset = zone.offset(sec);
    let local = sec + offset;
    let (y, m, d) = civil(local.div_euclid(DAY));
    let sod = local.rem_euclid(DAY);
    let mut s = format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
        sod / 3600,
        sod / 60 % 60,
        sod % 60
    );
    if frac != 0 {
        let digits = format!("{frac:09}");
        s.push('.');
        s.push_str(digits.trim_end_matches('0'));
    }
    // Only an offset of exactly zero is "Z"; the division is Go's, toward
    // zero, so 59 seconds east prints "+00:00".
    let minutes = offset / 60;
    if offset == 0 {
        s.push('Z');
    } else {
        let abs = minutes.abs();
        s.push(if minutes < 0 { '-' } else { '+' });
        s.push_str(&format!("{:02}:{:02}", abs / 60, abs % 60));
    }
    s
}

/// json.Marshal of a `time.Now()` kept in time.Local, without the quotes.
pub fn rfc3339_nano(nanos: i128) -> String {
    rfc3339_nano_in(local(), nanos)
}

/// t.Format("2006-01-02 15:04:05") of a Unix time carrying `zone`.
pub fn sql_text_in(zone: &Zone, sec: i64) -> String {
    let (y, m, d, hh, mm, ss) = zone.fields(sec);
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02}")
}

/// `time.Now().AddDate(0, 0, days)` as an instant: the same wall clock
/// `days` calendar days away in time.Local, which is not `days` times 24
/// hours across a daylight saving change.
pub fn add_days(nanos: i128, days: i64) -> i128 {
    add_days_in(local(), nanos, days)
}

pub fn add_days_in(zone: &Zone, nanos: i128, days: i64) -> i128 {
    let sec = nanos.div_euclid(NANOS) as i64;
    i128::from(zone.add_date(sec, 0, 0, days)) * NANOS + nanos.rem_euclid(NANOS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VECTORS: &str = include_str!("../tests/localtime_go_vectors.txt");

    fn unhex(s: &str) -> Vec<u8> {
        hex::decode(s).unwrap()
    }

    /// Every zone in the Go vectors: TZif bytes loaded at the recorded
    /// moment, then offsets, time.Date, AddDate and the JSON form.
    #[test]
    fn matches_go_zone_vectors() {
        let mut zone: Option<(String, Option<Zone>)> = None;
        let mut checked = 0;
        for line in VECTORS.lines() {
            let f: Vec<&str> = line.split(' ').collect();
            match f[0] {
                "zone" => {
                    let now: i64 = f[2].parse().unwrap();
                    zone = Some((f[1].to_string(), Zone::from_tzif(&unhex(f[3]), now)));
                }
                "bad" => {
                    assert!(
                        zone.as_ref().unwrap().1.is_none(),
                        "{}",
                        zone.as_ref().unwrap().0
                    );
                    checked += 1;
                }
                "at" => {
                    let (name, z) = zone.as_ref().unwrap();
                    let z = z.as_ref().unwrap_or_else(|| panic!("{name} did not load"));
                    let sec: i64 = f[1].parse().unwrap();
                    assert_eq!(
                        z.offset(sec),
                        f[2].parse::<i64>().unwrap(),
                        "{name} at {sec}"
                    );
                    checked += 1;
                }
                "fmt" => {
                    let (name, z) = zone.as_ref().unwrap();
                    let z = z.as_ref().unwrap();
                    let sec: i64 = f[1].parse().unwrap();
                    assert_eq!(
                        rfc3339_nano_in(z, i128::from(sec) * NANOS + 123_456_700),
                        f[2],
                        "{name} at {sec}"
                    );
                    assert_eq!(sql_text_in(z, sec), f[3..].join(" "), "{name} at {sec}");
                    checked += 1;
                }
                "date" => {
                    let (name, z) = zone.as_ref().unwrap();
                    let z = z.as_ref().unwrap();
                    let n: Vec<i64> = f[1..].iter().map(|v| v.parse().unwrap()).collect();
                    assert_eq!(
                        z.date(n[0], n[1], n[2], n[3], n[4], n[5]),
                        n[6],
                        "{name} {line}"
                    );
                    checked += 1;
                }
                "add" => {
                    let (name, z) = zone.as_ref().unwrap();
                    let z = z.as_ref().unwrap();
                    let n: Vec<i64> = f[1..].iter().map(|v| v.parse().unwrap()).collect();
                    assert_eq!(z.add_date(n[0], n[1], n[2], n[3]), n[4], "{name} {line}");
                    checked += 1;
                }
                _ => {}
            }
        }
        assert!(checked > 5000, "{checked}");
    }

    /// Windows keeps one rule per zone. For the years in which that rule
    /// is the real one, the table built from it agrees with the offsets Go
    /// reads from the zone database.
    #[test]
    fn windows_rules_match_the_zone_database() {
        let rule = |month, day, hour| SystemTime {
            month,
            day_of_week: 0,
            day,
            hour,
            minute: 0,
            second: 0,
        };
        // Go's own test zones (zoneinfo_windows.go: usPacific, aus).
        let pacific = WindowsZone {
            bias: 8 * 60,
            standard_date: rule(11, 1, 2),
            standard_bias: 0,
            daylight_date: rule(3, 2, 2),
            daylight_bias: -60,
        };
        let sydney = WindowsZone {
            bias: -10 * 60,
            standard_date: rule(4, 1, 3),
            standard_bias: 0,
            daylight_date: rule(10, 1, 2),
            daylight_bias: -60,
        };
        let mut checked = 0;
        for (name, tzi) in [
            ("win America/Los_Angeles", pacific),
            ("win Australia/Sydney", sydney),
        ] {
            let z = Zone::from_windows(&tzi, 2026);
            for line in VECTORS.lines().filter(|l| l.starts_with(name)) {
                let f: Vec<&str> = line.split(' ').collect();
                let sec: i64 = f[2].parse().unwrap();
                assert_eq!(z.offset(sec), f[3].parse::<i64>().unwrap(), "{line}");
                checked += 1;
            }
            // Outside the table the first and the last zone go on.
            let far = utc_unix(1800, 7, 1, 0, 0, 0);
            assert_eq!(z.offset(far), -i64::from(tzi.bias) * 60);
            assert_eq!(z.lookup(far).1, ALPHA);
            assert_eq!(z.lookup(utc_unix(2300, 7, 1, 0, 0, 0)).2, OMEGA);
        }
        assert!(checked > 500, "{checked}");
    }

    #[test]
    fn windows_zone_without_daylight_time() {
        // Turkey: StandardDate.Month is 0, and StandardBias is ignored.
        let z = Zone::from_windows(
            &WindowsZone {
                bias: -180,
                standard_bias: 30,
                ..Default::default()
            },
            2026,
        );
        assert_eq!(z.lookup(0), (10_800, ALPHA, OMEGA));
        assert_eq!(
            rfc3339_nano_in(&z, 1_797_514_748_123_456_700),
            "2026-12-17T16:39:08.1234567+03:00"
        );
        assert_eq!(z.date(2026, 12, 17, 16, 39, 8), 1_797_514_748);
        assert_eq!(sql_text_in(&z, 1_797_514_748), "2026-12-17 16:39:08");
    }

    #[test]
    fn utc_prints_z() {
        let z = Zone::utc();
        assert_eq!(z.lookup(5), (0, ALPHA, OMEGA));
        assert_eq!(
            rfc3339_nano_in(&z, 1_797_514_748_000_000_000),
            "2026-12-17T13:39:08Z"
        );
        assert_eq!(
            add_days_in(&z, 1_797_514_748_000_000_001, -7),
            1_796_909_948_000_000_001
        );
    }

    /// initLocal's choice of file, with a made-up file system.
    #[test]
    fn unix_zone_sources() {
        let line = VECTORS
            .lines()
            .find(|l| l.starts_with("zone Europe/Istanbul "))
            .unwrap();
        let tzif = unhex(line.split(' ').nth(3).unwrap());
        let istanbul = Zone::from_tzif(&tzif, 0).unwrap();
        let fs = |have: &'static [&'static str]| {
            let tzif = tzif.clone();
            move |path: &[u8]| -> Option<Vec<u8>> {
                let path = std::str::from_utf8(path).unwrap();
                have.contains(&path).then(|| tzif.clone())
            }
        };
        let init = |tz: Option<&str>, have: &'static [&'static str]| {
            init_unix(tz.map(str::as_bytes), &fs(have), 0)
        };
        let utc = Zone::utc();
        // TZ unset: /etc/localtime, or UTC without it.
        assert_eq!(init(None, &["/etc/localtime"]), istanbul);
        assert_eq!(init(None, &["/usr/share/zoneinfo//UTC"]), utc);
        // TZ="" and TZ="UTC" never read a file.
        assert_eq!(init(Some(""), &["/etc/localtime"]), utc);
        assert_eq!(
            init(Some("UTC"), &["/usr/share/zoneinfo//UTC", "/etc/localtime"]),
            utc
        );
        assert_eq!(init(Some(":"), &["/etc/localtime"]), utc);
        // A name is looked up in the four directories, in order.
        assert_eq!(
            init(
                Some("Europe/Istanbul"),
                &["/usr/share/zoneinfo//Europe/Istanbul"]
            ),
            istanbul
        );
        assert_eq!(
            init(
                Some(":Europe/Istanbul"),
                &["/usr/lib/locale/TZ//Europe/Istanbul"]
            ),
            istanbul
        );
        assert_eq!(
            init(Some("Europe/Istanbul"), &["/etc/zoneinfo/Europe/Istanbul"]),
            istanbul
        );
        assert_eq!(init(Some("Europe/Istanbul"), &["/etc/localtime"]), utc);
        // An absolute path is read as it is, with no fallback.
        assert_eq!(init(Some("/tmp/zone"), &["/tmp/zone"]), istanbul);
        assert_eq!(init(Some(":/tmp/zone"), &["/tmp/zone"]), istanbul);
        assert_eq!(init(Some("/tmp/none"), &["/etc/localtime"]), utc);
        // A file that is not TZif is skipped; the next directory is tried.
        let mixed = |path: &[u8]| -> Option<Vec<u8>> {
            match path {
                b"/usr/share/zoneinfo//X" => Some(b"not a zone".to_vec()),
                b"/usr/share/lib/zoneinfo//X" => Some(tzif.clone()),
                _ => None,
            }
        };
        assert_eq!(init_unix(Some(b"X"), &mixed, 0), istanbul);
    }

    #[test]
    fn the_process_zone_resolves() {
        // Whatever the machine's zone is, it answers and prints.
        let now = crate::gotime::now_nanos();
        let text = rfc3339_nano(now);
        assert!(
            text.ends_with('Z')
                || text.as_bytes()[text.len() - 6] == b'+'
                || text.as_bytes()[text.len() - 6] == b'-'
        );
        assert_eq!(crate::gotime::parse_rfc3339(&text), Some(now));
    }
}
