//! What a support bundle says about this computer. Port of `buildSystemInfo`
//! in electron/diagnostic-bundle.ts.
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::Instant;
use tauri::AppHandle;
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_core::{HSTRING, PCWSTR};

use crate::win;

static STARTED: OnceLock<Instant> = OnceLock::new();

pub const ARCH: &str = if cfg!(target_arch = "x86_64") {
    "x64"
} else {
    std::env::consts::ARCH
};

/// Also the first line of every run's log.
pub fn session(version: &str) -> Value {
    STARTED.get_or_init(Instant::now);
    json!({
        "appVersion": version,
        "platform": "win32",
        "arch": ARCH,
        "shell": "tauri",
        "tauri": tauri::VERSION,
        "webview2": tauri::webview_version().ok(),
        "packaged": !cfg!(debug_assertions),
    })
}

fn wide(text: &[u16]) -> String {
    let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
    String::from_utf16_lossy(&text[..end])
}

fn machine_text(key: &str, name: &str) -> String {
    let mut text = [0u16; 256];
    let mut bytes = u32::try_from(size_of_val(&text)).unwrap_or(0);
    // SAFETY: `bytes` is the buffer's size.
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &HSTRING::from(key),
            &HSTRING::from(name),
            RRF_RT_REG_SZ,
            None,
            Some(text.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if read.is_ok() {
        wide(&text).trim().into()
    } else {
        String::new()
    }
}

/// Total and free, in megabytes.
fn memory() -> (u64, u64) {
    let mut status = MEMORYSTATUSEX {
        dwLength: u32::try_from(size_of::<MEMORYSTATUSEX>()).unwrap_or(0),
        ..Default::default()
    };
    // SAFETY: `status` has its size set and is writable.
    let _ = unsafe { GlobalMemoryStatusEx(&mut status) };
    (status.ullTotalPhys >> 20, status.ullAvailPhys >> 20)
}

fn locale() -> String {
    let mut name = [0u16; 85];
    // SAFETY: writes at most the slice's length.
    unsafe { GetUserDefaultLocaleName(&mut name) };
    wide(&name)
}

/// Each adapter once, although it is listed for every output.
fn gpus() -> Vec<Value> {
    let mut found: Vec<Value> = Vec::new();
    for index in 0..64 {
        let mut device = DISPLAY_DEVICEW {
            cb: u32::try_from(size_of::<DISPLAY_DEVICEW>()).unwrap_or(0),
            ..Default::default()
        };
        // SAFETY: `device` has its size set and is writable.
        if !unsafe { EnumDisplayDevicesW(PCWSTR::null(), index, &mut device, 0) }.as_bool() {
            break;
        }
        let gpu = json!({ "name": wide(&device.DeviceString), "id": wide(&device.DeviceID) });
        if !found.contains(&gpu) {
            found.push(gpu);
        }
    }
    found
}

fn displays(app: &AppHandle) -> Vec<Value> {
    let primary = app.primary_monitor().ok().flatten();
    let primary = primary.as_ref().and_then(|m| m.name());
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(|monitor| {
            let scale = monitor.scale_factor();
            let points = |pixels: u32| (f64::from(pixels) / scale).round();
            json!({
                "id": monitor.name(),
                "primary": monitor.name() == primary,
                "width": points(monitor.size().width),
                "height": points(monitor.size().height),
                "scaleFactor": scale,
                "refreshRate": monitor.name().map(|name| win::refresh_rate(name)),
            })
        })
        .collect()
}

pub fn collect(app: &AppHandle, logs_dir: &str) -> Value {
    let (total, free) = memory();
    let build = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
    let mut info = session(&app.package_info().version.to_string());
    let more = json!({
        "osType": "Windows_NT",
        "osRelease": format!("10.0.{}", machine_text(build, "CurrentBuildNumber")),
        "cpuModel": machine_text(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString"),
        "cpuCount": std::thread::available_parallelism().map_or(0, usize::from),
        "totalMemMB": total,
        "freeMemMB": free,
        "uptimeSec": STARTED.get().map_or(0, |at| at.elapsed().as_secs()),
        "locale": locale(),
        "logsDir": logs_dir,
        "displays": displays(app),
        "gpu": gpus(),
    });
    if let (Value::Object(info), Value::Object(more)) = (&mut info, more) {
        info.extend(more);
    }
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_answers() {
        let (total, free) = memory();
        assert!(total > free && free > 0);
        assert!(!locale().is_empty());
        let build = machine_text(
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion",
            "CurrentBuildNumber",
        );
        assert!(build.parse::<u32>().is_ok(), "{build}");
        assert_eq!(machine_text(r"SOFTWARE\Microsoft", "no such value"), "");
    }
}
