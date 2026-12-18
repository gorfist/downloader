//! Automatic updates (tauri-plugin-updater). Releases and `latest.json` live
//! in the public gorfist/downloader-releases repo (see release.yml); updates
//! are signed with the updater key whose public half is in tauri.conf.json.
//!
//! The UI calls the commands in commands.rs; plugins are called from Rust
//! only (capabilities/default.json grants the webview no plugin permissions).

use crate::{AppState, system};
use serde::Serialize;
use std::{
    sync::{Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_updater::{Update, UpdaterExt};

#[derive(Debug, Clone, Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
}

impl From<&Update> for UpdateInfo {
    fn from(u: &Update) -> Self {
        Self {
            version: u.version.clone(),
            current_version: u.current_version.clone(),
            notes: u.body.clone().filter(|b| !b.trim().is_empty()),
        }
    }
}

/// The update the last check found, so installing doesn't check again.
#[derive(Default)]
pub struct Pending(Mutex<Option<Update>>);

impl Pending {
    pub fn info(&self) -> Option<UpdateInfo> {
        self.0.lock().unwrap().as_ref().map(UpdateInfo::from)
    }
}

fn updater(app: &AppHandle) -> Result<tauri_plugin_updater::Updater, String> {
    #[allow(unused_mut)]
    let mut builder = app.updater_builder();
    // Debug builds only: point the check at another latest.json (https).
    #[cfg(debug_assertions)]
    if let Ok(url) = std::env::var("DOWNLOADER_UPDATE_URL") {
        let url = url
            .parse()
            .map_err(|e| format!("DOWNLOADER_UPDATE_URL: {e}"))?;
        builder = builder.endpoints(vec![url]).map_err(|e| e.to_string())?;
    }
    builder.build().map_err(|e| e.to_string())
}

/// Ask the update server whether a newer version exists.
pub async fn check(app: &AppHandle) -> Result<Option<UpdateInfo>, String> {
    let update = updater(app)?.check().await.map_err(|e| {
        tracing::warn!("update check failed: {e}");
        format!("Couldn't check for updates: {e}")
    })?;
    let info = update.as_ref().map(UpdateInfo::from);
    match &info {
        Some(i) => tracing::info!(version = %i.version, "update available"),
        None => tracing::info!("no update available"),
    }
    *app.state::<Pending>().0.lock().unwrap() = update;
    Ok(info)
}

/// Check once shortly after launch, when the setting is on.
pub fn check_on_launch(app: AppHandle) {
    if !app
        .state::<AppState>()
        .engine
        .settings()
        .check_updates_on_launch
    {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if let Ok(Some(info)) = check(&app).await {
            let _ = app.emit("update-available", &info);
            let visible = app
                .get_webview_window("main")
                .and_then(|w| w.is_visible().ok())
                .unwrap_or(false);
            if !visible {
                system::notify(
                    &app,
                    "Update available",
                    &format!(
                        "Downloader {} is ready to install from Settings → Advanced.",
                        info.version
                    ),
                );
            }
        }
    });
}

async fn confirm(app: &AppHandle, running: usize, version: &str) -> bool {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(format!(
            "{running} download{} still running. Pause {} and restart to install Downloader {version}? They resume from where they stopped.",
            if running == 1 { " is" } else { "s are" },
            if running == 1 { "it" } else { "them" }
        ))
        .title("Install update?")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Install and restart".into(),
            "Cancel".into(),
        ))
        .show(move |ok| {
            let _ = tx.send(ok);
        });
    rx.await.unwrap_or(false)
}

/// Download the update, pause downloads the way quitting does, install and
/// restart. Returns `Ok(false)` when the user cancels, `Ok(true)` once the
/// restart is under way.
pub async fn install(app: &AppHandle) -> Result<bool, String> {
    let pending = app.state::<Pending>().0.lock().unwrap().clone();
    let update = match pending {
        Some(u) => u,
        None => match check(app).await? {
            Some(_) => app
                .state::<Pending>()
                .0
                .lock()
                .unwrap()
                .clone()
                .ok_or("No update found.")?,
            None => return Err("Downloader is up to date.".into()),
        },
    };

    let state = app.state::<AppState>();
    let running = state.engine.active_count();
    if running > 0 && !confirm(app, running, &update.version).await {
        return Ok(false);
    }

    // Downloads keep running while the update downloads.
    tracing::info!(version = %update.version, "downloading update");
    let mut done = 0u64;
    let mut last = Instant::now();
    let bytes = update
        .download(
            |chunk, total| {
                done += chunk as u64;
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let _ = app.emit("update-progress", (done, total));
                }
            },
            || {},
        )
        .await
        .map_err(|e| {
            tracing::warn!("update download failed: {e}");
            format!("Couldn't download the update: {e}")
        })?;

    // Pause every download cleanly, exactly as quitting does (they keep their
    // state, so the next launch recovers them), then swap the app.
    tracing::info!("installing update");
    let _ = app.emit("update-installing", ());
    state.quitting.store(true, Ordering::SeqCst);
    state.engine.shutdown().await;
    // Windows: runs the installer and exits; the installer restarts the app.
    if let Err(e) = update.install(bytes) {
        // The engine is already stopped: restart into the current version.
        tracing::error!("update install failed: {e}");
        system::notify(
            app,
            "Update failed",
            &format!("Downloader {} wasn't installed: {e}", update.version),
        );
    }
    // `quitting` is set, so the exit handler in main.rs lets this through.
    app.request_restart();
    Ok(true)
}
