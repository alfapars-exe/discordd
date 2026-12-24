//! Serves the renderer at `app://hichat`, the origin the Electron shell has,
//! instead of the `http://tauri.localhost` that wry rewrites schemes to.
use std::path::PathBuf;
use std::sync::mpsc;
use webview2_com::Microsoft::Web::WebView2::Win32::*;
use webview2_com::*;
use windows::Win32::Foundation::{E_POINTER, E_UNEXPECTED};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows_core::{Interface, HSTRING, PCWSTR, PWSTR};

pub fn environment(profile: &str) -> windows_core::Result<ICoreWebView2Environment> {
    let scheme = CoreWebView2CustomSchemeRegistration::new("app".into());
    let options = CoreWebView2EnvironmentOptions::default();
    unsafe {
        scheme.set_treat_as_secure(true);
        scheme.set_has_authority_component(true);
        scheme.set_allowed_origins(vec!["app://hichat".into()]);
        options.set_scheme_registrations(vec![Some(scheme.into())]);
        options.set_additional_browser_arguments(
            std::env::var("TRIAL_BROWSER_ARGS").unwrap_or_else(|_| {
                "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --autoplay-policy=no-user-gesture-required".into()
            }),
        );
        // wry does this itself, but only when it creates the environment.
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );
        let (tx, rx) = mpsc::channel();
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(profile),
            &ICoreWebView2EnvironmentOptions::from(options),
            &CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |code, env| {
                let result = code.and_then(|()| env.ok_or_else(|| E_POINTER.into()));
                tx.send(result).map_err(|_| E_UNEXPECTED.into())
            })),
        )?;
        wait_with_pump(rx).map_err(|_| windows_core::Error::from(E_UNEXPECTED))?
    }
}

pub fn serve(
    controller: &ICoreWebView2Controller,
    env: &ICoreWebView2Environment,
    root: PathBuf,
    page: &str,
) -> windows_core::Result<()> {
    let env = env.clone();
    unsafe {
        let webview = controller.CoreWebView2()?;
        webview.cast::<ICoreWebView2_22>()?.AddWebResourceRequestedFilterWithRequestSourceKinds(
            &HSTRING::from("app://*"),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
            COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL,
        )?;
        let mut token = 0;
        webview.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Request()?.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                let Some(rest) = uri.strip_prefix("app://hichat/") else { return Ok(()) };
                let path = rest.split(['?', '#']).next().unwrap_or("");
                let path = if path.is_empty() { "index.html" } else { path };
                let (status, body) = match std::fs::read(root.join(path)) {
                    Ok(body) if !path.contains("..") => (200, body),
                    _ => (404, Vec::new()),
                };
                let kind = match path.rsplit('.').next() {
                    Some("html") => "text/html; charset=utf-8",
                    Some("js" | "mjs") => "text/javascript",
                    Some("wasm") => "application/wasm",
                    Some("css") => "text/css",
                    _ => "application/octet-stream",
                };
                let response = env.CreateWebResourceResponse(
                    SHCreateMemStream(Some(&body)).as_ref(),
                    status,
                    &HSTRING::from(if status == 200 { "OK" } else { "Not Found" }),
                    &HSTRING::from(format!("Content-Type: {kind}")),
                )?;
                args.SetResponse(&response)
            })),
            &mut token,
        )?;
        // Microphone and camera prompts: the shell answers for its own origin.
        webview.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let own = take_pwstr(uri).starts_with("app://hichat");
                args.SetState(if own {
                    COREWEBVIEW2_PERMISSION_STATE_ALLOW
                } else {
                    COREWEBVIEW2_PERMISSION_STATE_DENY
                })
            })),
            &mut token,
        )?;
        webview.Navigate(&HSTRING::from(format!("app://hichat/{page}")))
    }
}
