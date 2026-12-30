//! Tray icon. Port of electron/tray.ts.
use tauri::menu::{Menu, MenuBuilder, MenuItemBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Wry};

use crate::window::{TITLE, show};

const TRAY: &str = "main";
const SHOW: &str = "show";
const QUIT: &str = "quit";
const UPDATE: &str = "update";

fn menu(app: &AppHandle, update: Option<&str>) -> tauri::Result<Menu<Wry>> {
    let mut menu = MenuBuilder::<Wry, _>::new(app);
    if let Some(version) = update {
        let label = format!("🔄 v{version} — Yeniden Başlat ve Güncelle");
        menu = menu
            .item(&MenuItemBuilder::with_id(UPDATE, label).build(app)?)
            .separator();
    }
    menu.item(&MenuItemBuilder::with_id(SHOW, "Göster").build(app)?)
        .item(&MenuItemBuilder::with_id(QUIT, "Çıkış").build(app)?)
        .build()
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = menu(app, None)?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .tooltip(TITLE)
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            SHOW => show(app),
            QUIT => crate::quit(app),
            UPDATE => crate::update_commands::request(app),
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

/// Somebody who only sees the tray would otherwise never hear of it.
pub fn set_update_ready(app: &AppHandle, version: &str) -> tauri::Result<()> {
    let Some(tray) = app.tray_by_id(TRAY) else {
        return Ok(());
    };
    tray.set_menu(Some(menu(app, Some(version))?))?;
    tray.set_tooltip(Some(format!("{TITLE} — v{version} hazır, yeniden başlat")))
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
