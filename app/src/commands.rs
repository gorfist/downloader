//! Commands the UI calls through `invoke`. All take snake_case arguments.

use crate::{AppState, system, tray};
use engine::shared::{
    AddRequest, Credentials, DownloadId, DownloadSummary, MediaInfo, OnComplete, ProbeResult,
    Queue, QueueId, RequestSpec, Settings,
};
use serde::Serialize;
use std::path::PathBuf;
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

type R<T> = Result<T, String>;

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Errors from the UI go to the app log (the webview console isn't visible).
#[tauri::command(rename_all = "snake_case")]
pub fn ui_log(level: String, message: String) {
    match level.as_str() {
        "error" => tracing::error!(target: "ui", "{message}"),
        "warn" => tracing::warn!(target: "ui", "{message}"),
        "info" => tracing::info!(target: "ui", "{message}"),
        _ => tracing::debug!(target: "ui", "{message}"),
    }
}

// Commands that touch the database are async: Tauri runs sync commands on the
// main thread, and with many downloads running the database can be busy.

#[tauri::command(rename_all = "snake_case")]
pub async fn list_downloads(state: State<'_, AppState>) -> R<Vec<DownloadSummary>> {
    state.engine.list().map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn probe(state: State<'_, AppState>, spec: RequestSpec) -> R<ProbeResult> {
    state.engine.probe(spec).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn add_download(state: State<'_, AppState>, request: AddRequest) -> R<DownloadId> {
    state.engine.add(request).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn find_by_url(state: State<'_, AppState>, url: String) -> R<Option<DownloadSummary>> {
    state.engine.find_by_url(&url).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn start(state: State<'_, AppState>, ids: Vec<DownloadId>) -> R<()> {
    state.engine.start_many(&ids).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pause(state: State<'_, AppState>, ids: Vec<DownloadId>) -> R<()> {
    state.engine.pause_many(&ids).await;
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pause_all(state: State<'_, AppState>) -> R<()> {
    state.engine.pause_all().await;
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub async fn resume_all(state: State<'_, AppState>) -> R<()> {
    state.engine.resume_all().map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn remove(state: State<'_, AppState>, ids: Vec<DownloadId>, delete_file: bool) -> R<()> {
    state.engine.remove_many(&ids, delete_file).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn restart(state: State<'_, AppState>, id: DownloadId) -> R<()> {
    state.engine.restart(id).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn refresh_address(state: State<'_, AppState>, id: DownloadId, url: String) -> R<()> {
    state.engine.refresh_address(id, &url).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn set_speed_limit(state: State<'_, AppState>, id: DownloadId, limit: Option<u64>) -> R<()> {
    state.engine.set_speed_limit(id, limit).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn set_global_limit(app: AppHandle, state: State<'_, AppState>, limit: Option<u64>) -> R<()> {
    state.engine.set_global_limit(limit).map_err(err)?;
    tray::refresh_menu(&app);
    Ok(())
}

// -- settings -------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
pub fn get_settings(state: State<'_, AppState>) -> R<Settings> {
    Ok(state.engine.settings())
}

#[tauri::command(rename_all = "snake_case")]
pub fn save_settings(app: AppHandle, state: State<'_, AppState>, settings: Settings) -> R<()> {
    let autostart = app.autolaunch();
    let currently = autostart.is_enabled().unwrap_or(false);
    if settings.launch_at_login != currently {
        let r = if settings.launch_at_login {
            autostart.enable()
        } else {
            autostart.disable()
        };
        if let Err(e) = r {
            tracing::warn!("launch at login: {e}");
        }
    }
    state.engine.update_settings(settings).map_err(err)?;
    tray::refresh_menu(&app);
    Ok(())
}

#[tauri::command(rename_all = "snake_case")]
pub fn set_proxy_password(state: State<'_, AppState>, password: Option<String>) -> R<()> {
    state
        .engine
        .set_proxy_password(password.as_deref().filter(|p| !p.is_empty()))
        .map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn save_site_login(
    state: State<'_, AppState>,
    pattern: String,
    username: String,
    password: String,
) -> R<()> {
    state
        .engine
        .save_site_login(&pattern, &Credentials { username, password })
        .map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn forget_site_login(state: State<'_, AppState>, pattern: String) -> R<()> {
    state.engine.forget_site_login(&pattern).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn import_cookies(state: State<'_, AppState>, pattern: String, text: String) -> R<usize> {
    state.engine.import_cookies(&pattern, &text).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn forget_cookies(state: State<'_, AppState>, pattern: String) -> R<()> {
    state.engine.forget_cookies(&pattern).map_err(err)
}

// -- queues ---------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
pub fn list_queues(state: State<'_, AppState>) -> R<Vec<Queue>> {
    state.engine.queues().map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn create_queue(state: State<'_, AppState>, name: String, max_concurrent: u32) -> R<QueueId> {
    state.engine.create_queue(&name, max_concurrent).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn update_queue(state: State<'_, AppState>, queue: Queue) -> R<()> {
    state.engine.update_queue(&queue).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn delete_queue(state: State<'_, AppState>, id: QueueId) -> R<()> {
    state.engine.delete_queue(id).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn start_queue(state: State<'_, AppState>, id: QueueId) -> R<()> {
    state.engine.start_queue(id).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn stop_queue(state: State<'_, AppState>, id: QueueId) -> R<()> {
    state.engine.stop_queue(id).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn move_to_queue(
    state: State<'_, AppState>,
    ids: Vec<DownloadId>,
    queue_id: Option<QueueId>,
) -> R<()> {
    state.engine.move_to_queue(&ids, queue_id).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn reorder_queue(state: State<'_, AppState>, ids: Vec<DownloadId>) -> R<()> {
    state.engine.reorder_queue(&ids).map_err(err)
}

// -- files and the system ----------------------------------------------------------

fn download_path(state: &AppState, id: DownloadId) -> R<PathBuf> {
    let d = state.engine.get(id).map_err(err)?;
    Ok(PathBuf::from(d.dest_dir).join(d.file_name))
}

#[tauri::command(rename_all = "snake_case")]
pub fn open_file(app: AppHandle, state: State<'_, AppState>, id: DownloadId) -> R<()> {
    let path = download_path(&state, id)?;
    app.opener()
        .open_path(path.to_string_lossy(), None::<&str>)
        .map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn show_in_folder(app: AppHandle, state: State<'_, AppState>, id: DownloadId) -> R<()> {
    let path = download_path(&state, id)?;
    let target = if path.exists() {
        path
    } else {
        let part = PathBuf::from(format!("{}.part", path.display()));
        if part.exists() {
            part
        } else {
            return app
                .opener()
                .open_path(
                    path.parent().unwrap_or(&path).to_string_lossy(),
                    None::<&str>,
                )
                .map_err(err);
        }
    };
    app.opener().reveal_item_in_dir(target).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub fn open_folder(app: AppHandle, path: String) -> R<()> {
    std::fs::create_dir_all(&path).ok();
    app.opener().open_path(path, None::<&str>).map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pick_folder(app: AppHandle) -> R<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog().file().pick_folder(move |p| {
        let _ = tx.send(p.map(|p| p.to_string()));
    });
    rx.await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn pick_text_file(app: AppHandle) -> R<Option<String>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .add_filter("Text", &["txt", "list"])
        .pick_file(move |p| {
            let _ = tx.send(p.and_then(|p| p.into_path().ok()));
        });
    match rx.await.map_err(err)? {
        Some(path) => std::fs::read_to_string(path).map(Some).map_err(err),
        None => Ok(None),
    }
}

#[derive(Serialize)]
pub struct AppInfo {
    pub version: String,
    pub data_dir: String,
    pub log_dir: String,
    pub default_download_dir: String,
    pub platform: String,
}

#[tauri::command(rename_all = "snake_case")]
pub fn app_info(app: AppHandle, state: State<'_, AppState>) -> R<AppInfo> {
    let data = state.engine.data_dir().to_path_buf();
    let default_download_dir = app
        .path()
        .download_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(AppInfo {
        version: app.package_info().version.to_string(),
        log_dir: data.join("logs").to_string_lossy().into_owned(),
        data_dir: data.to_string_lossy().into_owned(),
        default_download_dir,
        platform: std::env::consts::OS.into(),
    })
}

/// URLs on the clipboard (for the Add dialog and "Add URL from clipboard").
#[tauri::command(rename_all = "snake_case")]
pub fn clipboard_urls() -> R<Vec<String>> {
    Ok(crate::clipboard::read_text()
        .map(|t| crate::clipboard::extract_urls(&t))
        .unwrap_or_default())
}

#[tauri::command(rename_all = "snake_case")]
pub fn copy_text(text: String) -> R<()> {
    crate::clipboard::write_text(&text)
}

#[tauri::command(rename_all = "snake_case")]
pub fn power_action(app: AppHandle, action: OnComplete) -> R<()> {
    system::power_action(&app, action)
}

#[tauri::command(rename_all = "snake_case")]
pub fn quit_app(app: AppHandle) -> R<()> {
    system::request_quit(&app, true);
    Ok(())
}

/// Close the clipboard prompt window and, if accepted, act on the URL.
#[tauri::command(rename_all = "snake_case")]
pub fn clipboard_prompt_answer(app: AppHandle, url: String, action: String) -> R<()> {
    crate::clipboard::answer(&app, &url, &action)
}

#[tauri::command(rename_all = "snake_case")]
pub fn clipboard_prompt_url(app: AppHandle) -> R<Option<String>> {
    Ok(crate::clipboard::pending(&app))
}

// -- media ------------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
pub async fn media_extract(state: State<'_, AppState>, url: String) -> R<MediaInfo> {
    state.engine.media_extract(&url).await.map_err(err)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn media_tools(state: State<'_, AppState>) -> R<engine::MediaTools> {
    Ok(state.engine.media_tools().await)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn media_install_ytdlp(state: State<'_, AppState>) -> R<String> {
    state.engine.install_ytdlp().await.map_err(err)
}

// -- updates ----------------------------------------------------------------------

#[tauri::command(rename_all = "snake_case")]
pub async fn check_update(app: AppHandle) -> R<Option<crate::updater::UpdateInfo>> {
    crate::updater::check(&app).await
}

/// The update found by the last check (e.g. the one at launch), if any.
#[tauri::command(rename_all = "snake_case")]
pub fn pending_update(
    pending: State<'_, crate::updater::Pending>,
) -> R<Option<crate::updater::UpdateInfo>> {
    Ok(pending.info())
}

/// `false` when the user cancelled; on `true` the app is restarting.
#[tauri::command(rename_all = "snake_case")]
pub async fn install_update(app: AppHandle) -> R<bool> {
    crate::updater::install(&app).await
}
