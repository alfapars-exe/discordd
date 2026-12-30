//! HiChat's desktop shell for Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asset_path;
mod assets;
mod bounds;
mod bundle;
mod clock;
mod commands;
mod cookies;
mod crash;
mod credentials;
mod cs2_join;
mod cs2_recipe;
mod diagnostics;
mod dialog;
mod dpapi;
mod files;
mod foreground;
mod game_commands;
mod games;
mod hotkey_commands;
mod hotkeys;
mod identity;
mod key_listener;
mod leases;
mod media;
mod navigation;
mod old_data;
mod overlay;
mod processes;
mod relay;
mod settings;
mod shutdown;
mod sysinfo;
mod toast;
mod trace;
mod tray;
mod update;
mod update_commands;
mod upstream;
mod validate;
mod webview;
mod win;
mod window;

use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, RunEvent};

use cookies::Jar;
use cs2_join::Cs2Join;
use games::Games;
use hotkeys::Hotkeys;
use identity::Identity;
use leases::Leases;
use media::Media;
use overlay::Overlay;
use relay::Relay;
use settings::Settings;
use shutdown::{Shutdown, Stop};
use update_commands::Updates;
use window::MAIN;

/// Argument of a restarted process: the one it replaces.
pub const RELAUNCH_FROM: &str = "--relaunch-from=";
const RELAUNCH_WAIT: Duration = Duration::from_secs(15);

/// Everything the handlers share.
pub struct Shell {
    pub identity: Identity,
    pub relay: Relay,
    pub shutdown: Arc<Shutdown>,
    pub window: window::WindowState,
    pub recoveries: crash::Recoveries,
    /// Where WebView2 puts crash dumps, once it runs.
    pub dumps: OnceLock<PathBuf>,
    pub trace: trace::Tracer,
    pub hotkeys: Hotkeys,
    pub games: Games,
    pub cs2: Cs2Join,
    pub overlay: Overlay,
    pub old_data: old_data::OldData,
    pub media: Media,
    pub updates: Updates,
    settings: Mutex<Settings>,
    maximized: Mutex<Option<Channel<bool>>>,
}

impl Shell {
    pub fn settings(&self) -> MutexGuard<'_, Settings> {
        self.settings.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn subscribe(&self, channel: Channel<bool>) {
        *self
            .maximized
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(channel);
    }

    /// The page is gone, or a new document takes its place.
    pub fn retire_page(&self) {
        self.relay.leases.retire(MAIN);
        self.hotkeys.retire();
        self.cs2.retire();
        self.overlay.main_gone();
        self.media.retire();
    }

    pub fn send_maximized(&self, now: bool) {
        let channel = self
            .maximized
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if let Some(channel) = channel.as_ref() {
            window::report(channel.send(now));
        }
    }

    pub fn run_name(&self) -> String {
        self.identity.run_name()
    }
}

/// Tells the person why the app cannot run, and ends it.
pub fn fatal(identity: &Identity, message: &str) -> ! {
    eprintln!("[fatal] {message}");
    diagnostics::write(
        "error",
        "lifecycle",
        "fatal",
        &json!({ "message": message }),
    );
    diagnostics::flush();
    if !identity.hooked(&format!("fatal {message}")) {
        win::error_box(window::TITLE, message);
    }
    std::process::exit(1)
}

/// The new process waits for this one, so this one ends only if it started.
pub fn restart(app: &AppHandle, args: &[String]) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .arg(format!("{RELAUNCH_FROM}{}", std::process::id()))
        .args(args)
        .spawn()
        .map_err(|e| e.to_string())?;
    app.state::<Shell>().updates.skip();
    quit(app);
    Ok(())
}

/// The only way out: tray, window and relaunch all come here.
pub fn quit(app: &AppHandle) {
    let shell = app.state::<Shell>();
    if !shell.shutdown.begin() {
        return;
    }
    diagnostics::write("info", "lifecycle", "session_end", &Value::Null);
    let window = app.get_webview_window(MAIN);
    if let Some(window) = &window {
        window::report(window.hide());
    }
    shell.relay.leases.dispose();
    shell.hotkeys.dispose();
    shell.games.dispose();
    shell.cs2.retire();
    shell.overlay.dispose();
    let (jar, shutdown, app) = (
        Arc::clone(&shell.relay.jar),
        Arc::clone(&shell.shutdown),
        app.clone(),
    );
    tauri::async_runtime::spawn(async move {
        let media = app.clone();
        let owners: Vec<(&'static str, Stop)> = vec![
            (
                "capture",
                Box::pin(async move { media.state::<Shell>().media.shut_down().await }),
            ),
            (
                "cookies",
                Box::pin(async move {
                    let flushed = tokio::task::spawn_blocking(move || jar.flush()).await;
                    flushed.map_err(|e| e.to_string())?
                }),
            ),
            (
                "window",
                Box::pin(async move {
                    window.map_or(Ok(()), |w| w.destroy().map_err(|e| e.to_string()))
                }),
            ),
        ];
        shutdown
            .clean_up(owners, |name, reason| {
                eprintln!("[shutdown] {name} {reason}")
            })
            .await;
        update_commands::finish(&app).await;
        app.state::<Shell>().shutdown.finish();
        app.exit(0);
    });
}

fn setup(app: &AppHandle) -> Result<(), String> {
    let shell = app.state::<Shell>();
    if !shell.identity.dist.join("index.html").is_file() {
        return Err(format!(
            "The client files are missing from {}.",
            shell.identity.dist.display()
        ));
    }
    let gpu = shell.settings().flag("hardwareAcceleration");
    let (env, probe) = webview::start(&webview::Options {
        profile: &shell.identity.profile,
        gpu,
        more_args: &shell.identity.browser_args,
    })
    .map_err(|e| {
        format!(
            "Microsoft Edge WebView2 could not be started: {e}\n\n\
             If HiChat was just closed, wait a moment and start it again."
        )
    })?;
    match webview::dumps_folder(&env) {
        Ok(folder) => drop(shell.dumps.set(folder)),
        Err(error) => eprintln!("[crash] no folder for dumps: {error}"),
    }
    shell.overlay.connect(app, env.clone());
    window::create(app, env).map_err(|e| format!("The window could not be opened: {e}"))?;
    drop(probe);
    tray::create(app).map_err(|e| format!("The tray icon could not be made: {e}"))
}

fn main() {
    let mut context = tauri::generate_context!();
    let identity = match Identity::new(&context.config().identifier) {
        Ok(identity) => identity,
        Err(error) => {
            win::error_box(window::TITLE, &error);
            std::process::exit(1)
        }
    };
    // Tauri derives folders from it too.
    context.config_mut().identifier.clone_from(&identity.id);
    if let Err(error) = win::set_app_id(&identity.id) {
        eprintln!("[identity] {error}");
    }
    if let Err(error) = win::init_com() {
        fatal(&identity, &format!("HiChat could not be started: {error}"));
    }
    let replaced = std::env::args().find_map(|a| a.strip_prefix(RELAUNCH_FROM)?.parse().ok());
    if let Some(pid) = replaced {
        win::wait_for_exit(pid, RELAUNCH_WAIT);
    }
    let wake = match win::single_instance(&identity.id) {
        Ok(Some(wake)) => wake,
        Ok(None) => return,
        Err(error) => fatal(&identity, &format!("HiChat could not be started: {error}")),
    };
    crash::watch_panics(identity.last_crash.clone());
    let version = context.package_info().version.to_string();
    diagnostics::start(&identity.logs, &sysinfo::session(&version));
    relay::install_tls_provider();
    let old_data = old_data::OldData::begin(&identity);
    let jar = Arc::new(Jar::open(identity.cookies.clone()));
    let relay = match Relay::new(jar, Leases::default(), upstream::ALLOW_LOOPBACK) {
        Ok(mut relay) => {
            relay.only_loopback = identity.hooks.is_some();
            relay
        }
        Err(error) => fatal(&identity, &format!("Network access failed: {error}")),
    };
    let settings = Settings::load(identity.settings.clone());
    diagnostics::set_verbose(settings.flag("diagnosticVerbose"));
    let hooks = identity.hooks.clone();
    let cs2 = Cs2Join::new(
        relay.client.clone(),
        upstream::ALLOW_LOOPBACK,
        identity.hooks.is_some(),
        Box::new(move |uri| {
            if let Some(hooks) = &hooks {
                identity::note(hooks, &format!("open-external {uri}"));
                return Box::pin(async { Ok(()) });
            }
            let opened = win::open_program_url(uri);
            Box::pin(async { opened.await.map_err(|e| e.to_string()) })
        }),
    );
    let shell = Shell {
        old_data,
        cs2,
        settings: Mutex::new(settings),
        recoveries: crash::Recoveries::from_args(std::env::args()),
        dumps: OnceLock::new(),
        trace: trace::Tracer::default(),
        relay,
        shutdown: Arc::default(),
        window: window::WindowState::default(),
        hotkeys: Hotkeys::new(|bindings| key_listener::create(bindings, identity.hooks.clone())),
        games: Games::new(identity.games.clone(), games::ThisMachine),
        maximized: Mutex::default(),
        overlay: Overlay::new(&identity),
        media: Media::new(&identity),
        updates: Updates::new(&identity),
        identity,
    };
    let app = tauri::Builder::default()
        .manage(shell)
        .invoke_handler(tauri::generate_handler![
            commands::get_version,
            commands::relaunch,
            commands::minimize_window,
            commands::maximize_window,
            commands::close_window,
            commands::subscribe_maximized,
            commands::get_app_settings,
            commands::set_app_setting,
            commands::write_clipboard,
            commands::set_badge_count,
            commands::flash_frame,
            commands::get_display_info,
            commands::reserve_api_request,
            commands::cancel_api_request,
            credentials::save_credentials,
            credentials::load_credentials,
            credentials::login_with_saved_credentials,
            credentials::clear_credentials,
            bundle::append_diagnostic,
            bundle::build_diagnostic_upload,
            bundle::export_diagnostics,
            bundle::open_logs_dir,
            bundle::get_diagnostic_verbose,
            bundle::set_diagnostic_verbose,
            crash::consume_last_crash,
            trace::capture_performance_trace,
            trace::cancel_performance_trace,
            hotkey_commands::subscribe_hotkeys,
            hotkey_commands::acquire_ptt_lease,
            hotkey_commands::release_ptt_lease,
            hotkey_commands::register_ptt_shortcut,
            hotkey_commands::unregister_ptt_shortcut,
            hotkey_commands::register_mute_hotkey_shortcut,
            hotkey_commands::unregister_mute_hotkey_shortcut,
            game_commands::get_registered_games,
            game_commands::get_registered_game_activity,
            game_commands::set_registered_games_background_detection,
            game_commands::add_registered_game,
            game_commands::remove_registered_game,
            game_commands::set_registered_game_name,
            game_commands::set_registered_game_join_adapter,
            game_commands::set_registered_game_sharing,
            game_commands::set_registered_game_overlay,
            game_commands::sync_game_join_context,
            game_commands::launch_cs2_game_join,
            overlay::commands::subscribe_overlay,
            overlay::commands::send_overlay_media,
            overlay::commands::voice_overlay_snapshot,
            overlay::commands::clear_overlay_game_notices,
            overlay::commands::set_overlay_shortcut,
            overlay::commands::reset_overlay_layout,
            overlay::commands::open_overlay_media_lease,
            overlay::commands::get_overlay_media_availability,
            overlay::commands::confirm_overlay_open_inbox,
            overlay::commands::confirm_overlay_prepare_notification_reply,
            overlay::commands::confirm_overlay_open_chat,
            overlay::commands::resolve_overlay_chat_send,
            overlay::commands::overlay_voice_action,
            overlay::commands::overlay_open_inbox,
            overlay::commands::overlay_prepare_notification_reply,
            overlay::commands::overlay_open_chat,
            overlay::commands::overlay_open_chat_composer,
            overlay::commands::overlay_chat_send,
            overlay::commands::close_overlay_chat_composer,
            overlay::commands::send_overlay_media_viewport,
            overlay::commands::set_overlay_media_receiver_ready,
            media::commands::open_display_capture,
            media::commands::update_display_capture,
            media::commands::stop_display_capture,
            media::commands::refresh_screen_picker,
            media::commands::answer_screen_picker,
            media::commands::get_desktop_sources,
            media::commands::reserve_system_capture,
            media::commands::start_system_capture,
            media::commands::wait_system_capture,
            media::commands::stop_system_capture,
            media::commands::get_system_capture_status,
            media::commands::start_system_capture_diagnostic,
            media::commands::stop_system_capture_diagnostic,
            update_commands::was_update_checked,
            update_commands::subscribe_updates,
            update_commands::check_update,
            update_commands::download_update,
            update_commands::install_update,
        ])
        .setup(move |app| {
            let app = app.handle().clone();
            if let Err(message) = setup(&app) {
                fatal(&app.state::<Shell>().identity, &message);
            }
            update_commands::start(&app);
            let games = app.state::<Shell>().games.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = games.initialize().await {
                    eprintln!("[games] {error}");
                }
            });
            std::thread::spawn(move || {
                while wake.wait() {
                    let target = app.clone();
                    let _ = app.run_on_main_thread(move || window::show(&target));
                }
            });
            // Test runs only.
            assert!(identity::debug_env("PANIC").is_none(), "asked to panic");
            Ok(())
        })
        .build(context);
    let app = match app {
        Ok(app) => app,
        Err(error) => {
            win::error_box(window::TITLE, &error.to_string());
            std::process::exit(1)
        }
    };
    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, .. } if !app.state::<Shell>().shutdown.finished() => {
            api.prevent_exit();
            quit(app);
        }
        RunEvent::Exit => {
            media::transport::forget();
            webview::forget_requests();
            overlay::forget();
            diagnostics::flush();
        }
        _ => {}
    });
}
