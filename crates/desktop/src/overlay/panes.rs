//! The overlay's windows as Windows and WebView2 have them. Port of what
//! electron/voice-overlay.ts, overlay-action-window.ts and
//! overlay-composer-window.ts ask of BrowserWindow.
//!
//! After a window is made, everything but the message field is changed with
//! Win32 alone: the window library sets all styles again with each change of
//! its own, and shows windows in a way that may take the focus from the game.
//! All of this runs on the main thread.
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::json;
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    ContentLoadingEventHandler, PermissionRequestedEventHandler, ProcessFailedEventHandler,
    WebResourceRequestedEventHandler,
};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, GetWindowRgn, HGDIOBJ, RGN_ERROR, RGN_OR, SetWindowRgn,
};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, HWND_TOPMOST,
    IsWindowVisible, MA_NOACTIVATE, MINMAXINFO, SET_WINDOW_POS_FLAGS, SW_HIDE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_ENTERSIZEMOVE,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_MOUSEACTIVATE, WM_MOVING, WS_EX_NOACTIVATE,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT,
};
use windows_core::{HSTRING, Interface, Result};

use super::driver::on_main;
use super::hud::{Id, Surface};
use super::{geometry, places};
use crate::bounds::Rect;
use crate::navigation::is_app_url;
use crate::{Shell, diagnostics, identity, webview, window};

const PAGE: &str = "app://hichat/overlay.html";

struct View {
    window: WebviewWindow,
    hwnd: HWND,
    rect: Rect,
    regions: Vec<Rect>,
    /// Where it was put last, in screen pixels.
    placed: RECT,
    /// The window the message field took the focus from.
    before: Option<HWND>,
}

struct Main {
    app: AppHandle,
    env: ICoreWebView2Environment,
}

thread_local! {
    static MAIN: RefCell<Option<Main>> = const { RefCell::new(None) };
    static VIEWS: RefCell<HashMap<Id, View>> = RefCell::default();
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
}

pub fn connect(app: &AppHandle, env: ICoreWebView2Environment) {
    let app = app.clone();
    MAIN.set(Some(Main { app, env }));
}

/// Lets go of WebView2 objects while COM still runs.
pub fn forget() {
    let gone = (MAIN.take(), VIEWS.take());
    drop(gone);
}

pub fn app() -> Option<AppHandle> {
    MAIN.with_borrow(|main| main.as_ref().map(|main| main.app.clone()))
}

/// The view is not held while Windows is called, which calls back.
fn view<T>(id: Id, read: impl FnOnce(&mut View) -> T) -> Option<T> {
    VIEWS.with_borrow_mut(|views| views.get_mut(&id).map(read))
}

fn find(hwnd: HWND) -> Option<Id> {
    VIEWS.with_borrow(|views| {
        let mut all = views.iter();
        all.find(|(_, view)| view.hwnd == hwnd).map(|(id, _)| *id)
    })
}

fn report(id: Id, result: Result<()>) {
    if let Err(error) = result {
        eprintln!("[overlay] {id}: {error}");
    }
}

/// True when the action was only written down, not to be done.
fn hooked(app: &AppHandle, action: &str) -> bool {
    app.state::<Shell>().identity.hooked(action)
}

pub fn cursor() -> Option<(f64, f64)> {
    let mut at = POINT::default();
    // SAFETY: only writes the point.
    unsafe { GetCursorPos(&mut at) }.ok()?;
    Some((at.x.into(), at.y.into()))
}

pub fn open(app: &AppHandle, id: Id, rect: Rect, regions: Vec<Rect>) -> tauri::Result<()> {
    let Some(env) = MAIN.with_borrow(|main| main.as_ref().map(|main| main.env.clone())) else {
        return Ok(());
    };
    let composer = id.surface == Surface::Composer;
    let blank = Url::parse("about:blank").map_err(|e| tauri::Error::Anyhow(e.into()))?;
    let loader = AtomicBool::new(false);
    let shell = app.state::<Shell>();
    let mut builder = WebviewWindowBuilder::new(app, id.to_string(), WebviewUrl::External(blank))
        .title("HiChat overlay")
        .inner_size(rect.width, rect.height)
        .position(rect.x, rect.y)
        .decorations(false)
        .resizable(false)
        .transparent(true)
        .shadow(composer)
        .always_on_top(true)
        .skip_taskbar(true)
        .focusable(composer)
        .focused(false)
        .visible(false)
        .with_environment(env)
        .data_directory(shell.identity.profile.clone())
        .use_https_scheme(true)
        .initialization_script(window::ADAPTER)
        .devtools(cfg!(debug_assertions))
        .browser_accelerator_keys(cfg!(debug_assertions))
        .zoom_hotkeys_enabled(false)
        .general_autofill_enabled(false)
        .disable_drag_drop_handler()
        .on_new_window(|_, _| tauri::webview::NewWindowResponse::Deny)
        .on_navigation(move |url| {
            // The empty page the window starts with, once, and its own.
            (url.as_str() == "about:blank" && !loader.swap(true, Ordering::SeqCst))
                || (is_app_url(url) && url.path() == "/overlay.html")
        });
    if id.surface != Surface::Hud {
        let hud = VIEWS.with_borrow(|views| {
            let mut all = views.iter();
            let hud = all.find(|(id, _)| id.surface == Surface::Hud);
            hud.map(|(_, view)| view.window.clone())
        });
        // It is above the overlay, and goes when that goes.
        let hud = hud.ok_or(tauri::Error::WindowNotFound)?;
        builder = builder.parent(&hud)?;
    }
    let window = builder.build()?;
    let finished = finish_open(app, id, rect, regions, &window);
    if finished.is_err() {
        close(app, id);
        // When it is not in the list yet.
        let _ = window.destroy();
    }
    finished
}

fn finish_open(
    app: &AppHandle,
    id: Id,
    rect: Rect,
    regions: Vec<Rect>,
    window: &WebviewWindow,
) -> tauri::Result<()> {
    let hwnd = window.hwnd()?;
    if id.surface == Surface::Hud {
        window.set_ignore_cursor_events(true)?;
    }
    let view = View {
        window: window.clone(),
        hwnd,
        rect,
        regions,
        placed: RECT::default(),
        before: None,
    };
    VIEWS.with_borrow_mut(|views| views.insert(id, view));
    // SAFETY: our window, on its thread; the procedure is a static function.
    unsafe { SetWindowSubclass(hwnd, Some(procedure), 1, 0).ok() }
        .map_err(|e| tauri::Error::Anyhow(e.into()))?;
    hooked(app, &format!("overlay-open {id} {}", text(rect)));
    place(app, id, rect);
    let target = app.clone();
    window.on_window_event(move |event| on_event(&target, id, event));
    let target = app.clone();
    window.with_webview(move |webview| {
        // SAFETY: tauri runs this on the main thread.
        let result = unsafe { load(&webview.controller(), &webview.environment(), &target, id) };
        if let Err(error) = result {
            eprintln!("[overlay] {id}: {error}");
            on_main(&target, move |overlay, _| overlay.failed(id));
        }
    })
}

/// What `webview::attach` does for the main window, less what only that one
/// has: no saved cookies are touched, and nothing may be asked permission for.
unsafe fn load(
    controller: &ICoreWebView2Controller,
    env: &ICoreWebView2Environment,
    app: &AppHandle,
    id: Id,
) -> Result<()> {
    // SAFETY: the caller is on the main thread; handlers run there too.
    unsafe {
        let webview = controller.CoreWebView2()?;
        let settings = webview.Settings()?;
        settings.SetAreDefaultContextMenusEnabled(false)?;
        settings.SetIsStatusBarEnabled(false)?;
        let settings4 = settings.cast::<ICoreWebView2Settings4>()?;
        settings4.SetIsPasswordAutosaveEnabled(false)?;
        settings4.SetIsGeneralAutofillEnabled(false)?;

        webview
            .cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("app://*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        let mut token = 0;
        let cookies = webview.cast::<ICoreWebView2_2>()?.CookieManager()?;
        let (handle, env, owner) = (app.clone(), env.clone(), id.to_string());
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                webview::requested(&args, &env, &cookies, &handle, &owner)
            })),
            &mut token,
        )?;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?
                    .SetSavesInProfile(false)?;
                args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY)
            })),
            &mut token,
        )?;
        let handle = app.clone();
        webview.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |_, _| {
                let shell = handle.state::<Shell>();
                shell.relay.leases.retire(&id.to_string());
                shell.overlay.reloaded(id);
                Ok(())
            })),
            &mut token,
        )?;
        let handle = app.clone();
        webview.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                // The others are started again, or are the main window's news.
                if kind == COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED
                    || kind == COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED
                {
                    let surface = json!({ "surface": id.surface.name() });
                    diagnostics::write("error", "crash", "overlay_process_gone", &surface);
                    handle.state::<Shell>().overlay.failed(id);
                }
                Ok(())
            })),
            &mut token,
        )?;
        let page = match id.surface {
            Surface::Hud => PAGE.into(),
            other => format!("{PAGE}?surface={}", other.name()),
        };
        webview.Navigate(&HSTRING::from(page))
    }
}

fn on_event(app: &AppHandle, id: Id, event: &WindowEvent) {
    let shell = app.state::<Shell>();
    match event {
        WindowEvent::Moved(_) if id.surface == Surface::Hud => moved(app, id),
        WindowEvent::ScaleFactorChanged { .. } => on_main(app, move |_, app| {
            if DRAGGING.get() {
                reshape(app, id);
            } else if let Some(rect) = view(id, |view| view.rect) {
                place(app, id, rect);
            }
        }),
        // From outside; `close` has already taken it off the list.
        WindowEvent::Destroyed if view(id, |_| ()).is_some() => {
            forget_view(app, id);
            shell.overlay.failed(id);
        }
        _ => {}
    }
}

/// News of our own moves comes here too, late.
fn moved(app: &AppHandle, id: Id) {
    let Some((hwnd, placed)) = view(id, |view| (view.hwnd, view.placed)) else {
        return;
    };
    let now = window_rect(hwnd);
    if (now.left, now.top) == (placed.left, placed.top) {
        return;
    }
    let Some(at) = places::logical(&window::screens(app), rect_of(now)) else {
        return;
    };
    view(id, |view| {
        view.placed = now;
        (view.rect.x, view.rect.y) = (at.x, at.y);
    });
    app.state::<Shell>().overlay.moved(id, (at.x, at.y));
}

fn window_rect(hwnd: HWND) -> RECT {
    let mut rect = RECT::default();
    // SAFETY: only writes the rectangle; a dead window leaves it empty.
    let _ = unsafe { GetWindowRect(hwnd, &mut rect) };
    rect
}

fn rect_of(rect: RECT) -> Rect {
    Rect {
        x: rect.left.into(),
        y: rect.top.into(),
        width: (rect.right - rect.left).into(),
        height: (rect.bottom - rect.top).into(),
    }
}

#[allow(clippy::cast_possible_truncation)]
fn pixels(rect: Rect) -> RECT {
    let (left, top) = (rect.x.round() as i32, rect.y.round() as i32);
    RECT {
        left,
        top,
        right: left + rect.width.round() as i32,
        bottom: top + rect.height.round() as i32,
    }
}

fn set_position(hwnd: HWND, to: RECT) -> Result<()> {
    let flags = SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER;
    let (width, height) = (to.right - to.left, to.bottom - to.top);
    // SAFETY: our window, on its thread.
    unsafe { SetWindowPos(hwnd, None, to.left, to.top, width, height, flags) }
}

pub fn place(app: &AppHandle, id: Id, rect: Rect) {
    let Some(screen) = places::screen_for(&window::screens(app), rect) else {
        return;
    };
    let to = pixels(screen.to_physical(rect));
    let hwnd = view(id, |view| {
        (view.rect, view.placed) = (rect, to);
        view.hwnd
    });
    let Some(hwnd) = hwnd else { return };
    report(id, set_position(hwnd, to));
    if window_rect(hwnd) != to {
        // It came to a screen of another scale, and was resized for that.
        report(id, set_position(hwnd, to));
    }
    reshape(app, id);
}

pub fn shape(app: &AppHandle, id: Id, regions: Vec<Rect>) {
    view(id, |view| view.regions = regions);
    reshape(app, id);
}

/// Cuts the window to its regions; clicks beside them go to the game.
fn reshape(app: &AppHandle, id: Id) {
    let found = view(id, |view| (view.hwnd, view.rect, view.regions.clone()));
    let Some((hwnd, rect, regions)) = found else {
        return;
    };
    let screen = places::screen_for(&window::screens(app), rect);
    let Some(scale) = screen.map(|screen| screen.scale) else {
        return;
    };
    // SAFETY: Windows owns the region once `SetWindowRgn` took it; the parts
    // are deleted here.
    let done = unsafe {
        if regions.is_empty() {
            SetWindowRgn(hwnd, None, true) != 0
        } else {
            let whole = CreateRectRgn(0, 0, 0, 0);
            let mut good = true;
            for region in regions {
                let part = pixels(Rect {
                    x: region.x * scale,
                    y: region.y * scale,
                    width: region.width * scale,
                    height: region.height * scale,
                });
                let part = CreateRectRgn(part.left, part.top, part.right, part.bottom);
                good &= CombineRgn(Some(whole), Some(whole), Some(part), RGN_OR) != RGN_ERROR;
                let _ = DeleteObject(HGDIOBJ(part.0));
            }
            let set = good && SetWindowRgn(hwnd, Some(whole), true) != 0;
            if !set {
                let _ = DeleteObject(HGDIOBJ(whole.0));
            }
            set
        }
    };
    if !done {
        // Without its shape it would catch clicks meant for the game.
        eprintln!("[overlay] {id}: no shape");
        on_main(app, move |overlay, _| overlay.failed(id));
    }
}

/// Above the game, which keeps the keyboard.
pub fn show(app: &AppHandle, id: Id) {
    let Some(hwnd) = view(id, |view| view.hwnd) else {
        return;
    };
    if hooked(app, &format!("overlay-show {id}")) {
        return;
    }
    let flags: SET_WINDOW_POS_FLAGS = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
    // SAFETY: our window, on its thread.
    report(id, unsafe {
        SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags)
    });
}

/// Only the message field, which the person asked to write in.
pub fn show_focused(app: &AppHandle, id: Id) {
    // SAFETY: only reads.
    let front = unsafe { GetForegroundWindow() };
    let window = view(id, |view| {
        if front != view.hwnd && !front.is_invalid() {
            view.before = Some(front);
        }
        view.window.clone()
    });
    if let Some(window) = window
        && !hooked(app, &format!("overlay-focus {id}"))
    {
        window::report(window.show());
        // Not `set_focus`: when Windows refuses it, that presses Alt, and the
        // game would get the key. A click on our window has just been the
        // last input, so Windows allows this; the page follows by itself.
        if let Some(hwnd) = view(id, |view| view.hwnd) {
            // SAFETY: our own window.
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
    }
}

pub fn hide(app: &AppHandle, id: Id) {
    let Some(hwnd) = view(id, |view| view.hwnd) else {
        return;
    };
    if !hooked(app, &format!("overlay-hide {id}")) {
        // SAFETY: our window, on its thread.
        let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
    }
}

pub fn click_through(app: &AppHandle, id: Id, on: bool) {
    let Some(hwnd) = view(id, |view| view.hwnd) else {
        return;
    };
    hooked(app, &format!("overlay-click-through {id} {on}"));
    // It stays a layered window either way.
    let flag = isize::try_from(WS_EX_TRANSPARENT.0).unwrap_or(0);
    // SAFETY: our window, on its thread; no other style changes.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let style = if on { style | flag } else { style & !flag };
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, style);
    }
}

fn forget_view(app: &AppHandle, id: Id) -> Option<View> {
    let gone = VIEWS.with_borrow_mut(|views| views.remove(&id));
    app.state::<Shell>().relay.leases.retire(&id.to_string());
    gone
}

pub fn close(app: &AppHandle, id: Id) {
    let Some(view) = forget_view(app, id) else {
        return;
    };
    hooked(app, &format!("overlay-close {id}"));
    // SAFETY: only our own window gives the focus back, and only while it
    // has it.
    unsafe {
        if let Some(before) = view.before
            && GetForegroundWindow() == view.hwnd
        {
            let _ = SetForegroundWindow(before);
        }
    }
    window::report(view.window.destroy());
}

/// Before the window library's own procedure.
unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    w: WPARAM,
    l: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ENTERSIZEMOVE => DRAGGING.set(true),
        WM_EXITSIZEMOVE => DRAGGING.set(false),
        WM_MOUSEACTIVATE if find(hwnd).is_some_and(|id| id.surface != Surface::Composer) => {
            return LRESULT(isize::try_from(MA_NOACTIVATE).unwrap_or(0));
        }
        WM_MOVING => {
            // SAFETY: Windows sends a rectangle it reads back.
            if let Some(rect) = unsafe { (l.0 as *mut RECT).as_mut() }
                && let Some(kept) = kept_inside(*rect)
            {
                *rect = kept;
                return LRESULT(1);
            }
        }
        _ => {}
    }
    // SAFETY: the message as it came.
    let result = unsafe { DefSubclassProc(hwnd, message, w, l) };
    if message == WM_GETMINMAXINFO {
        // Otherwise no window is narrower than a title bar with its buttons.
        // SAFETY: Windows sends this structure and reads it back.
        if let Some(info) = unsafe { (l.0 as *mut MINMAXINFO).as_mut() } {
            info.ptMinTrackSize = POINT { x: 1, y: 1 };
        }
    }
    result
}

/// A dragged overlay stays over the game.
fn kept_inside(rect: RECT) -> Option<RECT> {
    let app = app()?;
    let area = app.state::<Shell>().overlay.drag_area()?;
    let screens = window::screens(&app);
    let now = places::logical(&screens, rect_of(rect))?;
    let (x, y) = geometry::constrain((now.x, now.y), now, area);
    if (x - now.x).abs() < 1.0 && (y - now.y).abs() < 1.0 {
        return None;
    }
    let to = Rect { x, y, ..now };
    let to = pixels(places::screen_for(&screens, to)?.to_physical(to));
    Some(RECT {
        right: to.left + rect.right - rect.left,
        bottom: to.top + rect.bottom - rect.top,
        ..to
    })
}

// --- Test runs ---

fn text(rect: Rect) -> String {
    format!("{} {} {} {}", rect.x, rect.y, rect.width, rect.height)
}

/// Moves the main overlay as a hand would, without any input.
pub fn drag(app: &AppHandle, x: f64, y: f64) {
    let hud = VIEWS.with_borrow(|views| {
        let mut all = views.iter();
        let hud = all.find(|(id, _)| id.surface == Surface::Hud);
        hud.map(|(_, view)| (view.hwnd, view.rect))
    });
    let Some((hwnd, rect)) = hud else { return };
    let to = Rect { x, y, ..rect };
    let Some(screen) = places::screen_for(&window::screens(app), to) else {
        return;
    };
    let mut to = pixels(screen.to_physical(to));
    // SAFETY: a message to our own window with a rectangle that outlives it.
    unsafe {
        SendMessageW(
            hwnd,
            WM_MOVING,
            None,
            Some(LPARAM(std::ptr::from_mut(&mut to) as isize)),
        );
    }
    window::report(set_position(hwnd, to).map_err(|e| tauri::Error::Anyhow(e.into())));
}

/// Writes down what Windows says about each window.
pub fn describe(app: &AppHandle) {
    let Some(hooks) = &app.state::<Shell>().identity.hooks else {
        return;
    };
    let mut all = VIEWS.with_borrow(|views| {
        let all = views.iter().map(|(id, view)| (*id, view.hwnd, view.rect));
        all.collect::<Vec<_>>()
    });
    all.sort_by_key(|(id, ..)| id.generation);
    for (id, hwnd, rect) in all {
        // SAFETY: only reads; the region is ours to delete.
        let (style, visible, shaped) = unsafe {
            let region = CreateRectRgn(0, 0, 0, 0);
            let shaped = GetWindowRgn(hwnd, region) != RGN_ERROR;
            let _ = DeleteObject(HGDIOBJ(region.0));
            let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            (style, IsWindowVisible(hwnd).as_bool(), shaped)
        };
        let has = |flag: u32| style & isize::try_from(flag).unwrap_or(0) != 0;
        let real = places::logical(&window::screens(app), rect_of(window_rect(hwnd)));
        let state = json!({
            "id": id.to_string(), "surface": id.surface.name(), "visible": visible, "shaped": shaped,
            "topmost": has(WS_EX_TOPMOST.0), "noActivate": has(WS_EX_NOACTIVATE.0),
            "clickThrough": has(WS_EX_TRANSPARENT.0), "wanted": text(rect), "real": real.map(text),
        });
        identity::note(hooks, &format!("overlay-state {state}"));
    }
    identity::note(hooks, "overlay-state end");
}
