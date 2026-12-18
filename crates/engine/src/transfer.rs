//! The segmented transfer: several connections download byte ranges of one
//! file in parallel; a single writer thread puts them on disk and
//! checkpoints progress.
//!
//! Crash safety (US-3): the writer snapshots each segment's `written` offset,
//! calls `sync_data`, and only then persists the snapshot. A stored offset
//! therefore never points past bytes that are on disk.

use crate::{
    error::{TransferError, io_user_error, user_err},
    http::{RequestCtx, describe_reqwest, is_limit_status, parse_content_range, retry_after, status_error},
    limits::{Gate, GatePermit, HostGate, RateLimiter},
    store::SegRow,
};
use bytes::Bytes;
use reqwest::{Client, header};
use shared::{ErrorCode, SegmentView};
use std::{
    fs::{File, OpenOptions},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::sync::CancellationToken;
use url::Url;

/// Knobs that tests turn down to keep runs short.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// A busy segment is split only if at least twice this much is left (ENG-12).
    pub min_split: u64,
    /// Delay between opening successive connections (ENG-11).
    pub stagger: Duration,
    /// How often progress is made durable (§5.4).
    pub checkpoint_every: Duration,
    pub backoff_base: Duration,
    pub backoff_max: Duration,
    /// Speed sampling interval for the moving average.
    pub sample_every: Duration,
    /// Extra free space required on top of the remaining bytes (FILE-4).
    pub free_space_margin: u64,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            min_split: 256 * 1024,
            stagger: Duration::from_millis(150),
            checkpoint_every: Duration::from_secs(2),
            backoff_base: Duration::from_secs(1),
            backoff_max: Duration::from_secs(30),
            sample_every: Duration::from_millis(500),
            free_space_margin: 100 * 1024 * 1024,
        }
    }
}

/// One byte range `[start, end)` of the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Seg {
    pub start: u64,
    pub end: u64,
    /// Next byte to receive from the network.
    pub received: u64,
    /// Bytes `[start, written)` are on disk.
    pub written: u64,
    pub assigned: bool,
    pub active: bool,
}

impl Seg {
    pub fn new(start: u64, end: u64) -> Self {
        Self::resumed(SegRow {
            start,
            end,
            written: start,
        })
    }

    pub fn resumed(r: SegRow) -> Self {
        Self {
            start: r.start,
            end: r.end,
            received: r.written,
            written: r.written,
            assigned: false,
            active: false,
        }
    }

    pub fn row(&self) -> SegRow {
        SegRow {
            start: self.start,
            end: self.end,
            written: self.written,
        }
    }

    pub fn done(&self) -> bool {
        self.written >= self.end
    }
}

pub(crate) type SegTable = Arc<Mutex<Vec<Seg>>>;

pub(crate) fn seg_views(segs: &SegTable) -> Vec<SegmentView> {
    segs.lock()
        .unwrap()
        .iter()
        .map(|s| SegmentView {
            start: s.start,
            end: s.end,
            done: s.received.saturating_sub(s.start),
            active: s.active,
        })
        .collect()
}

/// Initial split (ENG-10): `min(max_conn, ceil(total / min_segment))` equal parts.
/// Files under two minimum segments use one connection.
pub(crate) fn plan(total: u64, max_conn: u32, min_segment: u64) -> Vec<Seg> {
    if total == 0 {
        return Vec::new();
    }
    let min_segment = min_segment.max(1);
    let n = if total < 2 * min_segment {
        1
    } else {
        total.div_ceil(min_segment).min(max_conn.max(1) as u64)
    };
    let base = total / n;
    (0..n)
        .map(|i| {
            let start = i * base;
            let end = if i == n - 1 { total } else { (i + 1) * base };
            Seg::new(start, end)
        })
        .collect()
}

/// Claim an unassigned segment, or split the busiest one (ENG-12).
pub(crate) fn next_work(segs: &SegTable, min_split: u64) -> Option<usize> {
    let mut s = segs.lock().unwrap();
    if let Some(i) = s.iter().position(|x| !x.assigned && x.received < x.end) {
        s[i].assigned = true;
        return Some(i);
    }
    let (i, remaining) = s
        .iter()
        .enumerate()
        .filter(|(_, x)| x.assigned && x.received < x.end)
        .map(|(i, x)| (i, x.end - x.received))
        .max_by_key(|&(_, r)| r)?;
    if remaining < 2 * min_split.max(1) {
        return None;
    }
    let mid = s[i].received + remaining / 2;
    let old_end = s[i].end;
    s[i].end = mid;
    let mut new = Seg::new(mid, old_end);
    new.assigned = true;
    s.push(new);
    Some(s.len() - 1)
}

pub(crate) struct TransferSpec {
    pub url: Url,
    /// `If-Range` value (ENG-30).
    pub validator: Option<String>,
    pub total: Option<u64>,
    pub path: PathBuf,
    pub workers: usize,
    /// Fetch at most this many bytes per request (MED-10).
    pub chunk_limit: Option<u64>,
}

pub(crate) type CheckpointFn = Arc<dyn Fn(&[SegRow]) + Send + Sync>;

pub(crate) struct TransferEnv {
    pub client: Client,
    pub req: Arc<RequestCtx>,
    pub host: Arc<HostGate>,
    pub global: Arc<Gate>,
    pub dl_limiter: Arc<RateLimiter>,
    pub global_limiter: Arc<RateLimiter>,
    /// Bytes received so far (all segments), for progress.
    pub received: Arc<AtomicU64>,
    pub conns: Arc<AtomicU32>,
    pub tuning: Tuning,
    pub stall_timeout: Duration,
    pub retry_attempts: u32,
    pub checkpoint: CheckpointFn,
    pub cancel: CancellationToken,
}

struct WriteMsg {
    idx: usize,
    offset: u64,
    data: Bytes,
}

enum FetchErr {
    Cancelled,
    Fatal(shared::UserError),
    Transient {
        msg: String,
        limited: bool,
        retry_after: Option<Duration>,
        immediate: bool,
    },
}

fn transient(msg: impl Into<String>) -> FetchErr {
    FetchErr::Transient {
        msg: msg.into(),
        limited: false,
        retry_after: None,
        immediate: false,
    }
}

struct ConnCount(Arc<AtomicU32>);
impl ConnCount {
    fn new(c: &Arc<AtomicU32>) -> Self {
        c.fetch_add(1, Ordering::SeqCst);
        Self(c.clone())
    }
}
impl Drop for ConnCount {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn acquire_slots(env: &TransferEnv) -> (GatePermit, GatePermit) {
    // Host first, then global: nobody holds a global slot while waiting.
    let host = env.host.gate.acquire().await;
    let global = env.global.acquire().await;
    (host, global)
}

fn backoff(failures: u32, t: &Tuning, retry_after: Option<Duration>) -> Duration {
    let exp = t
        .backoff_base
        .saturating_mul(1u32 << (failures.saturating_sub(1)).min(16));
    let base = exp.min(t.backoff_max);
    let jitter = 0.75 + fastrand::f64() * 0.5;
    let d = base.mul_f64(jitter);
    match retry_after {
        Some(ra) => d.max(ra.min(t.backoff_max * 2)),
        None => d,
    }
}

#[cfg(unix)]
fn write_at(f: &File, buf: &[u8], off: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    f.write_all_at(buf, off)
}

#[cfg(windows)]
fn write_at(f: &File, mut buf: &[u8], mut off: u64) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        let n = f.seek_write(buf, off)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        buf = &buf[n..];
        off += n as u64;
    }
    Ok(())
}

fn writer_loop(
    file: File,
    mut rx: mpsc::Receiver<WriteMsg>,
    segs: SegTable,
    checkpoint: CheckpointFn,
    every: Duration,
) -> std::io::Result<()> {
    let save = |file: &File| -> std::io::Result<()> {
        let rows: Vec<SegRow> = segs.lock().unwrap().iter().map(Seg::row).collect();
        file.sync_data()?;
        checkpoint(&rows);
        Ok(())
    };
    let mut last = Instant::now();
    while let Some(msg) = rx.blocking_recv() {
        write_at(&file, &msg.data, msg.offset)?;
        {
            let mut s = segs.lock().unwrap();
            let seg = &mut s[msg.idx];
            let end = msg.offset + msg.data.len() as u64;
            if end > seg.written {
                seg.written = end;
            }
        }
        if last.elapsed() >= every {
            save(&file)?;
            last = Instant::now();
        }
    }
    save(&file)
}

/// Download all unfinished segments of a range-capable file.
pub(crate) async fn run_segmented(
    spec: TransferSpec,
    env: Arc<TransferEnv>,
    segs: SegTable,
) -> Result<(), TransferError> {
    let total = spec.total.unwrap_or(0);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&spec.path)
        .map_err(|e| TransferError::Fatal(io_user_error(&e)))?;
    if file.metadata().map(|m| m.len()).unwrap_or(0) != total {
        file.set_len(total)
            .map_err(|e| TransferError::Fatal(io_user_error(&e)))?;
    }
    if segs.lock().unwrap().iter().all(Seg::done) {
        file.sync_data().ok();
        return Ok(());
    }

    let (tx, rx) = mpsc::channel::<WriteMsg>(64);
    let writer = {
        let segs = segs.clone();
        let cp = env.checkpoint.clone();
        let every = env.tuning.checkpoint_every;
        tokio::task::spawn_blocking(move || writer_loop(file, rx, segs, cp, every))
    };

    let stop = env.cancel.child_token();
    let spec = Arc::new(spec);
    let mut set = JoinSet::new();
    for k in 0..spec.workers.max(1) {
        set.spawn(worker(
            k,
            spec.clone(),
            env.clone(),
            segs.clone(),
            tx.clone(),
            stop.clone(),
        ));
    }
    drop(tx);

    let mut result: Result<(), TransferError> = Ok(());
    while let Some(joined) = set.join_next().await {
        let r = joined.unwrap_or_else(|e| {
            Err(TransferError::Fatal(user_err(
                ErrorCode::Other,
                format!("internal error: {e}"),
            )))
        });
        if let Err(e) = r {
            stop.cancel();
            match (&result, e) {
                (Ok(()), e) => result = Err(e),
                (Err(TransferError::Cancelled), e @ TransferError::Fatal(_)) => result = Err(e),
                _ => {}
            }
        }
    }

    // The writer finishes the queued writes and saves a final checkpoint.
    match writer.await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(TransferError::Fatal(io_user_error(&e))),
        Err(e) => {
            return Err(TransferError::Fatal(user_err(
                ErrorCode::Other,
                format!("writer crashed: {e}"),
            )));
        }
    }
    if env.cancel.is_cancelled() {
        return Err(TransferError::Cancelled);
    }
    result?;
    if !segs.lock().unwrap().iter().all(Seg::done) {
        return Err(TransferError::Fatal(user_err(
            ErrorCode::Protocol,
            "The download ended before all parts arrived.",
        )));
    }
    Ok(())
}

async fn worker(
    k: usize,
    spec: Arc<TransferSpec>,
    env: Arc<TransferEnv>,
    segs: SegTable,
    tx: mpsc::Sender<WriteMsg>,
    stop: CancellationToken,
) -> Result<(), TransferError> {
    if k > 0 {
        let delay = env.tuning.stagger * k as u32;
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(TransferError::Cancelled),
            _ = tokio::time::sleep(delay) => {}
        }
    }
    let min_split = env.tuning.min_split;
    let Some(mut idx) = next_work(&segs, min_split) else {
        return Ok(());
    };
    let mut failures = 0u32;
    loop {
        if stop.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let (pos, end) = {
            let s = segs.lock().unwrap();
            (s[idx].received, s[idx].end)
        };
        if pos >= end {
            match next_work(&segs, min_split) {
                Some(i) => {
                    idx = i;
                    failures = 0;
                    continue;
                }
                None => return Ok(()),
            }
        }

        let permits = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(TransferError::Cancelled),
            p = acquire_slots(&env) => p,
        };
        let conn = ConnCount::new(&env.conns);
        segs.lock().unwrap()[idx].active = true;
        let r = fetch(&spec, &env, &segs, idx, &tx, &stop).await;
        segs.lock().unwrap()[idx].active = false;
        drop(conn);
        drop(permits);

        match r {
            Ok(()) => failures = 0,
            Err(FetchErr::Cancelled) => return Err(TransferError::Cancelled),
            Err(FetchErr::Fatal(e)) => return Err(TransferError::Fatal(e)),
            Err(FetchErr::Transient {
                msg,
                limited,
                retry_after,
                immediate,
            }) => {
                let progressed = segs.lock().unwrap()[idx].received > pos;
                if progressed {
                    failures = 0;
                }
                failures += 1;
                if failures > env.retry_attempts {
                    return Err(TransferError::Fatal(user_err(
                        ErrorCode::Network,
                        format!("Gave up after {} retries: {msg}", env.retry_attempts),
                    )));
                }
                if limited {
                    env.host.back_off();
                }
                tracing::debug!(segment = idx, failures, %msg, "retrying");
                if !immediate {
                    let delay = backoff(failures, &env.tuning, retry_after);
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => return Err(TransferError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }
}

fn strong_etag(h: &reqwest::header::HeaderMap) -> Option<String> {
    h.get(header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|e| e.starts_with('"'))
        .map(String::from)
}

/// One HTTP request for (part of) segment `idx`.
async fn fetch(
    spec: &TransferSpec,
    env: &TransferEnv,
    segs: &SegTable,
    idx: usize,
    tx: &mpsc::Sender<WriteMsg>,
    stop: &CancellationToken,
) -> Result<(), FetchErr> {
    let (pos, end) = {
        let s = segs.lock().unwrap();
        (s[idx].received, s[idx].end)
    };
    let req_end = spec
        .chunk_limit
        .map(|c| end.min(pos + c.max(1)))
        .unwrap_or(end);

    let mut rb = env.req.apply(env.client.get(spec.url.clone()), &spec.url);
    rb = rb.header(header::RANGE, format!("bytes={pos}-{}", req_end - 1));
    if let Some(v) = &spec.validator {
        rb = rb.header(header::IF_RANGE, v.as_str());
    }
    let sent = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err(FetchErr::Cancelled),
        r = tokio::time::timeout(env.stall_timeout, rb.send()) => r,
    };
    let mut resp = match sent {
        Err(_) => return Err(transient("no response (timed out)")),
        Ok(Err(e)) => return Err(transient(describe_reqwest(&e))),
        Ok(Ok(r)) => r,
    };

    let status = resp.status();
    let changed = || {
        FetchErr::Fatal(user_err(
            ErrorCode::FileChanged,
            "The file changed on the server since the download started.",
        ))
    };
    match status.as_u16() {
        206 => {
            let cr = resp
                .headers()
                .get(header::CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range);
            match cr {
                Some((Some((start, _)), total)) => {
                    if let (Some(t), Some(expected)) = (total, spec.total) {
                        if t != expected {
                            return Err(changed());
                        }
                    }
                    if start != pos {
                        return Err(FetchErr::Fatal(user_err(
                            ErrorCode::Protocol,
                            "The server sent the wrong part of the file.",
                        )));
                    }
                }
                _ => {
                    return Err(FetchErr::Fatal(user_err(
                        ErrorCode::Protocol,
                        "The server sent a partial response without a valid Content-Range.",
                    )));
                }
            }
            if let (Some(v), Some(e)) = (&spec.validator, strong_etag(resp.headers())) {
                if v.starts_with('"') && *v != e {
                    return Err(changed());
                }
            }
        }
        200 => {
            if spec.validator.is_some() {
                // If-Range failed: the server sent the whole (new) file.
                return Err(changed());
            }
            if pos != 0 {
                return Err(FetchErr::Fatal(user_err(
                    ErrorCode::Protocol,
                    "The server stopped accepting range requests.",
                )));
            }
            if let (Some(cl), Some(t)) = (resp.content_length(), spec.total) {
                if cl != t {
                    return Err(changed());
                }
            }
        }
        401 => {
            if env.req.on_unauthorized(&resp) {
                return Err(FetchErr::Transient {
                    msg: "authenticating".into(),
                    limited: false,
                    retry_after: None,
                    immediate: true,
                });
            }
            return Err(FetchErr::Fatal(status_error(status).unwrap()));
        }
        416 => {
            return Err(FetchErr::Fatal(user_err(
                ErrorCode::FileChanged,
                "The file on the server got smaller since the download started.",
            )));
        }
        _ if is_limit_status(status) => {
            return Err(FetchErr::Transient {
                msg: format!("server limited connections ({status})"),
                limited: true,
                retry_after: retry_after(&resp),
                immediate: false,
            });
        }
        _ => {
            return Err(match status_error(status) {
                Some(e) => FetchErr::Fatal(e),
                None => transient(format!("server error {status}")),
            });
        }
    }

    loop {
        let chunk = tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(FetchErr::Cancelled),
            c = tokio::time::timeout(env.stall_timeout, resp.chunk()) => c,
        };
        let bytes = match chunk {
            Err(_) => {
                return Err(transient(format!(
                    "no data for {}s",
                    env.stall_timeout.as_secs_f32()
                )));
            }
            Ok(Err(e)) => return Err(transient(describe_reqwest(&e))),
            Ok(Ok(None)) => {
                let s = segs.lock().unwrap();
                let r = s[idx].received;
                return if r >= s[idx].end || r >= req_end {
                    Ok(())
                } else {
                    Err(transient("connection closed early"))
                };
            }
            Ok(Ok(Some(b))) => b,
        };
        let n = bytes.len() as u64;
        tokio::select! {
            biased;
            _ = stop.cancelled() => return Err(FetchErr::Cancelled),
            _ = async {
                env.dl_limiter.acquire(n).await;
                env.global_limiter.acquire(n).await;
            } => {}
        }
        let (offset, take, seg_end) = {
            let mut s = segs.lock().unwrap();
            let seg = &mut s[idx];
            let off = seg.received;
            let take = n
                .min(seg.end.saturating_sub(off))
                .min(req_end.saturating_sub(off));
            seg.received += take;
            (off, take, seg.end)
        };
        if take > 0 {
            env.received.fetch_add(take, Ordering::Relaxed);
            tx.send(WriteMsg {
                idx,
                offset,
                data: bytes.slice(..take as usize),
            })
            .await
            .map_err(|_| {
                FetchErr::Fatal(user_err(ErrorCode::Io, "Writing to disk stopped."))
            })?;
        }
        if offset + take >= seg_end || offset + take >= req_end {
            return Ok(());
        }
    }
}

/// Download a file in one stream from the start: for servers without range
/// support or with unknown size (ENG-3, ENG-18). Not resumable: a retry
/// starts over. Returns the number of bytes written.
pub(crate) async fn run_single(
    url: Url,
    total: Option<u64>,
    path: PathBuf,
    env: Arc<TransferEnv>,
    segs: SegTable,
) -> Result<u64, TransferError> {
    use tokio::io::AsyncWriteExt;
    let mut failures = 0u32;
    loop {
        if env.cancel.is_cancelled() {
            return Err(TransferError::Cancelled);
        }
        let permits = tokio::select! {
            biased;
            _ = env.cancel.cancelled() => return Err(TransferError::Cancelled),
            p = acquire_slots(&env) => p,
        };
        let _conn = ConnCount::new(&env.conns);
        *segs.lock().unwrap() = vec![Seg {
            active: true,
            assigned: true,
            ..Seg::new(0, total.unwrap_or(0))
        }];
        env.received.store(0, Ordering::Relaxed);

        let attempt: Result<u64, FetchErr> = async {
            let mut file = tokio::fs::File::create(&path)
                .await
                .map_err(|e| FetchErr::Fatal(io_user_error(&e)))?;
            let rb = env.req.apply(env.client.get(url.clone()), &url);
            let sent = tokio::select! {
                biased;
                _ = env.cancel.cancelled() => return Err(FetchErr::Cancelled),
                r = tokio::time::timeout(env.stall_timeout, rb.send()) => r,
            };
            let mut resp = match sent {
                Err(_) => return Err(transient("no response (timed out)")),
                Ok(Err(e)) => return Err(transient(describe_reqwest(&e))),
                Ok(Ok(r)) => r,
            };
            let status = resp.status();
            if status.as_u16() == 401 && env.req.on_unauthorized(&resp) {
                return Err(FetchErr::Transient {
                    msg: "authenticating".into(),
                    limited: false,
                    retry_after: None,
                    immediate: true,
                });
            }
            if !status.is_success() {
                if is_limit_status(status) {
                    return Err(FetchErr::Transient {
                        msg: format!("server limited connections ({status})"),
                        limited: true,
                        retry_after: retry_after(&resp),
                        immediate: false,
                    });
                }
                return Err(match status_error(status) {
                    Some(e) => FetchErr::Fatal(e),
                    None => transient(format!("server error {status}")),
                });
            }
            let mut written = 0u64;
            loop {
                let chunk = tokio::select! {
                    biased;
                    _ = env.cancel.cancelled() => return Err(FetchErr::Cancelled),
                    c = tokio::time::timeout(env.stall_timeout, resp.chunk()) => c,
                };
                let bytes = match chunk {
                    Err(_) => return Err(transient("no data (stalled)")),
                    Ok(Err(e)) => return Err(transient(describe_reqwest(&e))),
                    Ok(Ok(None)) => break,
                    Ok(Ok(Some(b))) => b,
                };
                let n = bytes.len() as u64;
                env.dl_limiter.acquire(n).await;
                env.global_limiter.acquire(n).await;
                file.write_all(&bytes)
                    .await
                    .map_err(|e| FetchErr::Fatal(io_user_error(&e)))?;
                written += n;
                env.received.fetch_add(n, Ordering::Relaxed);
                {
                    let mut s = segs.lock().unwrap();
                    s[0].received = written;
                    s[0].written = written;
                    if total.is_none() {
                        s[0].end = written;
                    }
                }
            }
            if let Some(t) = total {
                if written < t {
                    return Err(transient("connection closed early"));
                }
            }
            file.flush()
                .await
                .map_err(|e| FetchErr::Fatal(io_user_error(&e)))?;
            file.sync_data()
                .await
                .map_err(|e| FetchErr::Fatal(io_user_error(&e)))?;
            Ok(written)
        }
        .await;
        drop(permits);
        segs.lock().unwrap()[0].active = false;

        match attempt {
            Ok(n) => return Ok(n),
            Err(FetchErr::Cancelled) => return Err(TransferError::Cancelled),
            Err(FetchErr::Fatal(e)) => return Err(TransferError::Fatal(e)),
            Err(FetchErr::Transient {
                msg,
                limited,
                retry_after,
                immediate,
            }) => {
                failures += 1;
                if failures > env.retry_attempts {
                    return Err(TransferError::Fatal(user_err(
                        ErrorCode::Network,
                        format!("Gave up after {} retries: {msg}", env.retry_attempts),
                    )));
                }
                if limited {
                    env.host.back_off();
                }
                if !immediate {
                    let delay = backoff(failures, &env.tuning, retry_after);
                    tokio::select! {
                        biased;
                        _ = env.cancel.cancelled() => return Err(TransferError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(v: Vec<Seg>) -> SegTable {
        Arc::new(Mutex::new(v))
    }

    #[test]
    fn plan_splits_evenly() {
        let p = plan(100 * 1024 * 1024, 8, 1024 * 1024);
        assert_eq!(p.len(), 8);
        assert_eq!(p[0].start, 0);
        assert_eq!(p.last().unwrap().end, 100 * 1024 * 1024);
        for w in p.windows(2) {
            assert_eq!(w[0].end, w[1].start);
        }
        assert_eq!(plan(1_500_000, 8, 1024 * 1024).len(), 1);
        assert_eq!(plan(3 * 1024 * 1024, 8, 1024 * 1024).len(), 3);
        assert!(plan(0, 8, 1).is_empty());
    }

    #[test]
    fn steals_half_of_the_busiest_segment() {
        let segs = table(plan(8 * 1024 * 1024, 2, 1024 * 1024));
        assert_eq!(next_work(&segs, 256 * 1024), Some(0));
        assert_eq!(next_work(&segs, 256 * 1024), Some(1));
        // Segment 0 finished; 1 has 4 MiB left.
        {
            let mut s = segs.lock().unwrap();
            s[0].received = s[0].end;
            s[0].written = s[0].end;
        }
        let i = next_work(&segs, 256 * 1024).unwrap();
        let s = segs.lock().unwrap();
        assert_eq!(i, 2);
        assert_eq!(s[1].end, s[2].start);
        assert_eq!(s[2].end, 8 * 1024 * 1024);
        assert_eq!(s[2].start, 4 * 1024 * 1024 + 2 * 1024 * 1024);
    }

    #[test]
    fn no_steal_when_little_is_left() {
        let segs = table(vec![Seg::new(0, 300 * 1024)]);
        assert_eq!(next_work(&segs, 256 * 1024), Some(0));
        assert_eq!(next_work(&segs, 256 * 1024), None);
    }

    #[test]
    fn backoff_grows_and_caps() {
        let t = Tuning::default();
        assert!(backoff(1, &t, None) <= Duration::from_millis(1250));
        assert!(backoff(20, &t, None) <= Duration::from_millis(37_500));
        assert!(backoff(1, &t, Some(Duration::from_secs(5))) >= Duration::from_secs(5));
    }
}
