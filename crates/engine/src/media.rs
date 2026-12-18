//! Media downloads through yt-dlp (§4.9).
//!
//! yt-dlp is used to *extract* stream URLs. Progressive HTTP streams then go
//! through our own segmented engine (acceleration, pause/resume, limits,
//! queues); separate video and audio streams are merged with ffmpeg.
//! Fragmented streams (HLS/DASH) are handed to yt-dlp, which gets the app's
//! proxy, speed limit and a share of the connection caps (MED-9).

use crate::{
    download::{self, check_free_space, prepare_segments, set_state, transfer_env},
    engine::{Inner, Live},
    error::{EngineError, TransferError, io_user_error, user_err},
    filename,
    http::{self, RequestCtx},
    store::DownloadRow,
    transfer::{self, TransferSpec},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use shared::{
    DownloadState, EngineEvent, ErrorCode, MediaFormat, MediaInfo, MediaSelection, PlaylistEntry,
    ProxyMode, UserError,
};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, atomic::Ordering},
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

/// Persisted in `downloads.media_json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct MediaState {
    pub selection: MediaSelection,
    /// Format ids and sizes of the parts last downloaded, to keep progress
    /// across runs only when the same streams come back.
    #[serde(default)]
    pub parts: Vec<(String, Option<u64>)>,
}

impl MediaState {
    pub fn new(selection: MediaSelection) -> Self {
        Self {
            selection,
            parts: Vec::new(),
        }
    }
}

/// Where the external media tools are, and their versions.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaTools {
    pub ytdlp: Option<String>,
    pub ytdlp_version: Option<String>,
    pub ffmpeg: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub js_runtime: Option<String>,
}

fn media_err(msg: impl Into<String>) -> UserError {
    user_err(ErrorCode::Media, msg)
}

// ---------------------------------------------------------------------------
// Finding the tools
// ---------------------------------------------------------------------------

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_string()
    }
}

/// Folders to search. GUI apps on macOS start with a minimal PATH, so the
/// usual Homebrew folders are added explicitly.
fn search_dirs(inner: &Inner) -> Vec<PathBuf> {
    let mut dirs = vec![inner.data_dir.join("bin")];
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    for extra in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"] {
        dirs.push(PathBuf::from(extra));
    }
    if let Some(home) = dirs::home_dir() {
        dirs.push(home.join(".deno/bin"));
        dirs.push(home.join(".local/bin"));
    }
    if cfg!(windows) {
        if let Some(local) = dirs::data_local_dir() {
            dirs.push(local.join("Microsoft").join("WinGet").join("Links"));
        }
    }
    dirs
}

fn find_tool(inner: &Inner, configured: Option<&str>, name: &str) -> Option<PathBuf> {
    if let Some(p) = configured.map(str::trim).filter(|p| !p.is_empty()) {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    search_dirs(inner)
        .into_iter()
        .map(|d| d.join(exe(name)))
        .find(|p| p.is_file())
}

fn tool_path_env(inner: &Inner) -> std::ffi::OsString {
    std::env::join_paths(search_dirs(inner)).unwrap_or_default()
}

fn command(inner: &Inner, program: &Path) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(program);
    cmd.env("PATH", tool_path_env(inner))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        // CREATE_NO_WINDOW: no console flashing up.
        cmd.creation_flags(0x0800_0000);
    }
    cmd
}

fn ytdlp(inner: &Inner) -> Result<PathBuf, UserError> {
    let s = inner.settings();
    find_tool(inner, s.ytdlp_path.as_deref(), "yt-dlp").ok_or_else(|| {
        media_err("yt-dlp isn't installed. Download it from Settings → Media, or install it with Homebrew (brew install yt-dlp).")
    })
}

fn ffmpeg(inner: &Inner) -> Option<PathBuf> {
    let s = inner.settings();
    find_tool(inner, s.ffmpeg_path.as_deref(), "ffmpeg")
}

async fn first_line(inner: &Inner, program: &Path, args: &[&str]) -> Option<String> {
    let out = tokio::time::timeout(
        Duration::from_secs(10),
        command(inner, program).args(args).output(),
    )
    .await
    .ok()?
    .ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .map(|l| l.trim().to_string())
}

// ---------------------------------------------------------------------------
// Running yt-dlp
// ---------------------------------------------------------------------------

/// Options every yt-dlp run gets: network rules and cookies (MED-5, MED-9).
fn common_args(inner: &Inner, page_url: &str) -> Vec<String> {
    let s = inner.settings();
    let mut a: Vec<String> = vec!["--no-warnings".into(), "--no-playlist".into()];
    match s.proxy.mode {
        ProxyMode::System => {}
        ProxyMode::None => {
            a.push("--proxy".into());
            a.push(String::new());
        }
        ProxyMode::Manual => {
            if let Some(url) = s.proxy.url() {
                let mut u = url::Url::parse(&url).ok();
                if let Some(u) = u.as_mut() {
                    if !s.proxy.username.is_empty() {
                        let _ = u.set_username(&s.proxy.username);
                        if let Some(pw) = inner.secrets.get(crate::secrets::PROXY_PASSWORD_KEY) {
                            let _ = u.set_password(Some(&pw));
                        }
                    }
                }
                a.push("--proxy".into());
                a.push(
                    u.map(|u| u.to_string().trim_end_matches('/').to_string())
                        .unwrap_or(url),
                );
            }
        }
    }
    if let Some(browser) = s.cookies_from_browser.as_deref().filter(|b| !b.is_empty()) {
        a.push("--cookies-from-browser".into());
        a.push(browser.into());
    } else if let Some(file) = cookie_file(inner, page_url) {
        a.push("--cookies".into());
        a.push(file.to_string_lossy().into_owned());
    }
    if let Some(ff) = ffmpeg(inner) {
        a.push("--ffmpeg-location".into());
        a.push(ff.to_string_lossy().into_owned());
    }
    a
}

/// Write a site's saved cookies as a cookies.txt for yt-dlp.
fn cookie_file(inner: &Inner, page_url: &str) -> Option<PathBuf> {
    let host = url::Url::parse(page_url).ok()?.host_str()?.to_string();
    let settings = inner.settings();
    let rule = settings.site_rule(&host).filter(|r| r.has_cookies)?;
    let cookies = crate::cookies::load(inner, &rule.host_pattern).ok()?;
    if cookies.is_empty() {
        return None;
    }
    let dir = inner.data_dir.join("tmp");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("cookies-{}.txt", fastrand::u64(..)));
    std::fs::write(&path, crate::cookies::to_netscape(&cookies)).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    Some(path)
}

fn cleanup_cookie_files(args: &[String]) {
    if let Some(i) = args.iter().position(|a| a == "--cookies") {
        if let Some(p) = args.get(i + 1) {
            let _ = std::fs::remove_file(p);
        }
    }
}

fn last_error(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .find(|l| l.contains("ERROR"))
        .or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()))
        .unwrap_or("yt-dlp failed")
        .trim();
    let line = line.strip_prefix("ERROR:").unwrap_or(line).trim();
    format!("{line}\nIf this keeps happening, update yt-dlp in Settings → Media.")
}

async fn ytdlp_json(
    inner: &Inner,
    page_url: &str,
    extra: &[String],
) -> Result<Value, UserError> {
    let bin = ytdlp(inner)?;
    let mut args = common_args(inner, page_url);
    args.push("-J".into());
    args.extend(extra.iter().cloned());
    args.push("--".into());
    args.push(page_url.into());
    let out = tokio::time::timeout(
        Duration::from_secs(120),
        command(inner, &bin)
            .args(&args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await;
    cleanup_cookie_files(&args);
    let out = out
        .map_err(|_| media_err("yt-dlp took too long to answer."))?
        .map_err(|e| media_err(format!("Couldn't run yt-dlp: {e}")))?;
    if !out.status.success() {
        return Err(media_err(last_error(&out.stderr)));
    }
    serde_json::from_slice(&out.stdout)
        .map_err(|e| media_err(format!("yt-dlp returned something unexpected: {e}")))
}

/// yt-dlp format selector for a preset or an explicit format id.
pub(crate) fn selector(format: &str) -> String {
    let h = |n: u32| format!("bv*[height<={n}]+ba/b[height<={n}]/bv*+ba/b");
    match format {
        "best" | "" => "bv*+ba/b".into(),
        "1080" => h(1080),
        "720" => h(720),
        "480" => h(480),
        "audio_m4a" => "ba[ext=m4a]/ba/b".into(),
        "audio_mp3" => "ba/b".into(),
        id => format!("{id}+ba/{id}"),
    }
}

fn str_of(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(|x| x.as_str())
        .map(String::from)
        .filter(|s| !s.is_empty())
}

fn u64_of(v: &Value, k: &str) -> Option<u64> {
    v.get(k).and_then(|x| x.as_f64()).map(|f| f as u64)
}

pub(crate) fn parse_info(page_url: &str, j: &Value) -> MediaInfo {
    let title = str_of(j, "title").unwrap_or_else(|| "media".into());
    if j.get("_type").and_then(|t| t.as_str()) == Some("playlist") {
        let entries = j
            .get("entries")
            .and_then(|e| e.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        let url = str_of(e, "url").or_else(|| str_of(e, "webpage_url"))?;
                        let url = if url.starts_with("http") {
                            url
                        } else {
                            str_of(e, "webpage_url")?
                        };
                        Some(PlaylistEntry {
                            title: str_of(e, "title").unwrap_or_else(|| url.clone()),
                            url,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        return MediaInfo {
            page_url: page_url.into(),
            title,
            thumbnail: None,
            duration_secs: None,
            uploader: str_of(j, "uploader").or_else(|| str_of(j, "channel")),
            formats: Vec::new(),
            playlist: Some(entries),
        };
    }
    let formats = j
        .get("formats")
        .and_then(|f| f.as_array())
        .map(|a| {
            a.iter()
                .filter(|f| str_of(f, "protocol").as_deref() != Some("mhtml"))
                .filter_map(|f| {
                    Some(MediaFormat {
                        format_id: str_of(f, "format_id")?,
                        ext: str_of(f, "ext").unwrap_or_default(),
                        note: str_of(f, "format_note")
                            .or_else(|| str_of(f, "resolution"))
                            .or_else(|| str_of(f, "format"))
                            .unwrap_or_default(),
                        height: u64_of(f, "height").map(|h| h as u32),
                        vcodec: str_of(f, "vcodec"),
                        acodec: str_of(f, "acodec"),
                        filesize: u64_of(f, "filesize").or_else(|| u64_of(f, "filesize_approx")),
                        protocol: str_of(f, "protocol").unwrap_or_default(),
                        tbr: f.get("tbr").and_then(|x| x.as_f64()),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    MediaInfo {
        page_url: page_url.into(),
        title,
        thumbnail: str_of(j, "thumbnail"),
        duration_secs: j.get("duration").and_then(|d| d.as_f64()),
        uploader: str_of(j, "uploader").or_else(|| str_of(j, "channel")),
        formats,
        playlist: None,
    }
}

/// One stream to download.
#[derive(Debug, Clone)]
pub(crate) struct Stream {
    pub format_id: String,
    pub url: String,
    pub protocol: String,
    pub ext: String,
    pub headers: Vec<(String, String)>,
    pub size: Option<u64>,
    pub chunk: Option<u64>,
    pub has_video: bool,
}

pub(crate) struct Plan {
    pub title: String,
    pub streams: Vec<Stream>,
}

impl Plan {
    pub fn engine_can_download(&self) -> bool {
        self.streams
            .iter()
            .all(|s| matches!(s.protocol.as_str(), "http" | "https"))
    }
}

fn stream_of(f: &Value) -> Option<Stream> {
    let headers = f
        .get("http_headers")
        .and_then(|h| h.as_object())
        .map(|m| {
            m.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
        .unwrap_or_default();
    let vcodec = str_of(f, "vcodec");
    Some(Stream {
        format_id: str_of(f, "format_id").unwrap_or_default(),
        url: str_of(f, "url")?,
        protocol: str_of(f, "protocol").unwrap_or_else(|| "https".into()),
        ext: str_of(f, "ext").unwrap_or_else(|| "mp4".into()),
        headers,
        size: u64_of(f, "filesize").or_else(|| u64_of(f, "filesize_approx")),
        chunk: f
            .get("downloader_options")
            .and_then(|d| d.get("http_chunk_size"))
            .and_then(|c| c.as_u64()),
        has_video: vcodec.as_deref().is_some_and(|c| c != "none"),
    })
}

pub(crate) fn plan_of(j: &Value) -> Result<Plan, UserError> {
    let title = str_of(j, "title").unwrap_or_else(|| "media".into());
    let streams: Vec<Stream> = match j.get("requested_formats").and_then(|r| r.as_array()) {
        Some(list) if !list.is_empty() => list.iter().filter_map(stream_of).collect(),
        _ => stream_of(j).into_iter().collect(),
    };
    if streams.is_empty() {
        return Err(media_err("yt-dlp found no downloadable stream for that choice."));
    }
    Ok(Plan { title, streams })
}

/// Output container for the chosen streams.
fn output_ext(plan: &Plan, format: &str) -> String {
    if format == "audio_mp3" {
        return "mp3".into();
    }
    if plan.streams.len() == 1 {
        return plan.streams[0].ext.clone();
    }
    let all_mp4 = plan
        .streams
        .iter()
        .all(|s| matches!(s.ext.as_str(), "mp4" | "m4a" | "mov"));
    if all_mp4 { "mp4".into() } else { "mkv".into() }
}

// ---------------------------------------------------------------------------
// Running a media download
// ---------------------------------------------------------------------------

fn media_state(row: &DownloadRow) -> Result<MediaState, TransferError> {
    row.media_json
        .as_deref()
        .and_then(|j| serde_json::from_str(j).ok())
        .ok_or_else(|| TransferError::Fatal(media_err("This media download lost its settings.")))
}

fn stream_part(dest: &Path, file_name: &str, i: usize) -> PathBuf {
    dest.join(format!("{file_name}.f{i}.part"))
}

async fn run_ffmpeg(inner: &Inner, args: &[String], cancel: &CancellationToken) -> Result<(), TransferError> {
    let ff = ffmpeg(inner).ok_or_else(|| {
        TransferError::Fatal(media_err(
            "ffmpeg is needed to merge video and audio but isn't installed. Install it (brew install ffmpeg) or set its path in Settings → Media.",
        ))
    })?;
    let child = command(inner, &ff)
        .args(["-y", "-hide_banner", "-loglevel", "error"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output();
    let out = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(TransferError::Cancelled),
        o = child => o.map_err(|e| TransferError::Fatal(media_err(format!("Couldn't run ffmpeg: {e}"))))?,
    };
    if !out.status.success() {
        return Err(TransferError::Fatal(media_err(format!(
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&out.stderr).lines().last().unwrap_or("")
        ))));
    }
    Ok(())
}

pub(crate) async fn run_media(
    inner: &Arc<Inner>,
    row: DownloadRow,
    cancel: &CancellationToken,
    live: &Arc<Live>,
) -> Result<(), TransferError> {
    let id = row.id;
    set_state(inner, live, id, DownloadState::Probing);
    let mut state = media_state(&row)?;
    let sel = state.selection.clone();

    let extract = || async {
        let args = vec!["-f".to_string(), selector(&sel.format)];
        tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(TransferError::Cancelled),
            r = ytdlp_json(inner, &sel.page_url, &args) => r.map_err(TransferError::Fatal),
        }
    };
    let mut plan = plan_of(&extract().await?).map_err(TransferError::Fatal)?;

    // Name and folder.
    let dest_dir = PathBuf::from(&row.dest_dir);
    std::fs::create_dir_all(&dest_dir).map_err(|e| TransferError::Fatal(io_user_error(&e)))?;
    let ext = output_ext(&plan, &sel.format);
    let same_parts = state.parts.len() == plan.streams.len()
        && state
            .parts
            .iter()
            .zip(&plan.streams)
            .all(|((f, s), st)| *f == st.format_id && (s.is_none() || *s == st.size));
    let file_name = if same_parts && !row.file_name.is_empty() && row.file_name.ends_with(&format!(".{ext}")) {
        row.file_name.clone()
    } else {
        let base = if row.name_locked && !row.file_name.is_empty() {
            filename::split_ext(&row.file_name).0.to_string()
        } else {
            plan.title.clone()
        };
        let name = filename::fit_path(&dest_dir, &filename::sanitize(&format!("{base}.{ext}")));
        let dir = row.dest_dir.clone();
        filename::unique_name(&name, |n| download::name_taken(inner, &dir, n, id))
    };
    if !same_parts {
        remove_part_files(&row);
        let _ = inner.store.clear_segments(id);
    }
    state.parts = plan
        .streams
        .iter()
        .map(|s| (s.format_id.clone(), s.size))
        .collect();
    let _ = inner
        .store
        .set_media_json(id, &serde_json::to_string(&state).unwrap_or_default());
    let _ = inner.store.set_file_name(id, &file_name);
    let total: Option<u64> = plan.streams.iter().map(|s| s.size).sum();
    let _ = inner.store.set_total(id, total);
    if let Some(t) = total {
        // The merge writes a third file before the inputs are deleted (FILE-4).
        let need = if plan.streams.len() > 1 { t * 2 } else { t };
        check_free_space(inner, &row.dest_dir, need)?;
    }
    live.total.store(total.unwrap_or(u64::MAX), Ordering::Relaxed);
    inner.emit_updated(id);

    let final_path = dest_dir.join(&file_name);
    let produced: PathBuf = if plan.engine_can_download() {
        let mut parts = Vec::new();
        let mut done_before = 0u64;
        for i in 0..plan.streams.len() {
            let mut refreshed = false;
            loop {
                let stream = plan.streams[i].clone();
                let path = stream_part(&dest_dir, &file_name, i);
                match download_stream(inner, id, i, &stream, &path, done_before, cancel, live).await {
                    Ok(size) => {
                        done_before += size;
                        parts.push(path);
                        break;
                    }
                    // MED-4: signed URLs expire; extract again once and continue.
                    Err(TransferError::Fatal(e)) if e.code == ErrorCode::Forbidden && !refreshed => {
                        refreshed = true;
                        set_state(inner, live, id, DownloadState::Probing);
                        plan = plan_of(&extract().await?).map_err(TransferError::Fatal)?;
                        if plan.streams.len() <= i || plan.streams[i].format_id != stream.format_id {
                            return Err(TransferError::Fatal(e));
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        }
        post_process(inner, live, id, &plan, &parts, &final_path, &sel.format, cancel).await?
    } else {
        run_ytdlp_download(inner, &row, &sel, &dest_dir, &file_name, cancel, live).await?
    };

    // Finish: collision policy, rename, mark, complete.
    let settings = inner.settings();
    let mut name = file_name.clone();
    let mut target = final_path.clone();
    if produced != target && target.exists() {
        match settings.collision {
            shared::CollisionPolicy::Overwrite => {
                let _ = std::fs::remove_file(&target);
            }
            shared::CollisionPolicy::AutoRename => {
                name = filename::unique_name(&name, |n| dest_dir.join(n).exists());
                target = dest_dir.join(&name);
            }
        }
    }
    if produced != target {
        std::fs::rename(&produced, &target).map_err(|e| TransferError::Fatal(io_user_error(&e)))?;
    }
    remove_part_files(&DownloadRow {
        file_name: file_name.clone(),
        ..row.clone()
    });
    let size = std::fs::metadata(&target).map(|m| m.len()).unwrap_or(0);
    if settings.origin_markers {
        crate::markers::mark_origin(&target, &sel.page_url);
    }
    inner
        .store
        .set_completed(id, &name, size)
        .map_err(|e| TransferError::Fatal(e.to_user()))?;
    *live.state.lock().unwrap() = DownloadState::Completed;
    inner.emit(EngineEvent::Completed {
        id,
        name,
        path: target.to_string_lossy().into_owned(),
    });
    Ok(())
}

/// Download one progressive stream with the segmented engine. Returns its size.
#[allow(clippy::too_many_arguments)]
async fn download_stream(
    inner: &Arc<Inner>,
    id: i64,
    part: usize,
    stream: &Stream,
    path: &Path,
    done_before: u64,
    cancel: &CancellationToken,
    live: &Arc<Live>,
) -> Result<u64, TransferError> {
    let req = Arc::new(RequestCtx::new(&stream.headers, None));
    let settings = inner.settings();
    let timeout = Duration::from_secs((settings.connect_timeout_secs + settings.stall_timeout_secs).max(5) as u64);
    let clients = inner.clients();
    let info = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(TransferError::Cancelled),
        r = http::probe(&clients.probe, &stream.url, &req, timeout) => r.map_err(TransferError::Fatal)?,
    };
    let row = inner.store.get_download(id).map_err(|e| TransferError::Fatal(e.to_user()))?;
    let max_conn = row.max_connections.clamp(1, 32);
    let checkpoint: transfer::CheckpointFn = {
        let store = inner.store.clone();
        Arc::new(move |rows| {
            let done: u64 = rows.iter().map(|r| r.written - r.start).sum();
            if let Err(e) = store.save_segments(id, part as u32, rows, done_before + done) {
                tracing::error!(id, "checkpoint failed: {e}");
            }
        })
    };
    set_state(inner, live, id, DownloadState::Downloading);
    if info.resumable {
        let total = info.total.unwrap_or(0);
        let prepared = prepare_segments(inner, id, part as u32, total, max_conn, path);
        live.received.store(done_before + prepared.received, Ordering::Relaxed);
        *live.segs.lock().unwrap() = Some(prepared.segs.clone());
        let env = transfer_env(inner, &info.final_url, req, live, cancel, checkpoint, live.received.clone());
        let workers = if total < 2 * settings.min_segment_bytes { 1 } else { max_conn as usize };
        transfer::run_segmented(
            TransferSpec {
                url: info.final_url.clone(),
                validator: info.validator(),
                total: info.total,
                path: path.to_path_buf(),
                workers,
                chunk_limit: stream.chunk,
            },
            env,
            prepared.segs,
        )
        .await?;
        Ok(total)
    } else {
        let segs = Arc::new(Mutex::new(Vec::new()));
        *live.segs.lock().unwrap() = Some(segs.clone());
        live.received.store(done_before, Ordering::Relaxed);
        let counter = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let env = transfer_env(inner, &info.final_url, req, live, cancel, checkpoint, counter);
        transfer::run_single(info.final_url.clone(), info.total, path.to_path_buf(), env, segs).await
    }
}

/// Merge streams (or convert audio) into the final file.
#[allow(clippy::too_many_arguments)]
async fn post_process(
    inner: &Arc<Inner>,
    live: &Arc<Live>,
    id: i64,
    plan: &Plan,
    parts: &[PathBuf],
    final_path: &Path,
    format: &str,
    cancel: &CancellationToken,
) -> Result<PathBuf, TransferError> {
    let ext = final_path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default();
    let tmp = final_path.with_extension(format!("merging.{ext}"));
    let p = |x: &Path| x.to_string_lossy().into_owned();
    if parts.len() > 1 {
        set_state(inner, live, id, DownloadState::Merging);
        let (video, audio) = match plan.streams.iter().position(|s| s.has_video) {
            Some(1) => (&parts[1], &parts[0]),
            _ => (&parts[0], &parts[1]),
        };
        run_ffmpeg(
            inner,
            &[
                "-i".into(), p(video), "-i".into(), p(audio),
                "-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into(),
                "-c".into(), "copy".into(), p(&tmp),
            ],
            cancel,
        )
        .await?;
        Ok(tmp)
    } else if format == "audio_mp3" {
        set_state(inner, live, id, DownloadState::Merging);
        run_ffmpeg(
            inner,
            &["-i".into(), p(&parts[0]), "-vn".into(), "-c:a".into(), "libmp3lame".into(), "-q:a".into(), "2".into(), p(&tmp)],
            cancel,
        )
        .await?;
        Ok(tmp)
    } else {
        Ok(parts[0].clone())
    }
}

/// Fragmented streams: let yt-dlp download them (MED-3, MED-9).
async fn run_ytdlp_download(
    inner: &Arc<Inner>,
    row: &DownloadRow,
    sel: &MediaSelection,
    dest_dir: &Path,
    file_name: &str,
    cancel: &CancellationToken,
    live: &Arc<Live>,
) -> Result<PathBuf, TransferError> {
    let bin = ytdlp(inner).map_err(TransferError::Fatal)?;
    let settings = inner.settings();
    let host = url::Url::parse(&sel.page_url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let host_gate = inner.host_gate(&host);
    // Reserve connection slots for yt-dlp's parallel fragments.
    let want = row.max_connections.clamp(1, 32).min(host_gate.gate.limit() as u32) as usize;
    let mut permits = Vec::new();
    for _ in 0..want.max(1) {
        let p = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(TransferError::Cancelled),
            p = async { (host_gate.gate.acquire().await, inner.global_gate.acquire().await) } => p,
        };
        permits.push(p);
        if permits.len() >= want {
            break;
        }
    }
    let n = permits.len().max(1);
    live.conns.store(n as u32, Ordering::Relaxed);

    let stem = filename::split_ext(file_name).0.to_string();
    let mut args = common_args(inner, &sel.page_url);
    args.extend([
        "-f".into(), selector(&sel.format),
        "-N".into(), n.to_string(),
        "--newline".into(), "--progress".into(),
        "--progress-template".into(),
        "download:DLP %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s".into(),
        "--print".into(), "after_move:filepath".into(),
        "-o".into(), dest_dir.join(format!("{stem}.%(ext)s")).to_string_lossy().into_owned(),
    ]);
    if sel.format == "audio_mp3" {
        args.extend(["-x".into(), "--audio-format".into(), "mp3".into()]);
    }
    let limit = [row.speed_limit, settings.global_speed_limit]
        .into_iter()
        .flatten()
        .min();
    if let Some(l) = limit {
        args.extend(["--limit-rate".into(), l.to_string()]);
    }
    args.push("--".into());
    args.push(sel.page_url.clone());

    set_state(inner, live, row.id, DownloadState::Downloading);
    let mut child = command(inner, &bin)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| TransferError::Fatal(media_err(format!("Couldn't run yt-dlp: {e}"))))?;
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stderr_task = tokio::spawn(async move {
        let mut buf = Vec::new();
        let _ = tokio::io::AsyncReadExt::read_to_end(&mut stderr, &mut buf).await;
        buf
    });
    let mut lines = BufReader::new(stdout).lines();
    let mut base = 0u64; // bytes of earlier formats
    let mut last = 0u64;
    let mut out_path: Option<PathBuf> = None;
    loop {
        let line = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                let _ = child.kill().await;
                cleanup_cookie_files(&args);
                return Err(TransferError::Cancelled);
            }
            l = lines.next_line() => l,
        };
        let Ok(Some(line)) = line else { break };
        if let Some(rest) = line.strip_prefix("DLP ") {
            let f: Vec<&str> = rest.split_whitespace().collect();
            let num = |i: usize| f.get(i).and_then(|v| v.parse::<f64>().ok()).map(|v| v as u64);
            if let Some(d) = num(0) {
                if d < last {
                    base += last; // next format started
                }
                last = d;
                live.received.store(base + d, Ordering::Relaxed);
            }
            if let Some(t) = num(1).or_else(|| num(2)) {
                live.total.store(base + t, Ordering::Relaxed);
            }
        } else if !line.trim().is_empty() && Path::new(line.trim()).is_absolute() {
            out_path = Some(PathBuf::from(line.trim()));
        }
    }
    let status = child.wait().await.map_err(|e| TransferError::Fatal(media_err(e.to_string())))?;
    let stderr = stderr_task.await.unwrap_or_default();
    cleanup_cookie_files(&args);
    drop(permits);
    if !status.success() {
        return Err(TransferError::Fatal(media_err(last_error(&stderr))));
    }
    out_path
        .filter(|p| p.exists())
        .ok_or_else(|| TransferError::Fatal(media_err("yt-dlp finished but the file wasn't found.")))
}

pub(crate) fn remove_part_files(row: &DownloadRow) {
    if row.kind != shared::DownloadKind::Media || row.file_name.is_empty() {
        return;
    }
    let dir = Path::new(&row.dest_dir);
    let stem = filename::split_ext(&row.file_name).0.to_string();
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let ours = (name.starts_with(&format!("{}.f", row.file_name)) && name.ends_with(".part"))
            || (name.starts_with(&format!("{stem}.")) && (name.ends_with(".part") || name.ends_with(".ytdl") || name.contains(".merging.")));
        if ours {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

pub(crate) fn reset(inner: &Inner, row: &DownloadRow) {
    if let Some(mut s) = row
        .media_json
        .as_deref()
        .and_then(|j| serde_json::from_str::<MediaState>(j).ok())
    {
        s.parts.clear();
        let _ = inner
            .store
            .set_media_json(row.id, &serde_json::to_string(&s).unwrap_or_default());
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
const YTDLP_ASSET: &str = "yt-dlp_macos";
#[cfg(windows)]
const YTDLP_ASSET: &str = "yt-dlp.exe";
#[cfg(not(any(target_os = "macos", windows)))]
const YTDLP_ASSET: &str = "yt-dlp";

impl crate::Engine {
    /// Title, formats or playlist entries for a page (MED-2, MED-6).
    pub async fn media_extract(&self, url: &str) -> crate::Result<MediaInfo> {
        let url = url.trim();
        url::Url::parse(url).map_err(|e| EngineError::Invalid(format!("That isn't a valid URL: {e}")))?;
        let j = ytdlp_json(self.inner(), url, &["--flat-playlist".into()])
            .await
            .map_err(EngineError::User)?;
        Ok(parse_info(url, &j))
    }

    pub async fn media_tools(&self) -> MediaTools {
        let inner = self.inner();
        let s = inner.settings();
        let yt = find_tool(inner, s.ytdlp_path.as_deref(), "yt-dlp");
        let ff = find_tool(inner, s.ffmpeg_path.as_deref(), "ffmpeg");
        let js = find_tool(inner, None, "deno").or_else(|| find_tool(inner, None, "node"));
        let ytdlp_version = match &yt {
            Some(p) => first_line(inner, p, &["--version"]).await,
            None => None,
        };
        let ffmpeg_version = match &ff {
            Some(p) => first_line(inner, p, &["-version"]).await.map(|l| {
                l.split_whitespace().nth(2).unwrap_or(&l).to_string()
            }),
            None => None,
        };
        MediaTools {
            ytdlp: yt.map(|p| p.to_string_lossy().into_owned()),
            ytdlp_version,
            ffmpeg: ff.map(|p| p.to_string_lossy().into_owned()),
            ffmpeg_version,
            js_runtime: js.map(|p| p.to_string_lossy().into_owned()),
        }
    }

    /// Download the latest yt-dlp release into the app's `bin` folder, checked
    /// against the release's published SHA-256 sums. Returns its version.
    pub async fn install_ytdlp(&self) -> crate::Result<String> {
        use sha2::{Digest, Sha256};
        let inner = self.inner();
        let client = inner.clients().probe.clone();
        let base = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
        let fetch = |url: String| {
            let client = client.clone();
            async move {
                let r = client
                    .get(&url)
                    .timeout(Duration::from_secs(300))
                    .send()
                    .await
                    .and_then(|r| r.error_for_status())
                    .map_err(|e| EngineError::Invalid(format!("Download failed: {}", http::describe_reqwest(&e))))?;
                r.bytes()
                    .await
                    .map_err(|e| EngineError::Invalid(format!("Download failed: {e}")))
            }
        };
        let sums = fetch(format!("{base}/SHA2-256SUMS")).await?;
        let sums = String::from_utf8_lossy(&sums);
        let expected = sums
            .lines()
            .find_map(|l| {
                let (hash, name) = l.split_once(char::is_whitespace)?;
                (name.trim().trim_start_matches('*') == YTDLP_ASSET).then(|| hash.trim().to_ascii_lowercase())
            })
            .ok_or_else(|| EngineError::Invalid("The release has no checksum for this platform.".into()))?;
        let bin = fetch(format!("{base}/{YTDLP_ASSET}")).await?;
        let actual = hex::encode(Sha256::digest(&bin));
        if actual != expected {
            return Err(EngineError::Invalid("The downloaded yt-dlp didn't match its published checksum; not installed.".into()));
        }
        let dir = inner.data_dir.join("bin");
        std::fs::create_dir_all(&dir)?;
        let target = dir.join(exe("yt-dlp"));
        let tmp = dir.join(format!("{}.new", exe("yt-dlp")));
        std::fs::write(&tmp, &bin)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&tmp, &target)?;
        Ok(first_line(inner, &target, &["--version"]).await.unwrap_or_else(|| "latest".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors() {
        assert_eq!(selector("best"), "bv*+ba/b");
        assert!(selector("720").contains("height<=720"));
        assert_eq!(selector("137"), "137+ba/137");
    }

    #[test]
    fn plans_from_json() {
        let merged: Value = serde_json::json!({
            "title": "A video",
            "requested_formats": [
                {"format_id": "137", "url": "https://v/1", "protocol": "https", "ext": "mp4", "vcodec": "avc1", "acodec": "none",
                 "filesize": 1000, "http_headers": {"User-Agent": "x"}, "downloader_options": {"http_chunk_size": 10485760}},
                {"format_id": "140", "url": "https://v/2", "protocol": "https", "ext": "m4a", "vcodec": "none", "acodec": "mp4a", "filesize": 200}
            ]
        });
        let p = plan_of(&merged).unwrap();
        assert_eq!(p.streams.len(), 2);
        assert!(p.engine_can_download());
        assert_eq!(p.streams[0].chunk, Some(10485760));
        assert_eq!(output_ext(&p, "best"), "mp4");
        assert_eq!(p.streams[0].headers, vec![("User-Agent".to_string(), "x".to_string())]);

        let hls: Value = serde_json::json!({"title": "Live", "format_id": "hls-1", "url": "https://v/x.m3u8", "protocol": "m3u8_native", "ext": "mp4"});
        let p = plan_of(&hls).unwrap();
        assert!(!p.engine_can_download());
        assert_eq!(output_ext(&p, "audio_mp3"), "mp3");
    }

    #[test]
    fn info_and_playlists() {
        let j = serde_json::json!({"_type": "playlist", "title": "List", "entries": [
            {"url": "https://www.youtube.com/watch?v=a", "title": "One"},
            {"url": "b", "webpage_url": "https://www.youtube.com/watch?v=b", "title": "Two"}
        ]});
        let i = parse_info("https://x", &j);
        let p = i.playlist.unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[1].url, "https://www.youtube.com/watch?v=b");
    }
}
