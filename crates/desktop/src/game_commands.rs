//! Registered games and joining a friend, as the page asks for them. Port of
//! electron/registered-games-ipc.ts, registered-game-name-ipc.ts and
//! cs2-join-ipc.ts.
use serde_json::Value;
use tauri::{State, WebviewWindow};

use crate::commands::{Answer, failed, trusted};
use crate::cs2_join::{Ack, Status};
use crate::games::{self, Activity, JoinAdapter, PublicGame};
use crate::{Shell, validate, win};

fn flag(value: &Value, name: &str) -> Answer<bool> {
    value
        .as_bool()
        .ok_or_else(|| format!("{name} must be boolean"))
}

#[tauri::command]
pub async fn get_registered_games(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<Value> {
    trusted(&window)?;
    Ok(shell.games.snapshot().await?.answer())
}

#[tauri::command]
pub async fn get_registered_game_activity(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<Activity> {
    trusted(&window)?;
    Ok(shell.games.activity().await)
}

#[tauri::command]
pub async fn set_registered_games_background_detection(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    enabled: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let enabled = flag(&enabled, "background detection setting")?;
    shell.games.set_background(enabled).await
}

/// The person picks the file; the page never names one.
#[tauri::command]
pub async fn add_registered_game(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<Option<PublicGame>> {
    const TITLE: &str = "Select a game executable";
    trusted(&window)?;
    let picked = if shell.identity.hooked(&format!("open-dialog {TITLE}")) {
        shell.identity.picked_file()
    } else {
        let choice = win::pick_program(window.hwnd().map_err(failed)?, TITLE);
        choice.await.map_err(failed)?
    };
    match picked {
        Some(path) => shell.games.add(&path).await.map(Some),
        None => Ok(None),
    }
}

#[tauri::command]
pub async fn remove_registered_game(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let id = validate::string(&id, "game id", 64)?;
    let removed = shell.games.remove(id).await?;
    if removed {
        shell.overlay.game_removed(id);
    }
    Ok(removed)
}

#[tauri::command]
pub async fn set_registered_game_name(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
    name: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let id = id
        .as_str()
        .filter(|id| games::is_game_id(id))
        .ok_or("Invalid registered game id.")?;
    shell.games.set_name(id, games::check_name(&name)?).await
}

#[tauri::command]
pub async fn set_registered_game_join_adapter(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
    adapter: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let id = validate::string(&id, "registered game id", 64)?;
    let adapter = JoinAdapter::parse(&adapter)?;
    shell.games.set_join_adapter(id, adapter).await
}

#[tauri::command]
pub async fn set_registered_game_sharing(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
    allowed: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let id = validate::string(&id, "game id", 64)?;
    let allowed = flag(&allowed, "sharing permission")?;
    shell.games.set_sharing(id, allowed).await
}

#[tauri::command]
pub async fn set_registered_game_overlay(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
    allowed: Value,
) -> Answer<bool> {
    trusted(&window)?;
    let id = validate::string(&id, "game id", 64)?;
    let allowed = flag(&allowed, "overlay permission")?;
    let changed = shell.games.set_overlay(id, allowed).await?;
    if changed {
        shell.overlay.games_changed();
    }
    Ok(changed)
}

#[tauri::command]
pub fn sync_game_join_context(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    context: Value,
) -> Answer<Ack> {
    trusted(&window)?;
    Ok(shell.cs2.sync(&context))
}

#[tauri::command]
pub async fn launch_cs2_game_join(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    request: Value,
) -> Answer<Status> {
    trusted(&window)?;
    Ok(shell.cs2.launch(&request).await)
}
