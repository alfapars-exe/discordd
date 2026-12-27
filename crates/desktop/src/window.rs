//! The main window. Port of electron/window.ts.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;
use tauri::webview::{Color, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, WindowEvent,
};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment;

use crate::bounds::{self, Rect, Screen};
use crate::navigation::{is_app_url, opens_externally};
use crate::settings::WindowBounds;
use crate::{Shell, webview, win};

pub const MAIN: &str = "main";
pub const TITLE: &str = "HiChat!";
const SAVE_AFTER: Duration = Duration::from_millis(500);

/// Defines window.electronAPI for the client before its own scripts run.
/// Built from client/src/platform/tauri/adapter.ts.
pub const ADAPTER: &str = include_str!("../adapter/adapter.js");

#[derive(Default)]
pub struct WindowState {
    maximized: AtomicBool,
    /// The saved state, until the window is first shown and can take it.
    maximize_on_show: AtomicBool,
    /// Counts moves and resizes; only the last one is saved.
    changes: AtomicU64,
}

/// How the window appears after the first load. A shell that replaces a
/// crashed one is told to show it as it was, without taking the focus from
/// another program.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Reopen {
    Normal,
    Unfocused,
    Hidden,
}

const REOPEN: &str = "--window=";

impl Reopen {
    pub fn like(window: &WebviewWindow) -> Self {
        // A minimised window goes to the tray: opening it minimised could
        // still take the focus from another program.
        if !window.is_visible().unwrap_or(false) || window.is_minimized().unwrap_or(false) {
            Self::Hidden
        } else if window.is_focused().unwrap_or(false) {
            Self::Normal
        } else {
            Self::Unfocused
        }
    }

    pub fn to_arg(self) -> String {
        let how = match self {
            Self::Normal => "normal",
            Self::Unfocused => "unfocused",
            Self::Hidden => "hidden",
        };
        format!("{REOPEN}{how}")
    }

    /// The setting is for ordinary starts only: a window that was open when
    /// its shell died must come back.
    fn choose(mut args: impl Iterator<Item = String>, start_minimized: bool) -> Self {
        let how = args.find_map(|arg| arg.strip_prefix(REOPEN).map(str::to_owned));
        match how.as_deref() {
            Some("unfocused") => Self::Unfocused,
            Some("hidden") => Self::Hidden,
            None if start_minimized => Self::Hidden,
            _ => Self::Normal,
        }
    }
}

pub fn create(app: &AppHandle, env: ICoreWebView2Environment) -> tauri::Result<WebviewWindow> {
    let shell = app.state::<Shell>();
    let (transparent, minimized, saved) = {
        let settings = shell.settings();
        (
            settings.flag("transparentBackground"),
            settings.flag("startMinimized"),
            settings.bounds(),
        )
    };
    let reopen = Reopen::choose(std::env::args(), minimized);
    let blank = Url::parse("about:blank").map_err(|e| tauri::Error::Anyhow(e.into()))?;
    let (opener, navigator, loader) = (app.clone(), app.clone(), AtomicBool::new(false));
    let mut builder = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::External(blank))
        .title(TITLE)
        .inner_size(1280.0, 800.0)
        .min_inner_size(940.0, 560.0)
        .decorations(false)
        .transparent(transparent)
        .visible(false)
        .focused(false)
        .with_environment(env)
        .data_directory(shell.identity.profile.clone())
        // The default is http://ipc.localhost, which the CSP refuses.
        .use_https_scheme(true)
        .initialization_script(ADAPTER)
        .devtools(cfg!(debug_assertions))
        .browser_accelerator_keys(cfg!(debug_assertions))
        .zoom_hotkeys_enabled(false)
        .general_autofill_enabled(false)
        // Tauri's handler would keep dropped files from the page.
        .disable_drag_drop_handler()
        .on_new_window(move |url, _| {
            open_externally(&opener, &url);
            NewWindowResponse::Deny
        })
        .on_navigation(move |url| {
            // The empty page the window starts with, once.
            if url.as_str() == "about:blank" && !loader.swap(true, Ordering::SeqCst) {
                return true;
            }
            let internal = is_app_url(url);
            if !internal {
                open_externally(&navigator, url);
            }
            internal
        });
    if !transparent {
        builder = builder.background_color(Color(0x11, 0x11, 0x11, 0xff));
    }

    let restored = saved.and_then(|saved| {
        let screens = screens(app);
        bounds::restore(saved, &screens).map(|rect| (rect, saved.is_maximized))
    });
    let shown = AtomicBool::new(false);
    let maximize = restored.is_some_and(|(_, maximized)| maximized);
    shell
        .window
        .maximize_on_show
        .store(maximize, Ordering::SeqCst);
    let window = builder
        .on_page_load(move |window, load| {
            if load.event() != PageLoadEvent::Finished
                || !is_app_url(load.url())
                || shown.swap(true, Ordering::SeqCst)
            {
                return;
            }
            match reopen {
                Reopen::Normal => show(window.app_handle()),
                Reopen::Unfocused => show_behind(window.app_handle()),
                Reopen::Hidden => webview::save_memory(&window, true),
            }
        })
        .build()?;

    // Position first: the size then counts in the pixels of that screen.
    if let Some((rect, _)) = restored {
        #[allow(clippy::cast_possible_truncation)]
        window.set_position(PhysicalPosition::new(
            rect.x.round() as i32,
            rect.y.round() as i32,
        ))?;
        window.set_size(PhysicalSize::new(rect.width.round(), rect.height.round()))?;
    }
    let target = window.clone();
    window.on_window_event(move |event| on_event(&target, event));
    webview::attach(&window)?;
    Ok(window)
}

pub fn report<T>(result: tauri::Result<T>) {
    if let Err(error) = result {
        eprintln!("[window] {error}");
    }
}

fn open_externally(app: &AppHandle, url: &Url) {
    if !opens_externally(url) {
        eprintln!("[navigation] blocked a {}: address", url.scheme());
        return;
    }
    if !app
        .state::<Shell>()
        .identity
        .hooked(&format!("open-external {url}"))
    {
        win::open_url(url.to_string());
    }
}

/// For the tray, a second start and the first page load.
pub fn show(app: &AppHandle) {
    let Some(window) = app.get_webview_window(MAIN) else {
        return;
    };
    if app.state::<Shell>().identity.hooked("show-window") {
        return;
    }
    let maximize = &app.state::<Shell>().inner().window.maximize_on_show;
    if maximize.swap(false, Ordering::SeqCst) {
        report(window.maximize());
    }
    if window.is_minimized().unwrap_or(false) {
        report(window.unminimize());
    }
    webview::save_memory(&window, false);
    report(window.show());
    report(window.set_focus());
}

/// The window is built with `focused(false)`, so showing it does not activate
/// it, but would still put it above the others. Maximising would; that waits for the next `show`.
fn show_behind(app: &AppHandle) {
    let hooked = |shell: &Shell| shell.identity.hooked("show-window-behind");
    if let Some(window) = app.get_webview_window(MAIN)
        && !hooked(&app.state::<Shell>())
    {
        report(window.show());
        let moved = window.hwnd().map(win::send_to_back);
        if let Ok(Err(error)) = moved {
            eprintln!("[window] {error}");
        }
    }
}

fn on_event(window: &WebviewWindow, event: &WindowEvent) {
    let app = window.app_handle();
    let shell = app.state::<Shell>();
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            // Leaving is `quit`'s decision; it ends the process itself.
            api.prevent_close();
            // As in electron/: with an update waiting, closing installs it.
            let hide = shell.settings().flag("closeToTray") && !shell.updates.ready();
            if !shell.shutdown.quitting() && hide {
                report(window.hide());
                webview::save_memory(window, true);
            } else {
                crate::quit(app);
            }
        }
        WindowEvent::Moved(_) => save_later(window),
        WindowEvent::Resized(_) => {
            webview::save_memory(window, window.is_minimized().unwrap_or(false));
            let now = window.is_maximized().unwrap_or(false);
            if shell.window.maximized.swap(now, Ordering::SeqCst) != now {
                shell.send_maximized(now);
            }
            save_later(window);
        }
        _ => {}
    }
}

fn save_later(window: &WebviewWindow) {
    let change = change_count(window).fetch_add(1, Ordering::SeqCst) + 1;
    let window = window.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(SAVE_AFTER).await;
        if change_count(&window).load(Ordering::SeqCst) == change
            && let Err(error) = save_bounds(&window)
        {
            eprintln!("[window] bounds not saved: {error}");
        }
    });
}

fn change_count(window: &WebviewWindow) -> &AtomicU64 {
    &window.state::<Shell>().inner().window.changes
}

pub fn screens(app: &AppHandle) -> Vec<Screen> {
    app.available_monitors()
        .unwrap_or_default()
        .iter()
        .map(screen)
        .collect()
}

pub fn screen(monitor: &tauri::Monitor) -> Screen {
    let area = monitor.work_area();
    Screen {
        origin: (monitor.position().x.into(), monitor.position().y.into()),
        work_area: Rect {
            x: area.position.x.into(),
            y: area.position.y.into(),
            width: area.size.width.into(),
            height: area.size.height.into(),
        },
        scale: monitor.scale_factor(),
    }
}

fn save_bounds(window: &WebviewWindow) -> Result<(), String> {
    let failed = |e: tauri::Error| e.to_string();
    // A minimised window is parked far outside every screen.
    if window.is_minimized().map_err(failed)? {
        return Ok(());
    }
    let is_maximized = window.is_maximized().map_err(failed)?;
    let physical = if is_maximized {
        let hwnd = window.hwnd().map_err(failed)?;
        let (x, y, width, height) = win::normal_bounds(hwnd).map_err(|e| e.to_string())?;
        let offset = window
            .primary_monitor()
            .map_err(failed)?
            .map_or((0, 0), |m| {
                (
                    m.work_area().position.x - m.position().x,
                    m.work_area().position.y - m.position().y,
                )
            });
        Rect {
            x: (x + offset.0).into(),
            y: (y + offset.1).into(),
            width: width.into(),
            height: height.into(),
        }
    } else {
        let position = window.outer_position().map_err(failed)?;
        let size = window.inner_size().map_err(failed)?;
        Rect {
            x: position.x.into(),
            y: position.y.into(),
            width: size.width.into(),
            height: size.height.into(),
        }
    };
    let Some(monitor) = window.current_monitor().map_err(failed)? else {
        return Ok(());
    };
    let rect = screen(&monitor).to_saved(physical);
    let shell = window.state::<Shell>();
    let is_maximized = is_maximized || shell.window.maximize_on_show.load(Ordering::SeqCst);
    shell.settings().set_bounds(WindowBounds {
        x: rect.x.round(),
        y: rect.y.round(),
        width: rect.width.round(),
        height: rect.height.round(),
        is_maximized,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replacement_shows_its_window_as_it_was() {
        for how in [Reopen::Normal, Reopen::Unfocused, Reopen::Hidden] {
            for start_minimized in [false, true] {
                let args = ["exe".into(), "--recovered=1".into(), how.to_arg()];
                assert_eq!(Reopen::choose(args.into_iter(), start_minimized), how);
            }
        }
        let ordinary = |minimized| Reopen::choose(["exe".into()].into_iter(), minimized);
        assert_eq!(ordinary(false), Reopen::Normal);
        assert_eq!(ordinary(true), Reopen::Hidden);
    }
}
