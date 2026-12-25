//! A window and a tone for e2e/media.mjs to capture, so that no test needs to
//! look at or listen to what the person is doing.
//!
//! The window takes no focus, has no taskbar button and stays below all
//! others. It shows red, green, blue and white quarters and a stripe that
//! moves. Commands come line by line on stdin; "ok" answers each.
use std::io::{BufRead, Write};
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC};
use windows::Win32::Media::Audio::{PlaySoundW, SND_ASYNC, SND_LOOP, SND_MEMORY, SND_NODEFAULT};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{PCWSTR, w};

const TONE: f64 = 5_000.0;
/// About -56 dB.
const LEVEL: f64 = 50.0;
const RATE: u32 = 48_000;

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wide: WPARAM,
    long: LPARAM,
) -> LRESULT {
    match message {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        // SAFETY: the arguments of this call.
        _ => unsafe { DefWindowProcW(window, message, wide, long) },
    }
}

/// One second of the tone, which repeats without a seam.
fn wave() -> Vec<u8> {
    let samples = (0..RATE).flat_map(|at| {
        let angle = f64::from(at) * TONE * std::f64::consts::TAU / f64::from(RATE);
        ((angle.sin() * LEVEL).round() as i16).to_le_bytes()
    });
    let mut wave = b"RIFF\0\0\0\0WAVEfmt ".to_vec();
    wave.extend(16u32.to_le_bytes());
    for value in [1u16, 1] {
        wave.extend(value.to_le_bytes());
    }
    for value in [RATE, RATE * 2] {
        wave.extend(value.to_le_bytes());
    }
    for value in [2u16, 16] {
        wave.extend(value.to_le_bytes());
    }
    wave.extend(b"data");
    wave.extend((RATE * 2).to_le_bytes());
    wave.extend(samples);
    let length = (wave.len() as u32 - 8).to_le_bytes();
    wave[4..8].copy_from_slice(&length);
    wave
}

fn draw(window: HWND, step: i32, all: bool) {
    let mut area = RECT::default();
    // SAFETY: GDI objects made and released here, on the window's thread.
    unsafe {
        let _ = GetClientRect(window, &mut area);
        let dc = GetDC(Some(window));
        let fill = |left, top, right, bottom, colour| {
            let brush = CreateSolidBrush(COLORREF(colour));
            let area = RECT {
                left,
                top,
                right,
                bottom,
            };
            FillRect(dc, &area, brush);
            let _ = DeleteObject(brush.into());
        };
        let (x, y) = (area.right / 2, area.bottom / 2);
        if all {
            fill(0, 0, x, y, 0x00_00_FF);
            fill(x, 0, area.right, y, 0x00_FF_00);
            fill(0, y, x, area.bottom, 0xFF_00_00);
            fill(x, y, area.right, area.bottom, 0xFF_FF_FF);
        }
        let at = step.rem_euclid(area.right.max(1));
        fill(0, y - 8, area.right, y + 8, 0);
        fill(at, y - 8, at + 40, y + 8, 0x80_80_80);
        ReleaseDC(Some(window), dc);
    }
}

fn main() -> windows_core::Result<()> {
    // SAFETY: one window on this thread; the wave outlives its playing.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class = w!("HiChatTestSource");
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(procedure),
            lpszClassName: class,
            ..Default::default()
        });
        let window = CreateWindowExW(
            WS_EX_NOACTIVATE,
            class,
            w!("HiChat test source"),
            WS_POPUP,
            0,
            0,
            800,
            600,
            None,
            None,
            None,
            None,
        )?;
        let quiet = SWP_NOACTIVATE | SWP_NOMOVE;
        SetWindowPos(
            window,
            Some(HWND_BOTTOM),
            0,
            0,
            0,
            0,
            quiet | SWP_NOSIZE | SWP_SHOWWINDOW,
        )?;
        let (tx, commands) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                let _ = tx.send(line);
            }
        });
        let wave = wave();
        let (mut step, mut moving, mut all) = (0, true, true);
        println!("ok");
        loop {
            let mut message = MSG::default();
            while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&message);
            }
            let line = match commands.try_recv() {
                Ok(line) => line,
                // Whoever started this is gone.
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                Err(mpsc::TryRecvError::Empty) => {
                    if moving || all {
                        draw(window, step, all);
                        step += 8;
                        all = false;
                    }
                    if DwmFlush().is_err() {
                        std::thread::sleep(Duration::from_millis(8));
                    }
                    continue;
                }
            };
            let mut words = line.split(' ');
            match words.next().unwrap_or_default() {
                "size" => {
                    let mut side = || words.next().and_then(|w| w.parse().ok()).unwrap_or(100);
                    let (x, y) = (side(), side());
                    SetWindowPos(window, None, 0, 0, x, y, quiet | SWP_NOZORDER)?;
                    all = true;
                }
                "minimise" => {
                    let _ = ShowWindow(window, SW_SHOWMINNOACTIVE);
                }
                "restore" => {
                    let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                    SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, quiet | SWP_NOSIZE)?;
                    all = true;
                }
                "still" => moving = false,
                "move" => moving = true,
                "tone" => {
                    let flags = SND_MEMORY | SND_ASYNC | SND_LOOP | SND_NODEFAULT;
                    let _ = PlaySoundW(PCWSTR(wave.as_ptr().cast()), None, flags);
                }
                "silence" => {
                    let _ = PlaySoundW(PCWSTR::null(), None, SND_NODEFAULT);
                }
                "close" => {
                    let _ = DestroyWindow(window);
                    moving = false;
                }
                _ => println!("unknown"),
            }
            println!("ok");
            let _ = std::io::stdout().flush();
        }
    }
}
