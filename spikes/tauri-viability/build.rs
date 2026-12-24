fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(
        tauri_build::AppManifest::new().commands(&["report", "start_capture", "stop_capture", "minimise", "heard", "overlay_trial"]),
    ))
    .expect("tauri build");
}
