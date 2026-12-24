//! A transparent, topmost, click-through window over the main one: what the
//! game overlay needs. Reads the screen itself instead of trusting the flags.
use crate::scheme;
use serde_json::json;
use tauri::{Manager, WebviewUrl, WebviewWindowBuilder};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowLongPtrW, WindowFromPoint, GA_ROOT,
    GWL_EXSTYLE,
};

fn look(x: i32, y: i32) -> (HWND, [u32; 3]) {
    unsafe {
        let dc = GetDC(None);
        let c = GetPixel(dc, x, y).0;
        ReleaseDC(None, dc);
        (GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT), [c & 255, c >> 8 & 255, c >> 16 & 255])
    }
}

#[tauri::command]
pub async fn overlay_trial(window: tauri::WebviewWindow) -> Result<serde_json::Value, String> {
    let app = window.app_handle().clone();
    let text = |e: tauri::Error| e.to_string();
    window.set_always_on_top(true).map_err(text)?;
    window.set_focus().map_err(text)?;
    std::thread::sleep(std::time::Duration::from_millis(400));
    let main = window.hwnd().map_err(text)?;
    let at = window.inner_position().map_err(text)?;
    let before = unsafe { GetForegroundWindow() };

    let (tx, rx) = std::sync::mpsc::channel();
    window.with_webview(move |w| {
        let made = (|| {
            let overlay = WebviewWindowBuilder::new(&app, "overlay", WebviewUrl::External("about:blank".parse().unwrap()))
                .transparent(true)
                .decorations(false)
                .shadow(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(false)
                .focusable(false)
                .resizable(false)
                .visible(false)
                .with_environment(w.environment())
                .build()?;
            overlay.set_size(tauri::PhysicalSize::new(300, 400))?;
            overlay.set_position(at)?;
            overlay.set_ignore_cursor_events(true)?;
            let root = std::env::var("TRIAL_PAGE").unwrap();
            overlay.with_webview(move |o| {
                scheme::serve(&o.controller(), &o.environment(), root.into(), "overlay.html").expect("scheme");
            })?;
            Ok::<_, tauri::Error>(overlay)
        })();
        let _ = tx.send(made);
    })
    .map_err(text)?;
    let overlay = rx.recv().map_err(|e| e.to_string())?.map_err(text)?;
    std::thread::sleep(std::time::Duration::from_millis(1500));
    overlay.show().map_err(text)?;
    std::thread::sleep(std::time::Duration::from_millis(1200));

    let own = overlay.hwnd().map_err(text)?;
    let name = |h: HWND| {
        if h == main {
            return "main".to_string();
        }
        if h == own {
            return "overlay".to_string();
        }
        let mut class = [0u16; 64];
        let length = unsafe { GetClassNameW(h, &mut class) } as usize;
        format!("other: {}", String::from_utf16_lossy(&class[..length]))
    };
    let style = |h| format!("{:#x}", unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) });
    let (solid, half, empty) = ((at.x + 50, at.y + 50), (at.x + 50, at.y + 150), (at.x + 50, at.y + 300));
    let through = [solid, half, empty].map(|(x, y)| look(x, y));
    let after = unsafe { GetForegroundWindow() };
    overlay.set_ignore_cursor_events(false).map_err(text)?;
    std::thread::sleep(std::time::Duration::from_millis(300));
    let active = look(solid.0, solid.1);
    let result = json!({
        "focus_before": name(before), "focus_after_show": name(after),
        "solid_red_pixel": through[0].1, "half_blue_over_green_pixel": through[1].1, "empty_pixel": through[2].1,
        "click_through_hits": through.iter().map(|(h, _)| name(*h)).collect::<Vec<_>>(),
        "interactive_hits": name(active.0),
        "ex_style": { "main": style(main), "overlay": style(own) },
        "url": overlay.url().map_err(text)?.to_string(),
    });
    window.set_always_on_top(false).map_err(text)?;
    overlay.close().map_err(text)?;
    Ok(result)
}
