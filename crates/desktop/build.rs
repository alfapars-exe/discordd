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
