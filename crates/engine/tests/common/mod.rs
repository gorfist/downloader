#![allow(dead_code)]

use engine::{
    Engine, EngineConfig, Tuning,
    shared::{AddRequest, DownloadId, DownloadState, DownloadSummary, Settings},
};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub const MIB: u64 = 1024 * 1024;

pub fn fast_tuning() -> Tuning {
    Tuning {
        backoff_base: Duration::from_millis(50),
        backoff_max: Duration::from_millis(500),
        checkpoint_every: Duration::from_millis(500),
        free_space_margin: 0,
        sample_every: Duration::from_millis(250),
        ..Tuning::default()
    }
}

pub async fn open_engine(dir: &Path, tuning: Tuning, edit: impl FnOnce(&mut Settings)) -> Engine {
    let mut cfg = EngineConfig::new(dir.join("data"));
    cfg.default_download_dir = Some(dir.join("dl"));
    cfg.tuning = tuning;
    let e = Engine::open(cfg).await.expect("open engine");
    let mut s = e.settings();
    s.origin_markers = false;
    s.stall_timeout_secs = 3;
    edit(&mut s);
    e.update_settings(s).unwrap();
    e
}

pub async fn engine(dir: &Path) -> Engine {
    open_engine(dir, fast_tuning(), |_| {}).await
}

pub fn add_now(e: &Engine, url: &str) -> DownloadId {
    e.add(AddRequest::now(url)).expect("add")
}

pub async fn wait_until(
    e: &Engine,
    id: DownloadId,
    timeout: Duration,
    mut pred: impl FnMut(&DownloadSummary) -> bool,
) -> DownloadSummary {
    let start = Instant::now();
    loop {
        let s = e.get(id).expect("get");
        if pred(&s) {
            return s;
        }
        if start.elapsed() > timeout {
            panic!("timed out waiting; last state: {s:#?}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub async fn wait_done(e: &Engine, id: DownloadId, timeout: Duration) -> DownloadSummary {
    let s = wait_until(e, id, timeout, |s| {
        matches!(s.state, DownloadState::Completed | DownloadState::Failed)
    })
    .await;
    assert_eq!(
        s.state,
        DownloadState::Completed,
        "download failed: {:?}",
        s.error
    );
    s
}

/// Live bytes received for a running download (falls back to the stored count).
pub fn live_downloaded(e: &Engine, id: DownloadId) -> u64 {
    e.progress()
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.downloaded)
        .unwrap_or_else(|| e.get(id).map(|s| s.downloaded).unwrap_or(0))
}

pub async fn wait_progress(e: &Engine, id: DownloadId, at_least: u64, timeout: Duration) {
    let start = Instant::now();
    while live_downloaded(e, id) < at_least {
        if start.elapsed() > timeout {
            panic!(
                "timed out waiting for {at_least} bytes; have {} ({:?})",
                live_downloaded(e, id),
                e.get(id).ok().map(|s| (s.state, s.error))
            );
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub fn sha256_file(p: &Path) -> String {
    let mut h = Sha256::new();
    h.update(std::fs::read(p).expect("read file"));
    hex::encode(h.finalize())
}

pub fn path_of(s: &DownloadSummary) -> PathBuf {
    PathBuf::from(&s.dest_dir).join(&s.file_name)
}

pub fn part_of(s: &DownloadSummary) -> PathBuf {
    PathBuf::from(format!("{}.part", path_of(s).display()))
}
