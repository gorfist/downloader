//! Many downloads at once: the "start now" limit, and pausing or removing a
//! big selection quickly.

mod common;

use common::*;
use engine::shared::{AddRequest, DownloadId, DownloadState, MAIN_QUEUE_ID, StartMode};
use std::time::{Duration, Instant};
use test_server::TestServer;

/// Slow, large files, so nothing finishes during a test.
fn slow_url(server: &TestServer, name: &str) -> String {
    server.url(&format!("/f/{name}.bin?size={}&rate={}", 64 * MIB, 256 * 1024))
}

fn add_many(e: &engine::Engine, server: &TestServer, prefix: &str, n: usize) -> Vec<DownloadId> {
    (0..n)
        .map(|i| e.add(AddRequest::now(slow_url(server, &format!("{prefix}{i}")))).unwrap())
        .collect()
}

fn count(e: &engine::Engine, ids: &[DownloadId], state: DownloadState) -> usize {
    ids.iter().filter(|&&id| e.get(id).unwrap().state == state).count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn start_now_runs_a_few_at_a_time() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = open_engine(dir.path(), fast_tuning(), |s| s.max_concurrent_downloads = 3).await;
    let ids = add_many(&e, &server, "a", 40);

    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        assert!(e.active_count() <= 3, "{} running", e.active_count());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(e.active_count(), 3);
    assert_eq!(count(&e, &ids, DownloadState::Queued), 37);

    // Raising the limit lets more start right away.
    let mut s = e.settings();
    s.max_concurrent_downloads = 5;
    e.update_settings(s).unwrap();
    let start = Instant::now();
    while e.active_count() < 5 {
        assert!(start.elapsed() < Duration::from_secs(3), "limit raise not picked up");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    // A waiting download that is paused never starts.
    e.pause(ids[39]).await.unwrap();
    assert_eq!(e.get(ids[39]).unwrap().state, DownloadState::Paused);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_a_big_selection_is_fast_and_sticks() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = open_engine(dir.path(), fast_tuning(), |s| s.max_concurrent_downloads = 8).await;
    let ids = add_many(&e, &server, "p", 150);
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(e.active_count(), 8);

    let t = Instant::now();
    e.pause_many(&ids).await;
    let took = t.elapsed();
    assert!(took < Duration::from_secs(1), "pause took {took:?}");
    assert_eq!(e.active_count(), 0);

    // Nothing waiting starts afterwards.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(e.active_count(), 0);
    assert_eq!(count(&e, &ids, DownloadState::Paused), 150);

    // Resuming them goes through the limit again.
    e.start_many(&ids).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(e.active_count(), 8);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_all_stops_running_queues_too() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let mut queued = Vec::new();
    for i in 0..20 {
        let mut r = AddRequest::now(slow_url(&server, &format!("q{i}")));
        r.start = StartMode::Queue(MAIN_QUEUE_ID);
        queued.push(e.add(r).unwrap());
    }
    let loose = add_many(&e, &server, "n", 10);
    e.start_queue(MAIN_QUEUE_ID).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(e.active_count() > 3);

    let mut events = e.subscribe();
    let t = Instant::now();
    e.pause_all().await;
    assert!(t.elapsed() < Duration::from_secs(1), "pause all took {:?}", t.elapsed());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(e.active_count(), 0, "something kept running after Pause all");

    let queue = e.queues().unwrap().into_iter().find(|q| q.id == MAIN_QUEUE_ID).unwrap();
    assert!(!queue.running);
    // Queue items wait in the queue, in order; the rest are paused.
    assert_eq!(count(&e, &queued, DownloadState::Queued), 20);
    assert_eq!(count(&e, &loose, DownloadState::Paused), 10);
    while let Ok(ev) = events.try_recv() {
        assert!(
            !matches!(ev, engine::shared::EngineEvent::QueueFinished { .. }),
            "Pause all must not run the queue's when-done action"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pausing_every_queue_item_does_not_finish_the_queue() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let ids: Vec<_> = (0..6)
        .map(|i| {
            let mut r = AddRequest::now(slow_url(&server, &format!("f{i}")));
            r.start = StartMode::Queue(MAIN_QUEUE_ID);
            e.add(r).unwrap()
        })
        .collect();
    e.start_queue(MAIN_QUEUE_ID).unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut events = e.subscribe();
    e.pause_many(&ids).await;
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert_eq!(e.active_count(), 0);
    assert_eq!(count(&e, &ids, DownloadState::Paused), 6);
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(ev, engine::shared::EngineEvent::QueueFinished { .. }));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn removing_everything_is_fast() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let ids = add_many(&e, &server, "r", 120);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(e.active_count() > 0);

    let t = Instant::now();
    e.remove_many(&ids, false).await.unwrap();
    assert!(t.elapsed() < Duration::from_secs(2), "remove took {:?}", t.elapsed());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(e.active_count(), 0);
    assert!(e.list().unwrap().is_empty());
    // No .part files left behind.
    let leftovers: Vec<_> = walk(&dir.path().join("dl"));
    assert!(leftovers.iter().all(|p| !p.ends_with(".part")), "{leftovers:?}");
}

fn walk(dir: &std::path::Path) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p.to_string_lossy().into_owned());
            }
        }
    }
    out
}
