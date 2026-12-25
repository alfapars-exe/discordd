//! Tray icon. Port of electron/tray.ts, without the update entry.
use tauri::menu::{MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Wry};

use crate::window::{TITLE, show};

const TRAY: &str = "main";
const SHOW: &str = "show";
const QUIT: &str = "quit";

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = MenuBuilder::<Wry, _>::new(app)
        .item(&MenuItemBuilder::with_id(SHOW, "Göster").build(app)?)
        .item(&MenuItemBuilder::with_id(QUIT, "Çıkış").build(app)?)
        .build()?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .tooltip(TITLE)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            SHOW => show(app),
            QUIT => crate::quit(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

pub fn set_unread(app: &AppHandle, count: u32) -> tauri::Result<()> {
    let text = if count > 0 {
        format!("{TITLE} ({count})")
    } else {
        TITLE.into()
    };
    app.tray_by_id(TRAY)
        .map_or(Ok(()), |tray| tray.set_tooltip(Some(text)))
}
