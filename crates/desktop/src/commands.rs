//! What the page may ask for. Every command checks its caller and its input
//! first, as the Electron handlers do; Tauri's capability has already matched
//! the window and the origin of the message.
use serde_json::{Value, json};
use tauri::image::Image;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, State, UserAttentionType, WebviewWindow};

use crate::leases::Binding;
use crate::navigation::is_app_url;
use crate::settings::Settings;
use crate::window::MAIN;
use crate::{Shell, tray, validate, win};

const MAX_BADGE_COUNT: f64 = 99_999.0;
const MAX_BADGE_ICON: usize = 256 * 1024;
const MAX_BADGE_PIXELS: u32 = 256;
const MAX_CLIPBOARD: usize = 10 * 1024 * 1024;

pub type Answer<T> = Result<T, String>;

pub fn trusted(window: &WebviewWindow) -> Answer<()> {
    if window.label() == MAIN && window.url().is_ok_and(|url| is_app_url(&url)) {
        Ok(())
    } else {
        Err("Untrusted IPC sender.".into())
    }
}

pub fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

#[tauri::command]
pub fn get_version(window: WebviewWindow) -> Answer<String> {
    trusted(&window)?;
    Ok(window.package_info().version.to_string())
}

/// The new process waits for this one, so this one ends only if it started.
#[tauri::command]
pub fn relaunch(window: WebviewWindow, app: AppHandle) -> Answer<()> {
    trusted(&window)?;
    let exe = std::env::current_exe().map_err(failed)?;
    std::process::Command::new(exe)
        .arg(format!("{}{}", crate::RELAUNCH_FROM, std::process::id()))
        .spawn()
        .map_err(failed)?;
    crate::quit(&app);
    Ok(())
}

#[tauri::command]
pub fn minimize_window(window: WebviewWindow) -> Answer<()> {
    trusted(&window)?;
    window.minimize().map_err(failed)
}

#[tauri::command]
pub fn maximize_window(window: WebviewWindow) -> Answer<()> {
    trusted(&window)?;
    if window.is_maximized().map_err(failed)? {
        window.unmaximize().map_err(failed)
    } else {
        window.maximize().map_err(failed)
    }
}

#[tauri::command]
pub fn close_window(window: WebviewWindow) -> Answer<()> {
    trusted(&window)?;
    window.close().map_err(failed)
}

/// One subscription for the page; the adapter shares it between listeners.
#[tauri::command]
pub fn subscribe_maximized(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    channel: Channel<bool>,
) -> Answer<()> {
    trusted(&window)?;
    shell.subscribe(channel);
    Ok(())
}

#[tauri::command]
pub fn get_app_settings(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<Value> {
    trusted(&window)?;
    let at_login = win::starts_at_login(&shell.run_name());
    Ok(shell.settings().snapshot(at_login))
}

#[tauri::command]
pub fn set_app_setting(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    key: Value,
    value: Value,
) -> Answer<()> {
    trusted(&window)?;
    let (key, value) = Settings::check(&key, &value)?;
    if key == "openAtLogin" && !shell.identity.hooked(&format!("start-at-login {value}")) {
        win::set_start_at_login(&shell.run_name(), value).map_err(failed)?;
    }
    shell.settings().set(key, value)
}

#[tauri::command]
pub fn write_clipboard(window: WebviewWindow, shell: State<'_, Shell>, text: Value) -> Answer<()> {
    trusted(&window)?;
    let text = validate::string(&text, "clipboard text", MAX_CLIPBOARD)?;
    if shell.identity.hooked("write-clipboard") {
        return Ok(());
    }
    win::write_clipboard(window.hwnd().map_err(failed)?, text).map_err(failed)
}

/// Width and height come first in a PNG; looking at them costs nothing,
/// decoding a huge one would.
fn badge_png(url: &str) -> Answer<Vec<u8>> {
    let data = url
        .strip_prefix("data:image/png;base64,")
        .ok_or("iconDataURL must be a PNG")?;
    let png = win::decode_base64(data).map_err(failed)?;
    let side = |at: usize| {
        let bytes = png.get(at..at + 4)?;
        Some(u32::from_be_bytes(bytes.try_into().ok()?))
    };
    match (side(16), side(20)) {
        (Some(width), Some(height))
            if png.starts_with(b"\x89PNG\r\n\x1a\n")
                && (1..=MAX_BADGE_PIXELS).contains(&width)
                && (1..=MAX_BADGE_PIXELS).contains(&height) =>
        {
            Ok(png)
        }
        _ => Err("iconDataURL must be a small PNG".into()),
    }
}

/// The count to show and the icon for it, if there is one to draw.
fn check_badge(count: &Value, icon: &Value) -> Answer<(u32, Option<Vec<u8>>)> {
    let count = validate::finite_number(count, "badge count", 0.0, MAX_BADGE_COUNT)?;
    let icon = if icon.is_null() {
        ""
    } else {
        let icon = validate::string(icon, "iconDataURL", MAX_BADGE_ICON)?;
        if !icon.starts_with("data:image/") {
            return Err("iconDataURL must be a data:image/* URL".into());
        }
        icon
    };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let count = count as u32;
    let png = if count == 0 || icon.is_empty() {
        None
    } else {
        Some(badge_png(icon)?)
    };
    Ok((count, png))
}

#[tauri::command]
pub fn set_badge_count(
    window: WebviewWindow,
    app: AppHandle,
    count: Value,
    icon: Value,
) -> Answer<()> {
    trusted(&window)?;
    let (count, png) = check_badge(&count, &icon)?;
    let image = png
        .map(|png| Image::from_bytes(&png).map(Image::to_owned))
        .transpose()
        .map_err(failed)?;
    window.set_overlay_icon(image).map_err(failed)?;
    tray::set_unread(&app, count).map_err(failed)
}

#[tauri::command]
pub fn flash_frame(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<()> {
    trusted(&window)?;
    if window.is_focused().map_err(failed)? || shell.identity.hooked("flash-frame") {
        return Ok(());
    }
    window
        .request_user_attention(Some(UserAttentionType::Informational))
        .map_err(failed)
}

/// Real pixels of the screen the window is on.
#[tauri::command]
pub fn get_display_info(window: WebviewWindow) -> Answer<Value> {
    trusted(&window)?;
    let current = window.current_monitor().map_err(failed)?;
    let monitor = match current {
        Some(monitor) => monitor,
        None => window
            .primary_monitor()
            .map_err(failed)?
            .ok_or("no display")?,
    };
    Ok(json!({
        "width": monitor.size().width,
        "height": monitor.size().height,
        "refreshRate": monitor.name().map_or(0, |name| win::refresh_rate(name)),
        "scaleFactor": monitor.scale_factor(),
        "monitorCount": window.available_monitors().map_err(failed)?.len(),
    }))
}

#[tauri::command]
pub fn reserve_api_request(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    binding: Value,
) -> Answer<String> {
    trusted(&window)?;
    let binding: Binding =
        serde_json::from_value(binding).map_err(|_| "Invalid API request registration")?;
    shell.relay.leases.reserve(MAIN, &binding)
}

#[tauri::command]
pub fn cancel_api_request(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
) -> Answer<bool> {
    trusted(&window)?;
    shell.relay.leases.cancel(MAIN, id.as_str().unwrap_or(""))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOT: &str = "data:image/png;base64,\
         iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";

    #[test]
    fn a_badge_needs_a_count_and_a_small_png() {
        let (count, png) = check_badge(&json!(3), &json!(DOT)).expect("badge");
        assert_eq!(count, 3);
        assert!(png.is_some());
        assert_eq!(check_badge(&json!(0), &json!(DOT)), Ok((0, None)));
        assert_eq!(check_badge(&json!(3), &json!(null)), Ok((3, None)));
    }

    #[test]
    fn bad_badges_are_refused() {
        let huge = win_base64_header(5000);
        for (count, icon) in [
            (json!(-1), json!(null)),
            (json!(100_000), json!(null)),
            (json!("3"), json!(null)),
            (json!(null), json!(null)),
            (json!(1), json!(5)),
            (json!(1), json!("https://evil.example/x.png")),
            (json!(1), json!("javascript:alert(1)")),
            (json!(1), json!("data:text/html,x")),
            (
                json!(1),
                json!(format!(
                    "data:image/png;base64,{}",
                    "A".repeat(MAX_BADGE_ICON)
                )),
            ),
            (json!(1), json!("data:image/png;base64,AAAA")),
            (json!(1), json!(huge)),
        ] {
            assert!(check_badge(&count, &icon).is_err(), "{count}");
        }
    }

    /// The dot above with another width: 5000 is 0x00001388.
    fn win_base64_header(width: u32) -> String {
        assert_eq!(width, 5000);
        DOT.replace("AAAADUlIRFIAAAAB", "AAAADUlIRFIAABOI")
            .replace("AAAANSUhEUgAAAAEAAAAB", "AAAANSUhEUgAAE4gAAAAB")
    }
}
