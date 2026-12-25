//! The WebView2 side: an environment with the `app` scheme, and the answers
//! to its requests.
//!
//! tauri-runtime-wry can register custom schemes only as
//! `http://<name>.localhost` on Windows. The client, its saved data and the
//! server's CORS list all know `app://hichat`, so the shell creates the
//! environment itself and hands it to wry.
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewWindow};
use url::Url;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::{
    CallDevToolsProtocolMethodCompletedHandler, ContentLoadingEventHandler,
    CoreWebView2CustomSchemeRegistration, CoreWebView2EnvironmentOptions,
    CreateCoreWebView2ControllerCompletedHandler, CreateCoreWebView2EnvironmentCompletedHandler,
    DevToolsProtocolEventReceivedEventHandler, PermissionRequestedEventHandler,
    ProcessFailedEventHandler, ScreenCaptureStartingEventHandler, WebResourceRequestedEventHandler,
    take_pwstr, wait_with_pump,
};
use windows::Win32::Foundation::{E_POINTER, E_UNEXPECTED};
use windows::Win32::System::Com::{
    COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize, ISequentialStream, IStream,
};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::Win32::UI::WindowsAndMessaging::HWND_MESSAGE;
use windows_core::{AgileReference, HSTRING, Interface, PCWSTR, PWSTR, Result};

use crate::Shell;
use crate::assets::{self, SECURITY_HEADERS};
use crate::cookies::{Jar, MEDIA_COOKIE, MEDIA_PATH, Mirror, Stored};
use crate::media;
use crate::navigation::is_internal;
use crate::upstream::is_api_url;
use crate::window::MAIN;
use crate::{crash, diagnostics, old_data, relay};

/// wry's own switches, which it passes only when it makes the environment,
/// then those that keep timers, audio and video running while the window is
/// covered, minimised or hidden: a call must go on.
const BROWSER_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection,\
     CalculateNativeWinOcclusion --autoplay-policy=no-user-gesture-required \
     --disable-background-timer-throttling --disable-renderer-backgrounding \
     --disable-backgrounding-occluded-windows";

/// A shell that was killed leaves its browser processes for a moment, and
/// they keep the profile: ERROR_BUSY, or ERROR_INVALID_STATE when they were
/// started with other switches.
const PROFILE_IN_USE: [i32; 2] = [0x8007_00AA_u32.cast_signed(), 0x8007_139F_u32.cast_signed()];
const PROFILE_WAIT: Duration = Duration::from_secs(20);

pub struct Options<'a> {
    pub profile: &'a Path,
    pub gpu: bool,
    pub more_args: &'a str,
}

/// Keeps the browser process, and with it the profile, until the main window
/// has its own controller.
pub struct Probe(ICoreWebView2Controller);

impl Drop for Probe {
    fn drop(&mut self) {
        // SAFETY: made and dropped on the main thread.
        unsafe {
            let _ = self.0.Close();
        }
    }
}

/// Runs on the main thread, after `win::init_com`.
pub fn start(options: &Options) -> Result<(ICoreWebView2Environment, Probe)> {
    let started = Instant::now();
    loop {
        // Environment creation succeeds even when the profile is taken; the
        // first controller is what fails.
        let result = environment(options)
            .and_then(|env| controller(&env).map(|controller| (env, Probe(controller))));
        match result {
            Err(error)
                if PROFILE_IN_USE.contains(&error.code().0) && started.elapsed() < PROFILE_WAIT =>
            {
                eprintln!("[webview] the profile is in use, trying again: {error}");
                pumped_sleep(Duration::from_millis(500))?;
            }
            result => return result,
        }
    }
}

/// Waits while messages, which WebView2 needs, keep flowing.
fn pumped_sleep(time: Duration) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::{KillTimer, SetTimer};
    let (tx, rx) = mpsc::channel();
    let millis = u32::try_from(time.as_millis()).unwrap_or(u32::MAX);
    std::thread::spawn(move || {
        std::thread::sleep(time);
        let _ = tx.send(());
    });
    // SAFETY: a thread timer without a callback only makes GetMessage return,
    // so that the channel is looked at again.
    unsafe {
        let timer = SetTimer(None, 0, millis, None);
        let done = wait_with_pump(rx);
        let _ = KillTimer(None, timer);
        done.map_err(|_| E_UNEXPECTED.into())
    }
}

fn environment(options: &Options) -> Result<ICoreWebView2Environment> {
    let mut arguments = BROWSER_ARGS.to_string();
    if !options.gpu {
        arguments += " --disable-gpu";
    }
    if !options.more_args.is_empty() {
        arguments += " ";
        arguments += options.more_args;
    }
    let scheme = CoreWebView2CustomSchemeRegistration::new("app".into());
    let environment = CoreWebView2EnvironmentOptions::default();
    let (tx, rx) = mpsc::channel();
    // SAFETY: called on the main thread, with arguments that outlive it.
    unsafe {
        scheme.set_treat_as_secure(true);
        scheme.set_has_authority_component(true);
        scheme.set_allowed_origins(vec!["app://hichat".into()]);
        environment.set_scheme_registrations(vec![Some(scheme.into())]);
        environment.set_additional_browser_arguments(arguments);
        // Dumps stay on this computer instead of going to Microsoft.
        environment.set_is_custom_crash_reporting_enabled(true);
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(options.profile),
            &ICoreWebView2EnvironmentOptions::from(environment),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, env| {
                let result = code.and_then(|()| env.ok_or_else(|| E_POINTER.into()));
                tx.send(result).map_err(|_| E_UNEXPECTED.into())
            })),
        )?;
    }
    wait_with_pump(rx).map_err(|_| windows_core::Error::from(E_UNEXPECTED))?
}

fn controller(env: &ICoreWebView2Environment) -> Result<ICoreWebView2Controller> {
    let (tx, rx) = mpsc::channel();
    // SAFETY: called on the main thread; a message-only parent is allowed.
    unsafe {
        env.CreateCoreWebView2Controller(
            HWND_MESSAGE,
            &CreateCoreWebView2ControllerCompletedHandler::create(Box::new(
                move |code, controller| {
                    let result = code.and_then(|()| controller.ok_or_else(|| E_POINTER.into()));
                    tx.send(result).map_err(|_| E_UNEXPECTED.into())
                },
            )),
        )?;
    }
    wait_with_pump(rx).map_err(|_| windows_core::Error::from(E_UNEXPECTED))?
}

/// Runs `work` with the window's WebView2 on the main thread.
pub async fn with_core<T: Send + 'static>(
    window: &WebviewWindow,
    work: impl FnOnce(&ICoreWebView2) -> Result<T> + Send + 'static,
) -> std::result::Result<T, String> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |webview| {
            // SAFETY: tauri runs this on the main thread.
            let core = unsafe { webview.controller().CoreWebView2() };
            let _ = tx.send(core.and_then(|core| work(&core)));
        })
        .map_err(|e| e.to_string())?;
    let result = rx.await.map_err(|_| "the window is closed")?;
    result.map_err(|e| e.to_string())
}

/// While nobody sees the window its page keeps running, a call too, but
/// WebView2 gives back the memory it can.
pub fn save_memory(window: &WebviewWindow, on: bool) {
    let level = if on {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW
    } else {
        COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL
    };
    let result = window.with_webview(move |webview| {
        // SAFETY: tauri runs this on the main thread.
        let result = unsafe {
            let core = webview.controller().CoreWebView2();
            let core = core.and_then(|core| core.cast::<ICoreWebView2_19>());
            core.and_then(|core| {
                let mut now = COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL::default();
                core.MemoryUsageTargetLevel(&mut now)?;
                if now == level {
                    return Ok(());
                }
                core.SetMemoryUsageTargetLevel(level)
            })
        };
        if let Err(error) = result {
            eprintln!("[webview] memory level: {error}");
        }
    });
    if let Err(error) = result {
        eprintln!("[webview] memory level: {error}");
    }
}

pub async fn user_agent(window: &WebviewWindow) -> std::result::Result<String, String> {
    with_core(window, |core| {
        // SAFETY: on the main thread.
        unsafe {
            let settings = core.Settings()?.cast::<ICoreWebView2Settings2>()?;
            text(|out| settings.UserAgent(out))
        }
    })
    .await
}

/// For an answer the page did not ask for with a request of its own.
pub async fn mirror_cookies(
    window: &WebviewWindow,
    changes: Vec<Mirror>,
) -> std::result::Result<(), String> {
    with_core(window, move |core| {
        // SAFETY: on the main thread.
        unsafe {
            let cookies = core.cast::<ICoreWebView2_2>()?.CookieManager()?;
            changes.iter().try_for_each(|c| mirror(&cookies, c))
        }
    })
    .await
}

pub fn dumps_folder(env: &ICoreWebView2Environment) -> Result<PathBuf> {
    // SAFETY: called on the main thread.
    unsafe {
        let env = env.cast::<ICoreWebView2Environment11>()?;
        text(|out| env.FailureReportFolderPath(out)).map(Into::into)
    }
}

/// A dead page answers nothing.
const DEVTOOLS_WAIT: Duration = Duration::from_secs(60);

/// Calls a method of the DevTools protocol, inside this process.
pub async fn devtools(
    window: &WebviewWindow,
    method: &'static str,
    params: &Value,
) -> std::result::Result<Value, String> {
    let params = params.to_string();
    let (tx, rx) = tokio::sync::oneshot::channel();
    with_core(window, move |core| {
        // SAFETY: on the main thread; the strings are copied.
        unsafe {
            core.CallDevToolsProtocolMethod(
                &HSTRING::from(method),
                &HSTRING::from(params),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
                    move |result, answer| {
                        let _ = tx.send(result.map(|()| answer));
                        Ok(())
                    },
                )),
            )
        }
    })
    .await?;
    let answer = tokio::time::timeout(DEVTOOLS_WAIT, rx)
        .await
        .map_err(|_| format!("{method}: no answer"))?
        .map_err(|_| format!("{method}: the page is gone"))?
        .map_err(|e| format!("{method}: {e}"))?;
    serde_json::from_str(&answer).map_err(|e| e.to_string())
}

/// The next event of one name. Made before the call that causes it.
pub struct DevtoolsEvent {
    window: WebviewWindow,
    name: &'static str,
    token: i64,
    event: tokio::sync::oneshot::Receiver<String>,
}

pub async fn devtools_event(
    window: &WebviewWindow,
    name: &'static str,
) -> std::result::Result<DevtoolsEvent, String> {
    let (tx, event) = tokio::sync::oneshot::channel();
    let mut tx = Some(tx);
    let token = with_core(window, move |core| {
        let mut token = 0;
        // SAFETY: on the main thread.
        unsafe {
            core.GetDevToolsProtocolEventReceiver(&HSTRING::from(name))?
                .add_DevToolsProtocolEventReceived(
                    &DevToolsProtocolEventReceivedEventHandler::create(Box::new(move |_, args| {
                        if let (Some(args), Some(tx)) = (args, tx.take()) {
                            let _ = tx.send(text(|out| args.ParameterObjectAsJson(out))?);
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
        }
        Ok(token)
    })
    .await?;
    Ok(DevtoolsEvent {
        window: window.clone(),
        name,
        token,
        event,
    })
}

impl DevtoolsEvent {
    pub async fn wait(mut self) -> std::result::Result<Value, String> {
        let event = tokio::time::timeout(DEVTOOLS_WAIT, &mut self.event)
            .await
            .map_err(|_| format!("{}: did not come", self.name))?
            .map_err(|_| format!("{}: the page is gone", self.name))?;
        serde_json::from_str(&event).map_err(|e| e.to_string())
    }
}

impl Drop for DevtoolsEvent {
    fn drop(&mut self) {
        let (name, token) = (self.name, self.token);
        let _ = self.window.with_webview(move |webview| {
            // SAFETY: tauri runs this on the main thread.
            unsafe {
                let core = webview.controller().CoreWebView2();
                let receiver =
                    core.and_then(|c| c.GetDevToolsProtocolEventReceiver(&HSTRING::from(name)));
                let _ = receiver.and_then(|r| r.remove_DevToolsProtocolEventReceived(token));
            }
        });
    }
}

/// Reads a string that WebView2 allocates.
fn text(get: impl FnOnce(*mut PWSTR) -> Result<()>) -> Result<String> {
    let mut value = PWSTR::null();
    get(&mut value)?;
    Ok(take_pwstr(value))
}

/// A request whose answer is being made. WebView2 objects stay on the main
/// thread; the worker knows only the number.
struct Waiting {
    args: ICoreWebView2WebResourceRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
    env: ICoreWebView2Environment,
    cookies: ICoreWebView2CookieManager,
}

thread_local! {
    static WAITING: RefCell<(u64, HashMap<u64, Waiting>)> = RefCell::default();
}

/// Lets go of WebView2 objects while COM still runs.
pub fn forget_requests() {
    let waiting = WAITING.with_borrow_mut(|(_, waiting)| std::mem::take(waiting));
    drop(waiting);
}

/// Connects a new, still empty window to the shell and loads the client.
pub fn attach(window: &WebviewWindow) -> tauri::Result<()> {
    let app = window.app_handle().clone();
    window.with_webview(move |webview| {
        let env = webview.environment();
        // SAFETY: tauri runs this on the main thread.
        let result = unsafe { connect(&webview.controller(), &env, &app) };
        if let Err(error) = result {
            crate::fatal(
                &app.state::<Shell>().identity,
                &format!("WebView2 could not be set up: {error}"),
            );
        }
    })
}

unsafe fn connect(
    controller: &ICoreWebView2Controller,
    env: &ICoreWebView2Environment,
    app: &AppHandle,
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

        let cookies = webview.cast::<ICoreWebView2_2>()?.CookieManager()?;
        restore_media_cookies(&cookies, &app.state::<Shell>().relay.jar)?;

        webview
            .cast::<ICoreWebView2_22>()?
            .AddWebResourceRequestedFilterWithRequestSourceKinds(
                &HSTRING::from("app://*"),
                COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
                COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
            )?;
        media::transport::attach(&webview, env);
        refuse_own_capture(&webview)?;
        let mut token = 0;
        let (handle, env) = (app.clone(), env.clone());
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                requested(&args, &env, &cookies, &handle, MAIN)
            })),
            &mut token,
        )?;
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;
                let origin = text(|out| args.Uri(out))?;
                // Decided every time, never remembered in the profile.
                args.cast::<ICoreWebView2PermissionRequestedEventArgs3>()?
                    .SetSavesInProfile(false)?;
                args.SetState(if permitted(kind, &origin) {
                    COREWEBVIEW2_PERMISSION_STATE_ALLOW
                } else {
                    COREWEBVIEW2_PERMISSION_STATE_DENY
                })
            })),
            &mut token,
        )?;
        // A new document replaces the one that made the requests. Moves
        // within a page do not raise this.
        let handle = app.clone();
        webview.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |_, _| {
                handle.state::<Shell>().retire_page();
                Ok(())
            })),
            &mut token,
        )?;
        let handle = app.clone();
        webview.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let args = args.cast::<ICoreWebView2ProcessFailedEventArgs2>()?;
                let mut failure = crash::Failure {
                    kind: COREWEBVIEW2_PROCESS_FAILED_KIND::default(),
                    reason: COREWEBVIEW2_PROCESS_FAILED_REASON::default(),
                    exit_code: 0,
                    description: text(|out| args.ProcessDescription(out)).unwrap_or_default(),
                };
                args.ProcessFailedKind(&mut failure.kind)?;
                args.Reason(&mut failure.reason)?;
                args.ExitCode(&mut failure.exit_code)?;
                crash::process_failed(&handle, &failure);
                Ok(())
            })),
            &mut token,
        )?;
        webview.Navigate(&HSTRING::from(app.state::<Shell>().old_data.page()))
    }
}

/// The page's getDisplayMedia is HiChat's own picker. WebView2's, which the
/// page could still reach through an empty frame, stays closed.
unsafe fn refuse_own_capture(webview: &ICoreWebView2) -> Result<()> {
    let Ok(webview) = webview.cast::<ICoreWebView2_27>() else {
        eprintln!("[webview] this WebView2 cannot refuse its own screen picker");
        return Ok(());
    };
    // SAFETY: the caller is on the main thread; the handler runs there too.
    unsafe {
        webview.add_ScreenCaptureStarting(
            &ScreenCaptureStartingEventHandler::create(Box::new(|_, args| {
                args.map_or(Ok(()), |args| args.SetCancel(true))
            })),
            &mut 0,
        )
    }
}

/// The kinds electron/main.ts allows, as far as WebView2 asks: it has no
/// request for full screen or protected media.
fn permitted(kind: COREWEBVIEW2_PERMISSION_KIND, origin: &str) -> bool {
    is_internal(origin)
        && (kind == COREWEBVIEW2_PERMISSION_KIND_MICROPHONE
            || kind == COREWEBVIEW2_PERMISSION_KIND_CAMERA)
}

/// `owner` is the label of the window that asks; its requests are its own.
pub unsafe fn requested(
    args: &ICoreWebView2WebResourceRequestedEventArgs,
    env: &ICoreWebView2Environment,
    cookies: &ICoreWebView2CookieManager,
    app: &AppHandle,
    owner: &str,
) -> Result<()> {
    // SAFETY: event arguments are used on the main thread, within the event
    // or under the deferral.
    unsafe {
        let request = args.Request()?;
        let uri = text(|out| request.Uri(out))?;
        // Every handler hears every request that any filter matches; Tauri's
        // own messages (https://ipc.localhost) belong to wry's.
        if !uri.starts_with("app:") {
            return Ok(());
        }
        let method = text(|out| request.Method(out))?;
        let mut headers = Vec::new();
        let iterator = request.Headers()?.GetIterator()?;
        let mut more = windows_core::BOOL::default();
        iterator.HasCurrentHeader(&mut more)?;
        while more.as_bool() {
            let (mut name, mut value) = (PWSTR::null(), PWSTR::null());
            iterator.GetCurrentHeader(&mut name, &mut value)?;
            headers.push((take_pwstr(name), take_pwstr(value)));
            iterator.MoveNext(&mut more)?;
        }
        let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT::default();
        args.ResourceContext(&mut context)?;
        let document = context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT;
        // An error here is the usual case: no body.
        let body = match request.Content() {
            Ok(stream) => Some(AgileReference::new(&stream)?),
            Err(_) => None,
        };
        let waiting = Waiting {
            args: args.clone(),
            deferral: args.GetDeferral()?,
            env: env.clone(),
            cookies: cookies.clone(),
        };
        let id = WAITING.with_borrow_mut(|(last, all)| {
            *last += 1;
            all.insert(*last, waiting);
            *last
        });
        let (app, owner) = (app.clone(), owner.to_owned());
        tauri::async_runtime::spawn(async move {
            let reply = answer(&app, &owner, uri, method, headers, body, document).await;
            // Fails only when the event loop has ended.
            let _ = app.run_on_main_thread(move || {
                if let Err(error) = finish(id, reply) {
                    eprintln!("[webview] an answer was not delivered: {error}");
                }
            });
        });
    }
    Ok(())
}

/// A body made on a worker and read by WebView2.
struct Body(Option<IStream>);

// SAFETY: SHCreateMemStream's stream is thread-safe since Windows 8.
unsafe impl Send for Body {}

impl Body {
    fn new(bytes: &[u8]) -> Self {
        if bytes.is_empty() {
            return Self(None);
        }
        // SAFETY: the bytes are copied.
        Self(unsafe { SHCreateMemStream(Some(bytes)) })
    }
}

struct Reply {
    status: u16,
    reason: String,
    headers: String,
    body: Body,
    mirror: Vec<Mirror>,
}

/// None is a network error to the page.
async fn answer(
    app: &AppHandle,
    owner: &str,
    uri: String,
    method: String,
    headers: Vec<(String, String)>,
    body: Option<AgileReference<IStream>>,
    document: bool,
) -> Option<Reply> {
    let shell = app.state::<Shell>();
    if let Some(found) = old_data::answer(app, &uri, &method) {
        return Some(Reply {
            status: found.status,
            // Never empty: WebView2 then does not deliver the answer.
            reason: if found.status == 200 { "OK" } else { "Error" }.into(),
            headers: header_block(&[
                ("content-type".into(), found.content_type.into()),
                ("cache-control".into(), "no-store".into()),
            ]),
            body: Body::new(&found.body),
            mirror: Vec::new(),
        });
    }
    let api = Url::parse(&uri).ok().filter(is_api_url);
    let Some(url) = api else {
        let root = shell.identity.dist.clone();
        return tokio::task::spawn_blocking(move || {
            let asset = assets::respond(&uri, &method, document, &root);
            Reply {
                status: asset.status,
                reason: asset.reason.into(),
                headers: header_block(&[("content-type".into(), asset.content_type.into())]),
                body: Body::new(&asset.body),
                mirror: Vec::new(),
            }
        })
        .await
        .ok();
    };
    let sent = async {
        let body = match body {
            None => Vec::new(),
            Some(stream) => tokio::task::spawn_blocking(move || read_all(&stream))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| e.to_string())?,
        };
        shell
            .relay
            .send(
                owner,
                relay::Request {
                    url,
                    method,
                    headers,
                    body,
                },
            )
            .await
    };
    match sent.await {
        Ok(response) => Some(Reply {
            status: response.status,
            reason: response.reason,
            headers: header_block(&response.headers),
            body: Body::new(&response.body),
            mirror: response.mirror,
        }),
        Err(error) => {
            eprintln!("[relay] request failed: {error}");
            diagnostics::debug("request_failed", &json!({ "error": error }));
            None
        }
    }
}

fn header_block(headers: &[(String, String)]) -> String {
    let own = SECURITY_HEADERS.iter().map(|(name, value)| (*name, *value));
    headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .filter(|(name, _)| !SECURITY_HEADERS.iter().any(|(own, _)| own == name))
        .chain(own)
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("\r\n")
}

/// On a worker: the stream can belong to the main thread, which then serves
/// one chunk at a time between its other messages.
fn read_all(stream: &AgileReference<IStream>) -> Result<Vec<u8>> {
    struct Com;
    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: balances the call below on the same thread.
            unsafe { CoUninitialize() }
        }
    }
    // SAFETY: COM is initialised for the calls, and `Read` is given the
    // buffer's real size.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _com = Com;
        let stream: ISequentialStream = stream.resolve()?.cast()?;
        let mut body = Vec::new();
        let mut buffer = vec![0u8; 256 * 1024];
        loop {
            let size = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
            let mut read = 0;
            stream
                .Read(buffer.as_mut_ptr().cast(), size, Some(&mut read))
                .ok()?;
            if read == 0 {
                return Ok(body);
            }
            body.extend_from_slice(&buffer[..read as usize]);
        }
    }
}

fn finish(id: u64, reply: Option<Reply>) -> Result<()> {
    let Some(waiting) = WAITING.with_borrow_mut(|(_, all)| all.remove(&id)) else {
        return Ok(());
    };
    // SAFETY: on the main thread, before the deferral completes.
    unsafe {
        let set = reply.map_or(Ok(()), |reply| {
            // First, so that an image the page asks for next has its cookie.
            for change in &reply.mirror {
                mirror(&waiting.cookies, change)?;
            }
            let response = waiting.env.CreateWebResourceResponse(
                reply.body.0.as_ref(),
                i32::from(reply.status),
                &HSTRING::from(reply.reason),
                &HSTRING::from(reply.headers),
            )?;
            waiting.args.SetResponse(&response)
        });
        waiting.deferral.Complete()?;
        set
    }
}

unsafe fn mirror(cookies: &ICoreWebView2CookieManager, change: &Mirror) -> Result<()> {
    // SAFETY: the caller is on the main thread.
    unsafe {
        match change {
            Mirror::Set(cookie) => set_cookie(cookies, cookie),
            Mirror::Delete { host } => cookies.DeleteCookiesWithDomainAndPath(
                &HSTRING::from(MEDIA_COOKIE),
                &HSTRING::from(host),
                &HSTRING::from(MEDIA_PATH),
            ),
        }
    }
}

unsafe fn set_cookie(cookies: &ICoreWebView2CookieManager, stored: &Stored) -> Result<()> {
    // SAFETY: the caller is on the main thread.
    unsafe {
        let cookie = cookies.CreateCookie(
            &HSTRING::from(&stored.name),
            &HSTRING::from(&stored.value),
            &HSTRING::from(&stored.host),
            &HSTRING::from(&stored.path),
        )?;
        cookie.SetIsHttpOnly(true)?;
        cookie.SetIsSecure(true)?;
        // The page is on another site than the server.
        cookie.SetSameSite(COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE)?;
        if let Some(at) = stored.expires {
            #[allow(clippy::cast_precision_loss)]
            cookie.SetExpires(at as f64)?;
        }
        cookies.AddOrUpdateCookie(&cookie)
    }
}

/// The jar decides: a cookie it no longer has must not stay in the browser.
unsafe fn restore_media_cookies(cookies: &ICoreWebView2CookieManager, jar: &Jar) -> Result<()> {
    // SAFETY: the caller is on the main thread.
    unsafe {
        cookies.DeleteAllCookies()?;
        for stored in jar.media() {
            set_cookie(cookies, &stored)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_our_origin_gets_microphone_and_camera() {
        let own = "app://hichat/";
        assert!(permitted(COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, own));
        assert!(permitted(COREWEBVIEW2_PERMISSION_KIND_CAMERA, own));
        for kind in [
            COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION,
            COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS,
            COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ,
            COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS,
        ] {
            assert!(!permitted(kind, own));
        }
        for origin in ["https://evil.example/", "app://hichat.evil.example/", ""] {
            assert!(!permitted(COREWEBVIEW2_PERMISSION_KIND_MICROPHONE, origin));
        }
    }

    #[test]
    fn the_servers_policy_headers_give_way_to_the_shells() {
        let block = header_block(&[
            ("content-type".into(), "text/html".into()),
            ("content-security-policy".into(), "script-src *".into()),
        ]);
        assert!(block.starts_with("content-type: text/html\r\n"));
        assert_eq!(block.matches("content-security-policy").count(), 1);
        assert!(!block.contains("script-src *"));
    }
}
