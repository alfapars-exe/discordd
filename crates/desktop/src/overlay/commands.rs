//! What the main window's page and the overlay's own pages may ask for. Port
//! of electron/overlay-action-ipc.ts, overlay-control-ipc.ts and the overlay's
//! part of ipc-handlers.ts.
//!
//! capabilities/overlay.json lists what an overlay window may call at all.
//! Each command still looks at its caller itself.
use serde_json::Value;
use tauri::{State, WebviewWindow};

use super::driver::{Caller, Page};
use super::hud::Id;
use crate::Shell;
use crate::commands::{Answer, trusted};
use crate::navigation::is_app_url;

/// The overlay window that calls.
fn overlay_window(window: &WebviewWindow) -> Answer<Id> {
    Id::parse(window.label())
        .filter(|_| window.url().is_ok_and(|url| is_app_url(&url)))
        .ok_or_else(|| "Untrusted IPC sender.".into())
}

fn caller(window: &WebviewWindow) -> Answer<Caller> {
    match overlay_window(window) {
        Ok(id) => Ok(Caller::Overlay(id)),
        Err(_) => trusted(window).map(|()| Caller::Main),
    }
}

/// One subscription for each page; the adapter shares it between listeners.
#[tauri::command]
pub fn subscribe_overlay(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    channel: Page,
) -> Answer<()> {
    match caller(&window)? {
        Caller::Main => shell.overlay.subscribe_main(channel),
        Caller::Overlay(id) => shell.overlay.subscribe(id, channel),
    }
    Ok(())
}

/// Commands of the main window's page.
macro_rules! main_commands {
    ($($name:ident($($argument:ident),*) -> $answer:ty = $method:ident;)*) => {$(
        #[tauri::command]
        pub fn $name(
            window: WebviewWindow,
            shell: State<'_, Shell>,
            $($argument: Value),*
        ) -> Answer<$answer> {
            trusted(&window)?;
            Ok(shell.overlay.$method($(&$argument),*))
        }
    )*};
}

main_commands! {
    voice_overlay_snapshot(snapshot) -> bool = snapshot;
    clear_overlay_game_notices() -> () = clear_notices;
    set_overlay_shortcut(binding) -> bool = set_shortcut;
    reset_overlay_layout() -> bool = reset_layout;
    open_overlay_media_lease(lease) -> bool = open_lease;
    get_overlay_media_availability() -> Value = availability;
    confirm_overlay_open_inbox(session) -> bool = confirm_inbox;
    confirm_overlay_prepare_notification_reply(request) -> bool = confirm_reply;
    confirm_overlay_open_chat(session) -> bool = confirm_chat;
    resolve_overlay_chat_send(request) -> bool = resolve_chat;
}

/// Commands of the overlay's pages.
macro_rules! overlay_commands {
    ($($name:ident($($argument:ident),*) = $method:ident;)*) => {$(
        #[tauri::command]
        pub fn $name(
            window: WebviewWindow,
            shell: State<'_, Shell>,
            $($argument: Value),*
        ) -> Answer<bool> {
            let id = overlay_window(&window)?;
            Ok(shell.overlay.$method(id, $(&$argument),*))
        }
    )*};
}

overlay_commands! {
    overlay_voice_action(action, session) = voice_action;
    overlay_open_inbox(session) = open_inbox;
    overlay_prepare_notification_reply(request) = prepare_reply;
    overlay_open_chat(session) = open_chat;
    overlay_open_chat_composer(session) = open_composer;
    close_overlay_chat_composer(session) = close_composer;
    send_overlay_media_viewport(viewport) = viewport;
}

#[tauri::command]
pub fn set_overlay_media_receiver_ready(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    ready: Value,
) -> Answer<bool> {
    let id = overlay_window(&window)?;
    let ready = ready.as_bool();
    Ok(ready.is_some_and(|ready| shell.overlay.set_player_ready(id, ready)))
}

#[tauri::command]
pub fn send_overlay_media(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    envelope: Value,
) -> Answer<bool> {
    let caller = caller(&window)?;
    Ok(shell.overlay.send_media(caller, &envelope))
}

/// Answers when the main window has said what became of the message.
#[tauri::command]
pub async fn overlay_chat_send(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    request: Value,
) -> Answer<&'static str> {
    let id = overlay_window(&window)?;
    let Some(answer) = shell.overlay.send_chat(id, &request) else {
        return Ok("unavailable");
    };
    Ok(answer.await.unwrap_or("unavailable"))
}
