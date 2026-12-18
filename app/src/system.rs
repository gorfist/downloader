//! OS integration: notifications, sleep prevention, quitting, and the
//! queue-finished actions (Q-4, Q-5).

use crate::AppState;
use engine::shared::{EngineEvent, OnComplete};
use std::{sync::atomic::Ordering, time::Duration};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_notification::NotificationExt;

pub fn notify(app: &AppHandle, title: &str, body: &str) {
    if let Err(e) = app.notification().builder().title(title).body(body).show() {
        tracing::debug!("notification failed: {e}");
    }
}

/// React to engine events that need the OS (notifications, queue actions).
pub fn on_engine_event(app: &AppHandle, ev: &EngineEvent) {
    let state = app.state::<AppState>();
    let settings = state.engine.settings();
    match ev {
        EngineEvent::Completed { name, .. } if settings.notify_complete => {
            notify(app, "Download complete", name);
        }
        EngineEvent::Failed { name, error, .. } if settings.notify_failed => {
            let title = if name.is_empty() {
                "Download failed".to_string()
            } else {
                format!("Download failed: {name}")
            };
            notify(app, &title, &error.message);
        }
        EngineEvent::QueueFinished { name, action, .. } => match action {
            OnComplete::Nothing => {}
            OnComplete::Notify => notify(app, "Queue finished", name),
            OnComplete::Quit => {
                notify(app, "Queue finished", &format!("{name}: quitting Downloader"));
                request_quit(app, false);
            }
            // Sleep and shut down get a cancellable 60-second countdown in the UI.
            OnComplete::Sleep | OnComplete::Shutdown => {
                show_main(app);
                let _ = app.emit("power-countdown", (name.clone(), *action));
            }
        },
        _ => {}
    }
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Keep the computer awake while anything downloads (Q-5).
pub fn start_sleep_guard(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut guard: Option<keepawake::KeepAwake> = None;
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let state = app.state::<AppState>();
            let want = state.engine.settings().prevent_sleep && state.engine.active_count() > 0;
            match (want, guard.is_some()) {
                (true, false) => {
                    match keepawake::Builder::default()
                        .idle(true)
                        .reason("Downloading files")
                        .app_name("Downloader")
                        .app_reverse_domain("dev.downloader.desktop")
                        .create()
                    {
                        Ok(g) => guard = Some(g),
                        Err(e) => tracing::warn!("can't prevent sleep: {e}"),
                    }
                }
                (false, true) => guard = None,
                _ => {}
            }
        }
    });
}

/// Quit, asking first when downloads are running. Pauses them cleanly.
pub fn request_quit(app: &AppHandle, ask: bool) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<AppState>();
        let running = state.engine.active_count();
        if ask && running > 0 {
            let (tx, rx) = tokio::sync::oneshot::channel();
            app.dialog()
                .message(format!(
                    "{running} download{} still running. Quit and pause {}? They resume from where they stopped.",
                    if running == 1 { " is" } else { "s are" },
                    if running == 1 { "it" } else { "them" }
                ))
                .title("Quit Downloader?")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Quit".into(),
                    "Cancel".into(),
                ))
                .show(move |ok| {
                    let _ = tx.send(ok);
                });
            if !rx.await.unwrap_or(false) {
                return;
            }
        }
        state.quitting.store(true, Ordering::SeqCst);
        state.engine.shutdown().await;
        app.exit(0);
    });
}

pub fn power_action(app: &AppHandle, action: OnComplete) -> Result<(), String> {
    let run = |program: &str, args: &[&str]| -> Result<(), String> {
        std::process::Command::new(program)
            .args(args)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("{program}: {e}"))
    };
    match action {
        OnComplete::Sleep => {
            #[cfg(target_os = "macos")]
            return run("pmset", &["sleepnow"]);
            #[cfg(windows)]
            return run("rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]);
            #[allow(unreachable_code)]
            run("systemctl", &["suspend"])
        }
        OnComplete::Shutdown => {
            let app2 = app.clone();
            tauri::async_runtime::spawn(async move {
                let state = app2.state::<AppState>();
                state.engine.shutdown().await;
                #[cfg(target_os = "macos")]
                let r = run("osascript", &["-e", "tell application \"System Events\" to shut down"]);
                #[cfg(windows)]
                let r = run("shutdown", &["/s", "/t", "0"]);
                #[cfg(not(any(target_os = "macos", windows)))]
                let r = run("systemctl", &["poweroff"]);
                if let Err(e) = r {
                    tracing::error!("shutdown failed: {e}");
                }
                state.quitting.store(true, Ordering::SeqCst);
                app2.exit(0);
            });
            Ok(())
        }
        OnComplete::Quit => {
            request_quit(app, false);
            Ok(())
        }
        OnComplete::Notify | OnComplete::Nothing => Ok(()),
    }
}
