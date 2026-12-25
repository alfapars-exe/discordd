//! HiChat's desktop shell for Windows.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod asset_path;
mod assets;
mod bounds;
mod commands;
mod cookies;
mod cs2_join;
mod cs2_recipe;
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
mod navigation;
mod processes;
mod relay;
mod settings;
mod shutdown;
mod tray;
mod upstream;
mod validate;
mod webview;
mod win;
mod window;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tauri::ipc::Channel;
use tauri::{AppHandle, Manager, RunEvent};

use cookies::Jar;
use cs2_join::Cs2Join;
use games::Games;
use hotkeys::Hotkeys;
use identity::Identity;
use leases::Leases;
use relay::Relay;
use settings::Settings;
use shutdown::{Shutdown, Stop};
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
    pub hotkeys: Hotkeys,
    pub games: Games,
    pub cs2: Cs2Join,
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

    /// Not the bare identifier: that is the name the Electron app uses.
    pub fn run_name(&self) -> String {
        format!("{}.shell", self.identity.id)
    }
}

/// Tells the person why the app cannot run, and ends it.
pub fn fatal(identity: &Identity, message: &str) -> ! {
    eprintln!("[fatal] {message}");
    if !identity.hooked(&format!("fatal {message}")) {
        win::error_box(window::TITLE, message);
    }
    std::process::exit(1)
}

/// The only way out: tray, window and relaunch all come here.
pub fn quit(app: &AppHandle) {
    let shell = app.state::<Shell>();
    if !shell.shutdown.begin() {
        return;
    }
    let window = app.get_webview_window(MAIN);
    if let Some(window) = &window {
        window::report(window.hide());
    }
    shell.relay.leases.dispose();
    shell.hotkeys.dispose();
    shell.games.dispose();
    shell.cs2.retire();
    let (jar, shutdown, app) = (
        Arc::clone(&shell.relay.jar),
        Arc::clone(&shell.shutdown),
        app.clone(),
    );
    tauri::async_runtime::spawn(async move {
        let owners: Vec<(&'static str, Stop)> = vec![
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
    relay::install_tls_provider();
    let jar = Arc::new(Jar::open(identity.cookies.clone()));
    let relay = match Relay::new(jar, Leases::default(), upstream::ALLOW_LOOPBACK) {
        Ok(mut relay) => {
            relay.only_loopback = identity.hooks.is_some();
            relay
        }
        Err(error) => fatal(&identity, &format!("Network access failed: {error}")),
    };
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
        cs2,
        settings: Mutex::new(Settings::load(identity.settings.clone())),
        relay,
        shutdown: Arc::default(),
        window: window::WindowState::default(),
        hotkeys: Hotkeys::new(|bindings| key_listener::create(bindings, identity.hooks.clone())),
        games: Games::new(identity.games.clone(), games::ThisMachine),
        maximized: Mutex::default(),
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
        ])
        .setup(move |app| {
            let app = app.handle().clone();
            if let Err(message) = setup(&app) {
                fatal(&app.state::<Shell>().identity, &message);
            }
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
        RunEvent::Exit => webview::forget_requests(),
        _ => {}
    });
}
