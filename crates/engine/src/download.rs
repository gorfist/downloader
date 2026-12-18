//! The task that runs one download from probe to completion (§4.4).

use crate::{
    engine::{Inner, Live, StopReason},
    error::{TransferError, io_user_error, user_err},
    filename::{self, part_path},
    http::{self, RequestCtx},
    media,
    store::DownloadRow,
    transfer::{self, Seg, SegTable, TransferEnv, TransferSpec},
};
use shared::{DownloadKind, DownloadState, EngineEvent, ErrorCode, UserError};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

pub(crate) async fn run(
    inner: Arc<Inner>,
    id: i64,
    cancel: CancellationToken,
    reason: Arc<Mutex<StopReason>>,
    live: Arc<Live>,
) {
    let sampler = tokio::spawn(sample_speed(live.clone(), inner.tuning.sample_every));
    let result = match inner.store.get_download(id) {
        Ok(row) if row.kind == DownloadKind::Media => {
            media::run_media(&inner, row, &cancel, &live).await
        }
        Ok(row) => run_http(&inner, row, &cancel, &live).await,
        Err(e) => Err(TransferError::Fatal(e.to_user())),
    };
    sampler.abort();

    let reason = *reason.lock().unwrap();
    match result {
        Ok(()) => {}
        Err(TransferError::Cancelled) => {
            let state = match reason {
                StopReason::Requeue => Some(DownloadState::Queued),
                StopReason::Shutdown | StopReason::Remove => None,
                StopReason::Pause | StopReason::None => Some(DownloadState::Paused),
            };
            if let Some(s) = state {
                let _ = inner.store.set_state(id, s, None);
            }
        }
        Err(TransferError::Fatal(e)) => {
            tracing::warn!(id, code = ?e.code, "download failed: {}", e.message);
            let _ = inner.store.set_state(id, DownloadState::Failed, Some(&e));
            let name = inner
                .store
                .get_download(id)
                .map(|r| r.file_name)
                .unwrap_or_default();
            inner.emit(EngineEvent::Failed {
                id,
                name,
                error: e,
            });
        }
    }
    if reason != StopReason::Remove {
        inner.emit_updated(id);
    }
    inner.finish_task(id);
}

/// Update the 5-second moving average speed (UI-5).
async fn sample_speed(live: Arc<Live>, every: Duration) {
    let mut samples: VecDeque<(Instant, u64)> = VecDeque::new();
    let mut tick = tokio::time::interval(every);
    loop {
        tick.tick().await;
        let now = Instant::now();
        let bytes = live.received.load(Ordering::Relaxed);
        if samples.back().is_some_and(|&(_, b)| bytes < b) {
            samples.clear(); // restarted from zero
        }
        samples.push_back((now, bytes));
        while samples
            .front()
            .is_some_and(|&(t, _)| now.duration_since(t) > Duration::from_secs(5))
        {
            samples.pop_front();
        }
        let speed = match (samples.front(), samples.back()) {
            (Some(&(t0, b0)), Some(&(t1, b1))) if t1 > t0 => {
                ((b1 - b0) as f64 / t1.duration_since(t0).as_secs_f64()) as u64
            }
            _ => 0,
        };
        live.speed.store(speed, Ordering::Relaxed);
    }
}

pub(crate) fn set_state(inner: &Inner, live: &Live, id: i64, state: DownloadState) {
    *live.state.lock().unwrap() = state;
    let _ = inner.store.set_state(id, state, None);
    inner.emit_updated(id);
}

fn cancelled_or<T>(cancel: &CancellationToken, r: Result<T, UserError>) -> Result<T, TransferError> {
    if cancel.is_cancelled() {
        return Err(TransferError::Cancelled);
    }
    r.map_err(TransferError::Fatal)
}

/// Is `dir/name` (or its .part) used by a file or another unfinished download?
pub(crate) fn name_taken(inner: &Inner, dir: &str, name: &str, self_id: i64) -> bool {
    let path = Path::new(dir).join(name);
    if path.exists() || part_path(&path).exists() {
        return true;
    }
    inner.store.list_downloads().is_ok_and(|rows| {
        rows.iter().any(|r| {
            r.id != self_id
                && r.state != DownloadState::Completed
                && r.dest_dir == dir
                && r.file_name.eq_ignore_ascii_case(name)
        })
    })
}

pub(crate) fn check_free_space(
    inner: &Inner,
    dir: &str,
    needed: u64,
) -> Result<(), TransferError> {
    let margin = inner.tuning.free_space_margin;
    if let Ok(avail) = fs4::available_space(dir) {
        if avail < needed.saturating_add(margin) {
            return Err(TransferError::Fatal(user_err(
                ErrorCode::DiskFull,
                format!(
                    "Not enough disk space (need {}, have {}).",
                    shared::format_bytes(needed + margin),
                    shared::format_bytes(avail)
                ),
            )));
        }
    }
    Ok(())
}

pub(crate) struct PreparedTransfer {
    pub segs: SegTable,
    pub received: u64,
}

/// Load (or plan) the segment map for one part, resetting it if the .part
/// file is gone.
pub(crate) fn prepare_segments(
    inner: &Inner,
    id: i64,
    part: u32,
    total: u64,
    max_conn: u32,
    part_file: &Path,
) -> PreparedTransfer {
    let settings = inner.settings();
    let rows = inner.store.load_segments(id, part).unwrap_or_default();
    let valid = !rows.is_empty()
        && part_file.exists()
        && rows.last().map(|r| r.end) == Some(total)
        && rows.first().map(|r| r.start) == Some(0);
    let segs: Vec<Seg> = if valid {
        rows.into_iter().map(Seg::resumed).collect()
    } else {
        transfer::plan(total, max_conn, settings.min_segment_bytes)
    };
    let received = segs.iter().map(|s| s.written - s.start).sum();
    PreparedTransfer {
        segs: Arc::new(Mutex::new(segs)),
        received,
    }
}

pub(crate) struct DownloadContext {
    pub req: Arc<RequestCtx>,
    pub max_conn: u32,
}

pub(crate) fn context_for(inner: &Inner, row: &DownloadRow) -> DownloadContext {
    let settings = inner.settings();
    let host = url::Url::parse(&row.url)
        .ok()
        .and_then(|u| u.host_str().map(String::from))
        .unwrap_or_default();
    let rule_conns = settings.site_rule(&host).and_then(|r| r.max_connections);
    let max_conn = rule_conns
        .map(|c| c.min(row.max_connections))
        .unwrap_or(row.max_connections)
        .clamp(1, 32);
    DownloadContext {
        req: Arc::new(inner.request_ctx(row.id, &row.url, &row.headers)),
        max_conn,
    }
}

/// Build the shared environment for a transfer of `url`.
pub(crate) fn transfer_env(
    inner: &Arc<Inner>,
    url: &url::Url,
    req: Arc<RequestCtx>,
    live: &Live,
    cancel: &CancellationToken,
    checkpoint: transfer::CheckpointFn,
    received: Arc<AtomicU64>,
) -> Arc<TransferEnv> {
    let settings = inner.settings();
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let host_gate = inner.host_gate(&host);
    *live.host.lock().unwrap() = Some(host_gate.clone());
    Arc::new(TransferEnv {
        client: inner.clients().segment.clone(),
        req,
        host: host_gate,
        global: inner.global_gate.clone(),
        dl_limiter: live.limiter.clone(),
        global_limiter: inner.global_limiter.clone(),
        received,
        conns: live.conns.clone(),
        tuning: inner.tuning.clone(),
        stall_timeout: Duration::from_secs(settings.stall_timeout_secs.max(1) as u64),
        retry_attempts: settings.retry_attempts,
        checkpoint,
        cancel: cancel.clone(),
    })
}

async fn run_http(
    inner: &Arc<Inner>,
    row: DownloadRow,
    cancel: &CancellationToken,
    live: &Arc<Live>,
) -> Result<(), TransferError> {
    let id = row.id;
    set_state(inner, live, id, DownloadState::Probing);
    let settings = inner.settings();
    let ctx = context_for(inner, &row);
    let probe_timeout = Duration::from_secs(
        (settings.connect_timeout_secs + settings.stall_timeout_secs).max(5) as u64,
    );
    let clients = inner.clients();
    // The probe is a connection too: it counts against the host and global caps.
    let probe_host = url::Url::parse(&row.url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default();
    let host_gate = inner.host_gate(&probe_host);
    let info = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err(TransferError::Cancelled),
        r = async {
            let _host = host_gate.gate.acquire().await;
            let _global = inner.global_gate.acquire().await;
            http::probe(&clients.probe, &row.url, &ctx.req, probe_timeout).await
        } => r,
    };
    let info = cancelled_or(cancel, info)?;

    let stored_segments = inner.store.load_segments(id, 0).unwrap_or_default();
    let has_progress = row.downloaded > 0 || !stored_segments.is_empty();

    // ENG-31: the file must be the same one we started.
    if has_progress && row.resumable == Some(true) {
        let size_changed = info.total != row.total;
        let etag_changed = matches!((&row.etag, &info.etag), (Some(a), Some(b)) if a != b);
        let lm_changed = row.etag.is_none()
            && matches!((&row.last_modified, &info.last_modified), (Some(a), Some(b)) if a != b);
        if size_changed || etag_changed || lm_changed || !info.resumable {
            return Err(TransferError::Fatal(user_err(
                ErrorCode::FileChanged,
                "The file changed on the server since the download started. Restart it to download the new version.",
            )));
        }
    }

    let mut file_name = row.file_name.clone();
    let mut dest_dir = row.dest_dir.clone();
    let mut category = row.category.clone();
    if !has_progress || file_name.is_empty() {
        if !row.name_locked || file_name.is_empty() {
            file_name = info.file_name.clone();
        }
        if !row.category_locked {
            category = settings.category_for(&file_name);
        }
        if !row.dir_locked || dest_dir.is_empty() {
            dest_dir = inner.category_dir(&settings, &category);
        }
        file_name = filename::fit_path(Path::new(&dest_dir), &filename::sanitize(&file_name));
        file_name = filename::unique_name(&file_name, |n| name_taken(inner, &dest_dir, n, id));
    }
    inner
        .store
        .set_metadata(
            id,
            info.final_url.as_str(),
            &file_name,
            &dest_dir,
            &category,
            info.total,
            info.etag.as_deref(),
            info.last_modified.as_deref(),
            info.resumable,
        )
        .map_err(|e| TransferError::Fatal(e.to_user()))?;
    std::fs::create_dir_all(&dest_dir).map_err(|e| TransferError::Fatal(io_user_error(&e)))?;

    let final_path = Path::new(&dest_dir).join(&file_name);
    let part = part_path(&final_path);
    live.total
        .store(info.total.unwrap_or(u64::MAX), Ordering::Relaxed);

    let checkpoint: transfer::CheckpointFn = {
        let store = inner.store.clone();
        Arc::new(move |rows| {
            let done: u64 = rows.iter().map(|r| r.written - r.start).sum();
            if let Err(e) = store.save_segments(id, 0, rows, done) {
                tracing::error!(id, "checkpoint failed: {e}");
            }
        })
    };

    if info.resumable {
        let total = info.total.unwrap_or(0);
        let prepared = prepare_segments(inner, id, 0, total, ctx.max_conn, &part);
        if prepared.received == 0 && !stored_segments.is_empty() {
            let _ = inner.store.clear_segments(id);
        }
        check_free_space(inner, &dest_dir, total - prepared.received)?;
        live.received.store(prepared.received, Ordering::Relaxed);
        *live.segs.lock().unwrap() = Some(prepared.segs.clone());
        set_state(inner, live, id, DownloadState::Downloading);
        let env = transfer_env(
            inner,
            &info.final_url,
            ctx.req.clone(),
            live,
            cancel,
            checkpoint,
            live.received.clone(),
        );
        let workers = if total < 2 * settings.min_segment_bytes {
            1
        } else {
            ctx.max_conn as usize
        };
        transfer::run_segmented(
            TransferSpec {
                url: info.final_url.clone(),
                validator: info.validator(),
                total: info.total,
                path: part.clone(),
                workers,
                chunk_limit: None,
            },
            env,
            prepared.segs,
        )
        .await?;
    } else {
        if let Some(t) = info.total {
            check_free_space(inner, &dest_dir, t)?;
        }
        let segs: SegTable = Arc::new(Mutex::new(Vec::new()));
        *live.segs.lock().unwrap() = Some(segs.clone());
        let _ = inner.store.clear_segments(id);
        set_state(inner, live, id, DownloadState::Downloading);
        let env = transfer_env(
            inner,
            &info.final_url,
            ctx.req.clone(),
            live,
            cancel,
            checkpoint,
            live.received.clone(),
        );
        let n = transfer::run_single(info.final_url.clone(), info.total, part.clone(), env, segs)
            .await?;
        let _ = inner.store.set_total(id, Some(n));
        let _ = inner.store.set_downloaded(id, n);
    }

    finalize(inner, live, id, &row, &dest_dir, &file_name, &part).await
}

/// Verify, rename `.part` to the final name, mark origin, record completion.
pub(crate) async fn finalize(
    inner: &Arc<Inner>,
    live: &Live,
    id: i64,
    row: &DownloadRow,
    dest_dir: &str,
    file_name: &str,
    part: &Path,
) -> Result<(), TransferError> {
    if let Some(expected) = row.checksum.clone().filter(|c| !c.trim().is_empty()) {
        set_state(inner, live, id, DownloadState::Verifying);
        let path = part.to_path_buf();
        let ok = tokio::task::spawn_blocking(move || crate::checksum::verify(&path, &expected))
            .await
            .map_err(|e| TransferError::Fatal(user_err(ErrorCode::Other, e.to_string())))?
            .map_err(TransferError::Fatal)?;
        if !ok {
            return Err(TransferError::Fatal(user_err(
                ErrorCode::ChecksumMismatch,
                "The checksum doesn't match: the file may be damaged or not the one you expected.",
            )));
        }
    }

    let settings = inner.settings();
    let mut name = file_name.to_string();
    let mut final_path = PathBuf::from(dest_dir).join(&name);
    if final_path.exists() {
        match settings.collision {
            shared::CollisionPolicy::Overwrite => {
                let _ = std::fs::remove_file(&final_path);
            }
            shared::CollisionPolicy::AutoRename => {
                name = filename::unique_name(&name, |n| Path::new(dest_dir).join(n).exists());
                final_path = PathBuf::from(dest_dir).join(&name);
            }
        }
    }
    std::fs::rename(part, &final_path).map_err(|e| TransferError::Fatal(io_user_error(&e)))?;
    let size = std::fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    if settings.origin_markers {
        crate::markers::mark_origin(&final_path, &row.url);
    }
    inner
        .store
        .set_completed(id, &name, size)
        .map_err(|e| TransferError::Fatal(e.to_user()))?;
    *live.state.lock().unwrap() = DownloadState::Completed;
    inner.emit(EngineEvent::Completed {
        id,
        name,
        path: final_path.to_string_lossy().into_owned(),
    });
    Ok(())
}
