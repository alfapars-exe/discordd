//! What the page may ask for. As in src/commands.rs, every command checks its
//! caller and its input first.
use serde_json::{Value, json};
use tauri::{AppHandle, State, WebviewWindow};

use super::audio::{self, check_lease, check_request, check_token};
use super::convert::Wanted;
use super::picker::{Host, Listing, Previewing};
use super::sources::{self, Filter};
use super::video::Path;
use crate::Shell;
use crate::commands::{Answer, trusted};
use crate::identity::Identity;
use crate::validate;

const PICKER_PREVIEW: (u32, u32) = (240, 135);
const LIST_PREVIEW: (u32, u32) = (150, 150);

struct Page<'a> {
    app: &'a AppHandle,
    filter: Filter,
    size: (u32, u32),
    /// `getDesktopSources` has no picker to diagnose.
    quiet: bool,
}

impl<'a> Page<'a> {
    fn new(app: &'a AppHandle, identity: &Identity, size: (u32, u32)) -> Self {
        Self {
            app,
            filter: identity.source_filter(),
            size,
            quiet: false,
        }
    }
}

impl Host for Page<'_> {
    fn list(&self, previewing: Option<Previewing>) -> Listing {
        sources::list(self.filter, self.size, previewing)
    }

    fn tell(&self, kind: &str, message: Value) {
        if !self.quiet {
            super::tell(self.app, kind, message);
        }
    }
}

/// Asks the person, and starts the capture of what they chose. Null: they
/// did not choose.
#[tauri::command]
pub async fn open_display_capture(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
    wanted: Value,
) -> Answer<Value> {
    trusted(&window)?;
    let wanted = Wanted::check(&wanted)?;
    let media = &shell.media;
    let epoch = media.captures.epoch();
    let page = Page::new(&app, &shell.identity, PICKER_PREVIEW);
    let Some(source) = media.picker.ask(&page).await else {
        return Ok(Value::Null);
    };
    let path = match shell.identity.capture_path().as_deref() {
        Some("cpu") => Path::Cpu,
        Some("warp") => Path::Warp,
        _ => Path::Gpu,
    };
    let started = media
        .captures
        .start(&app, &source, wanted, path, epoch)
        .await?;
    Ok(started.map_or(Value::Null, |started| {
        json!({
            "id": started.id,
            "width": started.size.0,
            "height": started.size.1,
            "surface": if source.target.is_screen() { "monitor" } else { "window" },
        })
    }))
}

fn capture_id(id: &Value) -> Answer<u32> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let whole = |id: f64| id as u32;
    validate::finite_number(id, "capture id", 1.0, f64::from(u32::MAX)).map(whole)
}

#[tauri::command]
pub async fn update_display_capture(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
    wanted: Value,
) -> Answer<Option<u32>> {
    trusted(&window)?;
    let (id, wanted) = (capture_id(&id)?, Wanted::check(&wanted)?);
    Ok(shell.media.captures.update(id, wanted))
}

#[tauri::command]
pub async fn stop_display_capture(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    id: Value,
) -> Answer<bool> {
    trusted(&window)?;
    Ok(shell.media.captures.stop(capture_id(&id)?))
}

#[tauri::command]
pub async fn refresh_screen_picker(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<()> {
    trusted(&window)?;
    let page = Page::new(&app, &shell.identity, PICKER_PREVIEW);
    shell.media.picker.refresh(&page).await;
    Ok(())
}

#[tauri::command]
pub async fn answer_screen_picker(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
    source: Value,
) -> Answer<()> {
    trusted(&window)?;
    let page = Page::new(&app, &shell.identity, PICKER_PREVIEW);
    shell.media.picker.answer(&page, &source);
    Ok(())
}

#[tauri::command]
pub async fn get_desktop_sources(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<Value> {
    trusted(&window)?;
    let page = Page {
        quiet: true,
        ..Page::new(&app, &shell.identity, LIST_PREVIEW)
    };
    let sources = shell.media.picker.sources(&page).await?;
    let entry =
        |s: &sources::Source| json!({ "id": s.id, "name": s.name, "thumbnail": s.thumbnail });
    Ok(sources.iter().map(entry).collect())
}

#[tauri::command]
pub async fn reserve_system_capture(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    request: Value,
) -> Answer<String> {
    trusted(&window)?;
    shell.media.audio.reserve(check_request(&request)?)
}

/// Without a lease id: the older pair of start and stop.
///
/// Answers at once with the number of the start, whose end
/// `wait_system_capture` tells. Commands run on several threads, so the page
/// sends the next one only after this answer; a stop must not wait for a
/// slow start, though.
#[tauri::command]
pub async fn start_system_capture(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
    lease: Option<Value>,
) -> Answer<u64> {
    trusted(&window)?;
    let audio = &shell.media.audio;
    let run = match &lease {
        Some(lease) => audio.start_lease(&app, check_lease(lease)?)?,
        None => audio.start(&app)?,
    };
    Ok(shell.media.started(run))
}

#[tauri::command]
pub async fn wait_system_capture(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    run: Value,
) -> Answer<()> {
    trusted(&window)?;
    #[allow(clippy::cast_precision_loss)]
    let is = |(number, _): &(u64, _)| run.as_f64() == Some(*number as f64);
    match shell.media.last_start().filter(is) {
        Some(run) => audio::wait(&shell.media.audio, run).await,
        // A newer start took its place.
        None => Err(audio::CANCELLED.into()),
    }
}

#[tauri::command]
pub async fn stop_system_capture(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    lease: Option<Value>,
) -> Answer<bool> {
    trusted(&window)?;
    let audio = &shell.media.audio;
    match &lease {
        Some(lease) => Ok(audio.release_lease(check_lease(lease)?)),
        None => {
            audio.stop();
            Ok(true)
        }
    }
}

#[tauri::command]
pub async fn get_system_capture_status(
    window: WebviewWindow,
    shell: State<'_, Shell>,
) -> Answer<Value> {
    trusted(&window)?;
    Ok(shell.media.audio.status())
}

#[tauri::command]
pub async fn start_system_capture_diagnostic(
    window: WebviewWindow,
    app: AppHandle,
    shell: State<'_, Shell>,
) -> Answer<(String, u64)> {
    trusted(&window)?;
    let (token, run) = shell.media.audio.start_diagnostic(&app)?;
    Ok((token, shell.media.started(run)))
}

#[tauri::command]
pub async fn stop_system_capture_diagnostic(
    window: WebviewWindow,
    shell: State<'_, Shell>,
    token: Value,
) -> Answer<bool> {
    trusted(&window)?;
    Ok(shell.media.audio.stop_diagnostic(check_token(&token)?))
}
