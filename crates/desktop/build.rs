//! Every command the renderer may call. A command missing here is not
//! reachable even if it is registered; one listed here still needs an entry in
//! capabilities/main.json for the window that calls it.
const COMMANDS: &[&str] = &[
    "get_version",
    "relaunch",
    "minimize_window",
    "maximize_window",
    "close_window",
    "subscribe_maximized",
    "get_app_settings",
    "set_app_setting",
    "write_clipboard",
    "set_badge_count",
    "flash_frame",
    "get_display_info",
    "reserve_api_request",
    "cancel_api_request",
    "open_display_capture",
    "update_display_capture",
    "stop_display_capture",
    "refresh_screen_picker",
    "answer_screen_picker",
    "get_desktop_sources",
    "reserve_system_capture",
    "start_system_capture",
    "wait_system_capture",
    "stop_system_capture",
    "get_system_capture_status",
    "start_system_capture_diagnostic",
    "stop_system_capture_diagnostic",
];

fn main() {
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    if let Err(error) =
        tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest))
    {
        eprintln!("tauri build failed: {error:#}");
        std::process::exit(1);
    }
}
