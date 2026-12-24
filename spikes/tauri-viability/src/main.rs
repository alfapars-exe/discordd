mod capture;
mod overlay;
mod scheme;

use std::sync::Mutex;
use tauri::{WebviewUrl, WebviewWindowBuilder};

#[derive(Default)]
struct Running(Mutex<Option<capture::Capture>>);

#[tauri::command]
fn report(app: tauri::AppHandle, value: serde_json::Value, last: bool) {
    println!("{}", serde_json::to_string(&value).expect("json"));
    if last {
        app.exit(0);
    }
}

#[tauri::command]
async fn start_capture(
    window: tauri::WebviewWindow,
    running: tauri::State<'_, Running>,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(), String> {
    let capture = capture::Capture::start(window, width, height, fps).map_err(|e| e.to_string())?;
    *running.0.lock().unwrap() = Some(capture);
    Ok(())
}

#[tauri::command]
fn stop_capture(running: tauri::State<'_, Running>) -> Option<serde_json::Value> {
    running.0.lock().unwrap().take().map(|c| c.stop())
}

#[tauri::command]
fn minimise(window: tauri::WebviewWindow, on: bool) -> Result<(), String> {
    if on { window.minimize() } else { window.unminimize() }.map_err(|e| e.to_string())
}

/// Runs the shipped audio helper, which records everything except the given
/// process tree, and returns the level of each asked tone.
#[tauri::command]
async fn heard(window: tauri::WebviewWindow, exclude: String, tones: Vec<f64>) -> Result<Vec<f64>, String> {
    use std::io::Read;
    let helper = std::env::var("TRIAL_AUDIO_HELPER").map_err(|e| e.to_string())?;
    // PID 4 is the System process: excluding it leaves every player in.
    let pid = match exclude.as_str() {
        "shell" => std::process::id(),
        "browser" => {
            let (tx, rx) = std::sync::mpsc::channel();
            window
                .with_webview(move |w| unsafe {
                    let mut pid = 0;
                    let _ = w.controller().CoreWebView2().and_then(|c| c.BrowserProcessId(&mut pid));
                    let _ = tx.send(pid);
                })
                .map_err(|e| e.to_string())?;
            rx.recv().map_err(|e| e.to_string())?
        }
        _ => 4,
    };
    let mut child = std::process::Command::new(helper)
        .arg(pid.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut out = child.stdout.take().unwrap();
    let mut header = [0u8; 12];
    out.read_exact(&mut header).map_err(|e| e.to_string())?;
    let rate = u32::from_le_bytes(header[..4].try_into().unwrap()) as f64;
    let channels = u16::from_le_bytes(header[4..6].try_into().unwrap()) as usize;
    let mut pcm = vec![0u8; rate as usize * channels * 4 * 2];
    let read = out.read_exact(&mut pcm).map_err(|e| e.to_string());
    let _ = child.kill();
    let _ = child.wait();
    read?;
    let samples: Vec<f64> = pcm
        .chunks_exact(4 * channels)
        .map(|f| f32::from_le_bytes(f[..4].try_into().unwrap()) as f64)
        .collect();
    Ok(tones
        .iter()
        .map(|tone| {
            let (mut re, mut im) = (0.0, 0.0);
            for (i, s) in samples.iter().enumerate() {
                let angle = std::f64::consts::TAU * tone * i as f64 / rate;
                re += s * angle.cos();
                im += s * angle.sin();
            }
            2.0 * re.hypot(im) / samples.len() as f64
        })
        .collect())
}

fn main() {
    let profile = std::env::var("TRIAL_PROFILE").expect("TRIAL_PROFILE: an empty folder");
    let page = std::env::var("TRIAL_PAGE").expect("TRIAL_PAGE: the folder to serve");
    let query = std::env::var("TRIAL_QUERY").unwrap_or_default();
    tauri::Builder::default()
        .manage(Running::default())
        .invoke_handler(tauri::generate_handler![report, start_capture, stop_capture, minimise, heard, overlay::overlay_trial])
        .setup(move |app| {
            let env = scheme::environment(&profile)?;
            let window = WebviewWindowBuilder::new(
                app,
                "main",
                WebviewUrl::External("about:blank".parse().unwrap()),
            )
            .title("HiChat Tauri viability")
            .inner_size(1280.0, 800.0)
            .with_environment(env)
            .build()?;
            window.with_webview(move |webview| {
                scheme::serve(&webview.controller(), &webview.environment(), page.into(), &format!("index.html{query}")).expect("scheme");
            })?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("trial failed to start");
}
