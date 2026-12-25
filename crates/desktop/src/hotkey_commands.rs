//! Push-to-talk and the mute hotkey, as the page asks for them. Port of
//! electron/ptt-ipc.ts and global-shortcut-ipc.ts.
use serde_json::Value;
use tauri::ipc::Channel;
use tauri::{State, WebviewWindow};

use crate::commands::{Answer, trusted};
use crate::hotkeys::{Event, INVALID_LEASE, LeaseRequest};
use crate::{Shell, validate};

/// One subscription for the page; the adapter shares it between listeners.
#[tauri::command]
pub fn subscribe_hotkeys(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    channel: Channel<Event>,
) -> Answer<()> {
    trusted(&window)?;
    shell.hotkeys.subscribe(channel);
    Ok(())
}

#[tauri::command]
pub fn acquire_ptt_lease(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    request: Value,
) -> Answer<Option<String>> {
    trusted(&window)?;
    Ok(shell.hotkeys.acquire(&LeaseRequest::parse(request)?))
}

#[tauri::command]
pub fn release_ptt_lease(window: WebviewWindow, shell: State<'_, Shell>, id: Value) -> Answer<()> {
    trusted(&window)?;
    let id = validate::string(&id, "id", 80).map_err(|_| INVALID_LEASE)?;
    if id.is_empty() {
        return Err(INVALID_LEASE.into());
    }
    shell.hotkeys.release(id);
    Ok(())
}

#[tauri::command]
pub fn register_ptt_shortcut(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    code: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let code = validate::string(&code, "PTT keyCode", 64)?;
    Ok(shell.hotkeys.register_ptt(code))
}

#[tauri::command]
pub fn unregister_ptt_shortcut(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<()> {
    trusted(&window)?;
    shell.hotkeys.unregister_ptt();
    Ok(())
}

#[tauri::command]
pub fn register_mute_hotkey_shortcut(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    code: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let code = validate::string(&code, "mute hotkey keyCode", 64)?;
    Ok(shell.hotkeys.register_mute(code))
}

#[tauri::command]
pub fn unregister_mute_hotkey_shortcut(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<()> {
    trusted(&window)?;
    shell.hotkeys.unregister_mute();
    Ok(())
}
