// No console window on Windows in release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod commands;
mod keychain;
mod system;
mod tray;
mod updater;

use engine::{Engine, EngineConfig};
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};
use tokio::sync::broadcast::error::RecvError;

pub struct AppState {
    pub engine: Engine,
    /// Set once the user confirmed quitting; lets the exit go through.
    pub quitting: AtomicBool,
}

fn init_logging(dir: &std::path::Path) {
    static GUARD: OnceLock<tracing_appender::non_blocking::WorkerGuard> = OnceLock::new();
    let _ = std::fs::create_dir_all(dir);
    let appender = tracing_appender::rolling::Builder::new()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .max_log_files(5)
        .filename_prefix("downloader")
        .filename_suffix("log")
        .build(dir);
    let Ok(appender) = appender else { return };
    let (writer, guard) = tracing_appender::non_blocking(appender);
    let _ = GUARD.set(guard);
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "info,hyper=warn,reqwest=warn".into());
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init();
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            system::show_main(app);
        }))
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::Pending::default())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--background"]),
        ))
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            init_logging(&data_dir.join("logs"));
            tracing::info!(version = %app.package_info().version, "starting");
            if cfg!(debug_assertions) {
                eprintln!("logs: {}", data_dir.join("logs").display());
            }

            let mut cfg = EngineConfig::new(&data_dir);
            cfg.secrets = Arc::new(keychain::Keychain::new(app.config().identifier.clone()));
            cfg.default_download_dir = app.path().download_dir().ok();
            let engine = tauri::async_runtime::block_on(Engine::open(cfg))?;
            app.manage(AppState {
                engine: engine.clone(),
                quitting: AtomicBool::new(false),
            });

            tray::create(app.handle())?;
            system::start_sleep_guard(app.handle().clone());
            clipboard::start(app.handle().clone());
            updater::check_on_launch(app.handle().clone());

            // Launched at login: stay in the tray.
            if std::env::args().any(|a| a == "--background") {
                if let Some(w) = app.get_webview_window("main") {
                    let _ = w.hide();
                }
            }

            // Debug builds only: DOWNLOADER_SELFTEST_URL makes the UI add one
            // download through the normal IPC path, to check the whole loop.
            #[cfg(debug_assertions)]
            if let Ok(url) = std::env::var("DOWNLOADER_SELFTEST_URL") {
                let dir = std::env::var("DOWNLOADER_SELFTEST_DIR").unwrap_or_default();
                let handle = app.handle().clone();
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let _ = handle.emit("selftest-add", (url, dir));
                });
            }

            // Engine events -> UI, notifications, queue actions.
            let handle = app.handle().clone();
            let mut rx = engine.subscribe();
            tauri::async_runtime::spawn(async move {
                loop {
                    match rx.recv().await {
                        Ok(ev) => {
                            system::on_engine_event(&handle, &ev);
                            if matches!(ev, engine::shared::EngineEvent::SettingsChanged) {
                                tray::refresh_menu(&handle);
                            }
                            let _ = handle.emit("engine-event", &ev);
                        }
                        Err(RecvError::Lagged(_)) => {
                            let _ = handle.emit("resync", ());
                        }
                        Err(RecvError::Closed) => break,
                    }
                }
            });

            // Progress -> UI, five times a second, batched (§5.5).
            let handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(200));
                let mut was_empty = true;
                loop {
                    tick.tick().await;
                    let progress = engine.progress();
                    if progress.is_empty() && was_empty {
                        continue;
                    }
                    was_empty = progress.is_empty();
                    let total: u64 = progress.iter().map(|p| p.speed).sum();
                    let show = engine.settings().show_speed_in_menu_bar && !progress.is_empty();
                    tray::set_speed_title(&handle, show.then_some(total));
                    let _ = handle.emit("progress", &progress);
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let state = app.state::<AppState>();
                if state.quitting.load(Ordering::SeqCst) {
                    return;
                }
                api.prevent_close();
                if state.engine.settings().close_to_tray {
                    let _ = window.hide();
                } else {
                    system::request_quit(app, true);
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::ui_log,
            commands::list_downloads,
            commands::probe,
            commands::add_download,
            commands::find_by_url,
            commands::start,
            commands::pause,
            commands::pause_all,
            commands::resume_all,
            commands::remove,
            commands::restart,
            commands::refresh_address,
            commands::set_speed_limit,
            commands::set_global_limit,
            commands::get_settings,
            commands::save_settings,
            commands::set_proxy_password,
            commands::save_site_login,
            commands::forget_site_login,
            commands::import_cookies,
            commands::forget_cookies,
            commands::list_queues,
            commands::create_queue,
            commands::update_queue,
            commands::delete_queue,
            commands::start_queue,
            commands::stop_queue,
            commands::move_to_queue,
            commands::reorder_queue,
            commands::open_file,
            commands::show_in_folder,
            commands::open_folder,
            commands::pick_folder,
            commands::pick_text_file,
            commands::app_info,
            commands::clipboard_urls,
            commands::copy_text,
            commands::power_action,
            commands::quit_app,
            commands::clipboard_prompt_answer,
            commands::clipboard_prompt_url,
            commands::media_extract,
            commands::media_tools,
            commands::media_install_ytdlp,
            commands::check_update,
            commands::pending_update,
            commands::install_update,
        ])
        .build(tauri::generate_context!())
        .expect("failed to build the app");

    app.run(|app, event| match event {
        RunEvent::ExitRequested { api, .. } => {
            let state = app.state::<AppState>();
            if !state.quitting.load(Ordering::SeqCst) {
                // Cmd+Q or the OS asking us to quit: go through the
                // confirm-and-pause path so downloads stop cleanly.
                api.prevent_exit();
                system::request_quit(app, true);
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => system::show_main(app),
        _ => {}
    });
}
