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
    "save_credentials",
    "load_credentials",
    "login_with_saved_credentials",
    "clear_credentials",
    "append_diagnostic",
    "build_diagnostic_upload",
    "export_diagnostics",
    "open_logs_dir",
    "get_diagnostic_verbose",
    "set_diagnostic_verbose",
    "consume_last_crash",
    "capture_performance_trace",
    "cancel_performance_trace",
    "subscribe_hotkeys",
    "acquire_ptt_lease",
    "release_ptt_lease",
    "register_ptt_shortcut",
    "unregister_ptt_shortcut",
    "register_mute_hotkey_shortcut",
    "unregister_mute_hotkey_shortcut",
    "get_registered_games",
    "get_registered_game_activity",
    "set_registered_games_background_detection",
    "add_registered_game",
    "remove_registered_game",
    "set_registered_game_name",
    "set_registered_game_join_adapter",
    "set_registered_game_sharing",
    "set_registered_game_overlay",
    "sync_game_join_context",
    "launch_cs2_game_join",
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
    "was_update_checked",
    "subscribe_updates",
    "check_update",
    "download_update",
    "install_update",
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
