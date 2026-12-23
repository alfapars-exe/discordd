// Phase 0 spike: a bare Tauri 2 window around the measured renderer files.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("tauri spike failed to start");
}
