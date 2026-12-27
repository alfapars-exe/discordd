//! The support bundle and the page's diagnostic commands. Port of
//! electron/diagnostic-bundle.ts and diagnostic-ipc.ts.
//!
//! The logs hold no secrets (see diagnostics.rs); of the settings only the
//! named switches are taken, and the saved login never comes near this file.
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Map, Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use tauri::ipc::Response;
use tauri::{AppHandle, Manager, State, WebviewWindow};

use crate::commands::{Answer, failed, trusted};
use crate::settings::Settings;
use crate::{Shell, clock, crash, diagnostics, dialog, sysinfo};

const MAX_LOG_UNITS: usize = 5_000_000;
const SETTINGS: &[&str] = &[
    "openAtLogin",
    "startMinimized",
    "closeToTray",
    "transparentBackground",
    "hardwareAcceleration",
];

fn chosen_settings(settings: &Settings) -> Map<String, Value> {
    SETTINGS
        .iter()
        .map(|key| ((*key).into(), settings.flag(key).into()))
        .collect()
}

fn file_name() -> String {
    format!("hichat-diagnostics-{}.json.gz", clock::local_stamp())
}

fn build(app: &AppHandle) -> Answer<Vec<u8>> {
    let shell = app.state::<Shell>();
    let settings = chosen_settings(&shell.settings());
    let dump = crash::newest_dump(shell.dumps.get()).map(|path| {
        json!({
            "file": path.file_name().map(|n| n.to_string_lossy()),
            "sizeBytes": std::fs::metadata(&path).map_or(0, |m| m.len()),
            "dir": path.parent().map(|p| p.to_string_lossy()),
        })
    });
    let bundle = json!({
        "kind": "hichat-diagnostics",
        "bundleVersion": 1,
        "generatedAt": clock::iso_now(),
        "systemInfo": sysinfo::collect(app, &shell.identity.logs.to_string_lossy()),
        "settings": settings,
        "lastCrash": crash::peek(&shell.identity.last_crash),
        "crashDump": dump,
        "logs": diagnostics::tail(MAX_LOG_UNITS),
    });
    let mut gzip = GzEncoder::new(Vec::new(), Compression::default());
    gzip.write_all(bundle.to_string().as_bytes())
        .map_err(failed)?;
    gzip.finish().map_err(failed)
}

async fn build_aside(app: &AppHandle) -> Answer<Vec<u8>> {
    let app = app.clone();
    tokio::task::spawn_blocking(move || build(&app))
        .await
        .map_err(failed)?
}

/// Next to the bundle, under its name.
fn dump_target(bundle: &Path) -> PathBuf {
    let path = bundle.to_string_lossy();
    let stem = path.len().saturating_sub(".json.gz".len());
    let base = match path.get(stem..) {
        Some(end) if end.eq_ignore_ascii_case(".json.gz") => &path[..stem],
        _ => &path,
    };
    format!("{base}.dmp").into()
}

/// A dump that cannot be copied does not spoil the bundle.
fn save(target: &Path, bundle: &[u8], dump: Option<PathBuf>) -> Answer<Value> {
    std::fs::write(target, bundle).map_err(failed)?;
    let copied = dump.is_some_and(|dump| std::fs::copy(dump, dump_target(target)).is_ok());
    Ok(json!({ "saved": true, "path": target.to_string_lossy(), "dumpCopied": copied }))
}

/// Returns nothing to the page, not even that an entry was refused.
#[tauri::command]
pub fn append_diagnostic(window: WebviewWindow, entry: Value) -> Answer<()> {
    trusted(&window)?;
    if let Some(entry) = diagnostics::Entry::from_page(&entry) {
        diagnostics::append(&entry);
    }
    Ok(())
}

/// The file's name, a line feed, then the file: raw bytes, because JSON would
/// make a number of each. The adapter takes it apart.
#[tauri::command]
pub async fn build_diagnostic_upload(window: WebviewWindow, app: AppHandle) -> Answer<Response> {
    trusted(&window)?;
    let mut answer = file_name().into_bytes();
    answer.push(b'\n');
    answer.extend(build_aside(&app).await?);
    Ok(Response::new(answer))
}

#[tauri::command]
pub async fn export_diagnostics(window: WebviewWindow, app: AppHandle) -> Answer<Value> {
    trusted(&window)?;
    let bundle = build_aside(&app).await?;
    let choice = dialog::Save {
        title: None,
        name: file_name(),
        folder: None,
        kind: "Diagnostics",
        extension: "gz",
    };
    let Some(target) = dialog::ask(&window, choice).await? else {
        return Ok(json!({ "saved": false }));
    };
    tokio::task::spawn_blocking(move || {
        let dump = crash::newest_dump(app.state::<Shell>().dumps.get());
        save(&target, &bundle, dump)
    })
    .await
    .map_err(failed)?
}

/// Empty when it worked, else what went wrong, as Electron's `openPath`.
#[tauri::command]
pub async fn open_logs_dir(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<String> {
    trusted(&window)?;
    let logs = shell.identity.logs.clone();
    if shell
        .identity
        .hooked(&format!("open-folder {}", logs.display()))
    {
        return Ok(String::new());
    }
    let opened = tokio::task::spawn_blocking(move || dialog::open_folder(&logs)).await;
    Ok(opened.map_err(failed)?.err().unwrap_or_default())
}

#[tauri::command]
pub fn get_diagnostic_verbose(window: WebviewWindow, shell: State<'_, Shell>) -> Answer<bool> {
    trusted(&window)?;
    Ok(shell.settings().flag("diagnosticVerbose"))
}

#[tauri::command]
pub fn set_diagnostic_verbose(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    value: Value,
) -> Answer<()> {
    trusted(&window)?;
    let value = value.as_bool().ok_or("value must be a boolean")?;
    shell.settings().set("diagnosticVerbose", value)?;
    diagnostics::set_verbose(value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::test_dir;

    #[test]
    fn the_dump_is_named_after_the_bundle() {
        for (bundle, dump) in [
            ("C:/x/diagnostic.JSON.GZ", "C:/x/diagnostic.dmp"),
            ("C:/x/diagnostic.json.gz", "C:/x/diagnostic.dmp"),
            ("C:/x/other.gz", "C:/x/other.gz.dmp"),
            ("C:/x/ğ", "C:/x/ğ.dmp"),
        ] {
            assert_eq!(dump_target(Path::new(bundle)), Path::new(dump));
        }
    }

    #[test]
    fn a_missing_or_failed_dump_leaves_the_bundle() {
        let dir = test_dir("bundle");
        let target = dir.join("b.json.gz");
        let missing = Some(dir.join("gone.dmp"));
        for dump in [None, missing] {
            let result = save(&target, b"data", dump).expect("saved");
            assert_eq!(result["saved"], json!(true));
            assert_eq!(result["dumpCopied"], json!(false));
            assert_eq!(std::fs::read(&target).expect("file"), b"data");
        }
        let dump = dir.join("real.dmp");
        std::fs::write(&dump, "dump").expect("write");
        let result = save(&target, b"data", Some(dump.clone())).expect("saved");
        assert_eq!(result["dumpCopied"], json!(true));
        assert_eq!(std::fs::read(dir.join("b.dmp")).expect("copy"), b"dump");
        assert!(save(&dir.join("no/such/folder"), b"data", Some(dump)).is_err());
        std::fs::remove_dir_all(dir).expect("cleanup");
    }

    #[test]
    fn only_the_named_settings_are_included() {
        let dir = test_dir("bundle");
        let path = dir.join("app-settings.json");
        std::fs::write(
            &path,
            r#"{"closeToTray":false,"secret":"x","windowBounds":{}}"#,
        )
        .expect("write");
        let chosen = chosen_settings(&Settings::load(path));
        assert_eq!(chosen.len(), 5);
        assert_eq!(chosen["closeToTray"], json!(false));
        std::fs::remove_dir_all(dir).expect("cleanup");
    }
}
