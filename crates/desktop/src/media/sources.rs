//! The screens and windows a person can choose from.
//!
//! Names and previews go to the picker and nowhere else; no message of this
//! file or its callers may contain one.
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS,
    DeleteDC, DeleteObject, EnumDisplayMonitors, GetDC, GetMonitorInfoW, HALFTONE, HDC, HMONITOR,
    MONITORINFO, ReleaseDC, SRCCOPY, SelectObject, SetStretchBltMode, StretchBlt,
};
use windows::Win32::Security::Cryptography::{
    CRYPT_STRING, CRYPT_STRING_BASE64, CRYPT_STRING_NOCRLF, CryptBinaryToStringA,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GW_OWNER, GWL_EXSTYLE, GetClassNameW, GetShellWindow, GetWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, InternalGetWindowText, IsHungAppWindow, IsIconic,
    IsWindow, IsWindowVisible, MONITORINFOF_PRIMARY, WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
};
use windows_core::{BOOL, PSTR};

use super::native::Mta;
use super::picker::{Listing, Previewing};
use super::video::{self, Device, Path, Session};

/// Below the picker's own limit, so that slow windows cost only their own
/// previews.
const PREVIEWS_LIMIT: Duration = Duration::from_millis(1_800);
const BATCH: usize = 8;
const BATCH_LIMIT: Duration = Duration::from_millis(300);

/// Handles as numbers: they are only names for things of other processes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Screen { handle: isize },
    Window { handle: isize, pid: u32 },
}

impl Target {
    pub fn monitor(self) -> HMONITOR {
        match self {
            Self::Screen { handle } | Self::Window { handle, .. } => HMONITOR(handle as _),
        }
    }

    pub fn window(self) -> HWND {
        match self {
            Self::Screen { handle } | Self::Window { handle, .. } => HWND(handle as _),
        }
    }

    /// Windows reuses handles, so the process counts too.
    pub fn exists(self) -> bool {
        match self {
            Self::Screen { .. } => screen_info(self.monitor()).is_some(),
            // SAFETY: any number may be asked about.
            Self::Window { pid, .. } => unsafe {
                IsWindow(Some(self.window())).as_bool() && process(self.window()) == pid
            },
        }
    }

    pub fn minimised(self) -> bool {
        // SAFETY: as above.
        matches!(self, Self::Window { .. }) && unsafe { IsIconic(self.window()) }.as_bool()
    }

    pub fn is_screen(self) -> bool {
        matches!(self, Self::Screen { .. })
    }
}

/// No Debug, so that no message can print a name by accident.
#[derive(Clone)]
pub struct Source {
    pub id: String,
    pub name: String,
    /// A data: address, or empty.
    pub thumbnail: String,
    pub target: Target,
}

/// Which sources exist for this run. Tests must not see the person's screen.
#[derive(Clone, Copy, Debug, Default)]
pub struct Filter {
    pub only_pid: Option<u32>,
    /// With `only_pid`: also screens, never with a preview.
    pub screens: bool,
}

fn process(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: the out parameter is a local.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    pid
}

fn screen_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the out parameter is a local with its size set.
    unsafe { GetMonitorInfoW(monitor, &mut info) }
        .as_bool()
        .then_some(info)
}

unsafe extern "system" fn add_screen(monitor: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
    // SAFETY: `screens` passes a Vec that outlives the enumeration.
    unsafe { &mut *(all.0 as *mut Vec<HMONITOR>) }.push(monitor);
    true.into()
}

unsafe extern "system" fn add_window(window: HWND, all: LPARAM) -> BOOL {
    // SAFETY: as in `add_screen`.
    unsafe { &mut *(all.0 as *mut Vec<HWND>) }.push(window);
    true.into()
}

fn screens() -> Vec<Source> {
    let mut found: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback runs only during the call.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(add_screen),
            LPARAM(&raw mut found as isize),
        );
    }
    // The main one first, then from left to right.
    found.sort_by_key(|monitor| {
        screen_info(*monitor).map(|info| {
            let main = info.dwFlags & MONITORINFOF_PRIMARY != 0;
            (!main, info.rcMonitor.left, info.rcMonitor.top)
        })
    });
    let several = found.len() > 1;
    let source = |(at, monitor): (usize, HMONITOR)| Source {
        id: format!("screen:{at}:0"),
        name: if several {
            format!("Screen {}", at + 1)
        } else {
            "Entire screen".into()
        },
        thumbnail: String::new(),
        target: Target::Screen {
            handle: monitor.0 as isize,
        },
    };
    found.into_iter().enumerate().map(source).collect()
}

/// The name of a window a person would call one, or None.
fn shareable(window: HWND) -> Option<String> {
    // SAFETY: questions about a window of another process. None of them
    // sends it a message, so a hung one cannot hold this thread.
    unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || window == GetShellWindow()
            || IsHungAppWindow(window).as_bool()
        {
            return None;
        }
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let owned = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.is_invalid());
        if style & WS_EX_TOOLWINDOW.0 != 0 || (owned && style & WS_EX_APPWINDOW.0 == 0) {
            return None;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast(),
            size_of::<u32>() as u32,
        );
        let mut text = [0u16; 256];
        let class = GetClassNameW(window, &mut text) as usize;
        let class = String::from_utf16_lossy(&text[..class]);
        if cloaked != 0 || class == "Progman" || class == "Button" {
            return None;
        }
        let name = InternalGetWindowText(window, &mut text).max(0) as usize;
        let name = String::from_utf16_lossy(&text[..name]);
        (!name.trim().is_empty()).then_some(name)
    }
}

fn windows(only: Option<u32>) -> Vec<Source> {
    let mut found: Vec<HWND> = Vec::new();
    // SAFETY: the callback runs only during the call.
    unsafe {
        let _ = EnumWindows(Some(add_window), LPARAM(&raw mut found as isize));
    }
    let source = |window: HWND| {
        let pid = process(window);
        if only.is_some_and(|only| only != pid) {
            return None;
        }
        let handle = window.0 as isize;
        Some(Source {
            id: format!("window:{handle}:0"),
            name: shareable(window)?,
            thumbnail: String::new(),
            target: Target::Window { handle, pid },
        })
    };
    found.into_iter().filter_map(source).collect()
}

/// Starts looking on a thread of its own. A dropped receiver does not stop
/// it, but it ends by its own limits.
pub fn list(filter: Filter, size: (u32, u32), previewing: Option<Previewing>) -> Listing {
    let (tx, rx) = tokio::sync::oneshot::channel();
    // When the thread cannot start, `tx` is dropped, which is an answer.
    let _ = std::thread::Builder::new()
        .name("sources".into())
        .spawn(move || {
            let mut all = if filter.only_pid.is_none() || filter.screens {
                screens()
            } else {
                Vec::new()
            };
            all.extend(windows(filter.only_pid));
            if previewing.is_some() {
                preview(&mut all, size, filter.only_pid.is_none());
            }
            drop(previewing);
            let _ = tx.send(Ok(all));
        });
    rx
}

fn preview(all: &mut [Source], size: (u32, u32), with_screens: bool) {
    let started = Instant::now();
    if with_screens {
        for source in all.iter_mut().filter(|source| source.target.is_screen()) {
            source.thumbnail = screen_picture(source.target.monitor(), size)
                .and_then(|(size, pixels)| data_url(size, &pixels))
                .unwrap_or_default();
        }
    }
    // Otherwise a yellow frame would flash around every window.
    if !video::borderless() {
        return;
    }
    let Ok(_mta) = Mta::enter() else { return };
    let Ok(device) = Device::new(Path::Gpu) else {
        return;
    };
    let mut windows: Vec<_> = all
        .iter_mut()
        .filter(|source| !source.target.is_screen())
        .collect();
    for batch in windows.chunks_mut(BATCH) {
        if started.elapsed() > PREVIEWS_LIMIT {
            return;
        }
        // One message per frame; the sender lives in Windows' handler.
        let (tx, rx) = mpsc::channel();
        let mut waiting: Vec<_> = batch
            .iter_mut()
            .filter_map(|source| {
                let tx = tx.clone();
                let arrived = Box::new(move || {
                    let _ = tx.send(());
                });
                let item = video::item(source.target).ok()?;
                let session = Session::start(&device, &item, false, Some(arrived)).ok()?;
                Some((source, session))
            })
            .collect();
        drop(tx);
        let end = Instant::now() + BATCH_LIMIT;
        while !waiting.is_empty() {
            if rx
                .recv_timeout(end.saturating_duration_since(Instant::now()))
                .is_err()
            {
                break;
            }
            waiting.retain_mut(|(source, session)| {
                let Ok(Some(frame)) = session.newest() else {
                    return true;
                };
                let picture = device.picture(&frame, |content| shrink(content, size));
                source.thumbnail = picture
                    .ok()
                    .and_then(|(size, pixels)| data_url(size, &pixels))
                    .unwrap_or_default();
                false
            });
        }
    }
}

/// Into the box, keeping the shape.
fn shrink(source: (u32, u32), limit: (u32, u32)) -> (u32, u32) {
    let (width, height) = (f64::from(source.0.max(1)), f64::from(source.1.max(1)));
    let scale = (f64::from(limit.0) / width)
        .min(f64::from(limit.1) / height)
        .min(1.0);
    let side = |own: f64| ((own * scale).round() as u32).max(1);
    (side(width), side(height))
}

/// By GDI: works on every version of Windows and draws no frame.
fn screen_picture(monitor: HMONITOR, limit: (u32, u32)) -> Option<((u32, u32), Vec<u8>)> {
    let area = screen_info(monitor)?.rcMonitor;
    let own = (
        (area.right - area.left) as u32,
        (area.bottom - area.top) as u32,
    );
    let size = shrink(own, limit);
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size.0 as i32,
            // Negative: the first row is the top one.
            biHeight: -(size.1 as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits = std::ptr::null_mut();
    // SAFETY: everything made here is released here, the bitmap after its
    // pixels were copied out of it; `bits` is width x height x 4 bytes.
    unsafe {
        let screen = GetDC(None);
        let memory = CreateCompatibleDC(Some(screen));
        let bitmap = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0);
        let pixels = bitmap.ok().and_then(|bitmap| {
            let before = SelectObject(memory, bitmap.into());
            SetStretchBltMode(memory, HALFTONE);
            let drawn = StretchBlt(
                memory,
                0,
                0,
                size.0 as i32,
                size.1 as i32,
                Some(screen),
                area.left,
                area.top,
                own.0 as i32,
                own.1 as i32,
                SRCCOPY,
            );
            let len = size.0 as usize * size.1 as usize * 4;
            let pixels = drawn
                .as_bool()
                .then(|| std::slice::from_raw_parts(bits.cast::<u8>(), len).to_vec());
            SelectObject(memory, before);
            let _ = DeleteObject(bitmap.into());
            pixels
        });
        let _ = DeleteDC(memory);
        ReleaseDC(None, screen);
        pixels.map(|pixels| (size, pixels))
    }
}

/// BGR0 as a PNG in a data: address.
fn data_url((width, height): (u32, u32), pixels: &[u8]) -> Option<String> {
    let rgb: Vec<u8> = pixels
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|pixel| [pixel[2], pixel[1], pixel[0]])
        .collect();
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, width, height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&rgb).ok()?;
    writer.finish().ok()?;
    let mut text = vec![0u8; png.len().div_ceil(3) * 4 + 1];
    let mut len = text.len() as u32;
    // SAFETY: `len` is the buffer's size, and then what was written.
    unsafe {
        CryptBinaryToStringA(
            &png,
            CRYPT_STRING(CRYPT_STRING_BASE64.0 | CRYPT_STRING_NOCRLF),
            Some(PSTR(text.as_mut_ptr())),
            &mut len,
        )
    }
    .ok()
    .ok()?;
    text.truncate(len as usize);
    Some(format!(
        "data:image/png;base64,{}",
        String::from_utf8(text).ok()?
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::decode_base64;

    #[test]
    fn previews_keep_their_shape_and_are_real_pngs() {
        assert_eq!(shrink((1920, 1080), (240, 135)), (240, 135));
        assert_eq!(shrink((1000, 2000), (240, 135)), (68, 135));
        assert_eq!(shrink((20, 10), (240, 135)), (20, 10));
        assert_eq!(shrink((0, 0), (240, 135)), (1, 1));

        let url = data_url((2, 1), &[1, 2, 3, 0, 4, 5, 6, 0]).expect("png");
        let png = decode_base64(url.strip_prefix("data:image/png;base64,").expect("prefix"));
        let png = png.expect("base64");
        let mut reader = png::Decoder::new(std::io::Cursor::new(png))
            .read_info()
            .expect("info");
        let mut pixels = [0; 6];
        reader.next_frame(&mut pixels).expect("frame");
        assert_eq!(pixels, [3, 2, 1, 6, 5, 4]);
    }

    #[test]
    fn a_target_that_is_not_there() {
        assert!(!Target::Window { handle: 0, pid: 0 }.exists());
        assert!(!Target::Screen { handle: 0 }.exists());
        let ours = windows(Some(0));
        assert!(ours.is_empty());
    }
}
