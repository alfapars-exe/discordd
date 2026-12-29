//! The two ways the shell writes a time.
use windows::Win32::Foundation::SYSTEMTIME;
use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};

fn iso(t: &SYSTEMTIME) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

fn stamp(t: &SYSTEMTIME) -> String {
    format!(
        "{:04}{:02}{:02}-{:02}{:02}{:02}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    )
}

/// As JavaScript's `toISOString`.
pub fn iso_now() -> String {
    // SAFETY: fills a value of its own.
    iso(&unsafe { GetSystemTime() })
}

/// Local time, for file names.
pub fn local_stamp() -> String {
    // SAFETY: fills a value of its own.
    stamp(&unsafe { GetLocalTime() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_padded() {
        let time = SYSTEMTIME {
            wYear: 2026,
            wMonth: 1,
            wDay: 3,
            wHour: 4,
            wMinute: 5,
            wSecond: 6,
            wMilliseconds: 7,
            ..Default::default()
        };
        assert_eq!(iso(&time), "2026-01-03T04:05:06.007Z");
        assert_eq!(stamp(&time), "20260103-040506");
    }
}
