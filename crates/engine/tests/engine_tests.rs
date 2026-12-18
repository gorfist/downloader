//! Engine acceptance tests against the local test server (PRD §3, §10).

mod common;

use common::*;
use engine::shared::{
    AddRequest, Credentials, DownloadState, ErrorCode, ProxyKind, ProxyMode, StartMode,
};
use std::time::{Duration, Instant};
use test_server::{Socks5Proxy, TestServer};

/// US-1: on a server that throttles each connection, 8 connections reach at
/// least 80 % of 8x the single-connection speed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us1_multi_connection_speedup() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 96 * MIB;
    let per_conn = 2 * MIB;
    let url = server.url(&format!("/f/big.bin?size={size}&rate={per_conn}"));

    let start = Instant::now();
    let id = add_now(&e, &url);
    let s = wait_done(&e, id, Duration::from_secs(60)).await;
    let secs = start.elapsed().as_secs_f64();
    let speed = size as f64 / secs;
    let ideal = 8.0 * per_conn as f64;
    println!(
        "96 MiB in {secs:.2}s = {:.1} MiB/s ({:.0}% of ideal)",
        speed / MIB as f64,
        100.0 * speed / ideal
    );
    assert!(speed >= 0.8 * ideal, "too slow: {:.0}% of ideal", 100.0 * speed / ideal);
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("big.bin", size));
    let stats = server.state.stats();
    assert!(stats.max_concurrent_by_name["big.bin"] >= 8);
    assert_eq!(s.file_name, "big.bin");
    assert_eq!(s.category, "Other");
    assert_eq!(s.resumable, Some(true));
}

/// US-2: pause, quit, reopen, resume: continues where it stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us2_pause_quit_reopen_resume() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let size = 16 * MIB;
    let url = server.url(&format!("/f/resume.zip?size={size}&rate={}", MIB));

    let e = engine(dir.path()).await;
    let id = add_now(&e, &url);
    wait_progress(&e, id, size * 4 / 10, Duration::from_secs(20)).await;
    e.pause(id).await.unwrap();
    let paused = e.get(id).unwrap();
    assert_eq!(paused.state, DownloadState::Paused);
    assert!(paused.downloaded >= size * 4 / 10, "{}", paused.downloaded);
    assert!(part_of(&paused).exists());
    e.shutdown().await;
    drop(e);

    let e = engine(dir.path()).await;
    let reopened = e.get(id).unwrap();
    assert_eq!(reopened.state, DownloadState::Paused);
    assert_eq!(reopened.downloaded, paused.downloaded);
    let sent_before = server.state.stats().bytes_sent;
    e.start(id).unwrap();
    let s = wait_done(&e, id, Duration::from_secs(30)).await;
    let resent = server.state.stats().bytes_sent - sent_before;
    assert!(
        resent <= size - paused.downloaded + MIB,
        "resume re-downloaded too much: {resent} bytes"
    );
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("resume.zip", size));
    assert!(!part_of(&s).exists());
    assert_eq!(s.category, "Archives");
    assert!(s.dest_dir.ends_with("Archives"));
}

/// US-4: a server without range support still works, with one connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us4_no_range_support_single_connection() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 3 * MIB;
    let id = add_now(&e, &server.url(&format!("/f/plain.bin?size={size}&noranges=1")));
    let s = wait_done(&e, id, Duration::from_secs(20)).await;
    assert_eq!(s.resumable, Some(false));
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("plain.bin", size));
    assert_eq!(server.state.stats().max_concurrent_by_name["plain.bin"], 1);
}

/// US-5: the file changes while paused: detected, no bytes mixed in.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us5_file_changed_is_detected() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 16 * MIB;
    let id = add_now(&e, &server.url(&format!("/f/changing.bin?size={size}&rate={}", MIB)));
    wait_progress(&e, id, size / 4, Duration::from_secs(20)).await;
    e.pause(id).await.unwrap();
    let paused = e.get(id).unwrap();
    let before = sha256_file(&part_of(&paused));

    server.state.bump("changing.bin");
    e.start(id).unwrap();
    let s = wait_until(&e, id, Duration::from_secs(10), |s| s.state == DownloadState::Failed).await;
    assert_eq!(s.error.as_ref().unwrap().code, ErrorCode::FileChanged);
    assert_eq!(sha256_file(&part_of(&s)), before, "no new bytes may be written");

    // Restarting downloads the new version.
    e.restart(id).await.unwrap();
    let s = wait_done(&e, id, Duration::from_secs(30)).await;
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("changing.bin", size));
}

/// US-6: an expired link is replaced and progress is kept.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us6_refresh_address_keeps_progress() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 16 * MIB;
    let url_a = server.url(&format!("/f/expiring.iso?size={size}&rate={}&token=a", MIB));
    let url_b = server.url(&format!("/f/expiring.iso?size={size}&token=b"));
    let id = add_now(&e, &url_a);
    wait_progress(&e, id, size / 4, Duration::from_secs(20)).await;
    e.pause(id).await.unwrap();
    let paused = e.get(id).unwrap().downloaded;

    server.state.forbid("a");
    e.start(id).unwrap();
    let s = wait_until(&e, id, Duration::from_secs(10), |s| s.state == DownloadState::Failed).await;
    assert_eq!(s.error.unwrap().code, ErrorCode::Forbidden);

    // A link to a different file is refused.
    let other = server.url("/f/other.iso?size=1234");
    assert!(e.refresh_address(id, &other).await.is_err());

    let sent_before = server.state.stats().bytes_sent;
    e.refresh_address(id, &url_b).await.unwrap();
    let s = wait_done(&e, id, Duration::from_secs(30)).await;
    let resent = server.state.stats().bytes_sent - sent_before;
    assert!(resent <= size - paused + MIB, "re-downloaded {resent} bytes");
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("expiring.iso", size));
    assert_eq!(s.url, url_b);
}

/// US-8: the global limit caps the total across downloads within ±5 %.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us8_global_speed_limit() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let limit = 2 * MIB;
    let e = open_engine(dir.path(), fast_tuning(), |s| s.global_speed_limit = Some(limit)).await;
    let ids: Vec<_> = (0..3)
        .map(|i| add_now(&e, &server.url(&format!("/f/lim{i}.bin?size={}", 32 * MIB))))
        .collect();
    let total = |e: &engine::Engine| ids.iter().map(|&id| live_downloaded(e, id)).sum::<u64>();
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (t0, b0) = (Instant::now(), total(&e));
    tokio::time::sleep(Duration::from_secs(10)).await;
    let rate = (total(&e) - b0) as f64 / t0.elapsed().as_secs_f64();
    println!("limited rate: {:.3} MiB/s", rate / MIB as f64);
    assert!(
        (rate - limit as f64).abs() <= 0.05 * limit as f64,
        "rate {rate:.0} not within 5% of {limit}"
    );
    e.shutdown().await;
}

/// US-14: per-host connection cap across many downloads.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us14_per_host_cap() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 4 * MIB;
    let ids: Vec<_> = (0..10)
        .map(|i| add_now(&e, &server.url(&format!("/f/many{i}.bin?size={size}&rate={}", MIB / 2))))
        .collect();
    // Count the connections the engine has open (client side), sampled often.
    let start = Instant::now();
    let mut max_open = 0u32;
    while ids.iter().any(|&id| !e.get(id).unwrap().state.eq(&DownloadState::Completed)) {
        let open: u32 = e.progress().iter().map(|p| p.connections).sum();
        max_open = max_open.max(open);
        assert!(start.elapsed() < Duration::from_secs(60), "timed out");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    let stats = server.state.stats();
    println!(
        "max open connections: engine {max_open}, server saw {} (server notices closed connections late)",
        stats.max_concurrent
    );
    assert!(max_open <= 16, "engine opened {max_open} connections");
    assert!(max_open >= 12, "should use the cap: {max_open}");
    // The server's count lags by a few because it only notices a closed
    // connection on its next write; it must still be close to the cap.
    assert!(stats.max_concurrent <= 20, "{}", stats.max_concurrent);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn retries_dropped_connections() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 8 * MIB;
    let id = add_now(&e, &server.url(&format!("/f/flaky.bin?size={size}&drop_every={}", MIB)));
    let s = wait_done(&e, id, Duration::from_secs(30)).await;
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("flaky.bin", size));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn recovers_from_stalled_connections() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = open_engine(dir.path(), fast_tuning(), |s| s.stall_timeout_secs = 1).await;
    let size = 8 * MIB;
    let start = Instant::now();
    let id = add_now(
        &e,
        &server.url(&format!("/f/stall.bin?size={size}&stall_at={}&stall_ms=20000", MIB)),
    );
    let s = wait_done(&e, id, Duration::from_secs(15)).await;
    assert!(start.elapsed() < Duration::from_secs(15));
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("stall.bin", size));
}

/// ENG-15: 503 when too many connections: back off and still finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn backs_off_when_server_limits_connections() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 8 * MIB;
    let id = add_now(
        &e,
        &server.url(&format!("/f/limited.bin?size={size}&max_conn=3&rate={}", 2 * MIB)),
    );
    let mut saw_limit = None;
    let start = Instant::now();
    loop {
        if let Some(p) = e.progress().into_iter().find(|p| p.id == id) {
            saw_limit = saw_limit.or(p.host_limit);
        }
        let s = e.get(id).unwrap();
        if matches!(s.state, DownloadState::Completed | DownloadState::Failed) {
            assert_eq!(s.state, DownloadState::Completed, "{:?}", s.error);
            assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("limited.bin", size));
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(30), "timed out");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(server.state.stats().limited > 0);
    assert!(saw_limit.is_some_and(|l| l <= 8), "host limit should drop: {saw_limit:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn basic_and_digest_auth() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    for kind in ["basic", "digest"] {
        let size = 3 * MIB;
        let url = server.url(&format!("/f/{kind}.bin?size={size}&auth={kind}"));
        // Without credentials: fails with AuthRequired.
        let id = add_now(&e, &url);
        let s = wait_until(&e, id, Duration::from_secs(10), |s| s.state == DownloadState::Failed).await;
        assert_eq!(s.error.unwrap().code, ErrorCode::AuthRequired, "{kind}");
        e.remove(id, false).await.unwrap();

        let mut req = AddRequest::now(&url);
        req.request.credentials = Some(Credentials {
            username: "user".into(),
            password: "pass".into(),
        });
        let id = e.add(req).unwrap();
        let s = wait_done(&e, id, Duration::from_secs(20)).await;
        assert_eq!(sha256_file(&path_of(&s)), server.state.sha256(&format!("{kind}.bin"), size));
    }
    // The password never reaches the database.
    let db = std::fs::read(dir.path().join("data/downloader.db")).unwrap();
    assert!(!db.windows(4).any(|w| w == b"pass"), "password leaked into the database");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unknown_size_and_empty_files() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 3 * MIB + 17;
    let id = add_now(&e, &server.url(&format!("/f/chunked.bin?size={size}&chunked=1")));
    let s = wait_done(&e, id, Duration::from_secs(20)).await;
    assert_eq!(s.total, Some(size));
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("chunked.bin", size));

    let id = add_now(&e, &server.url("/f/empty.txt?size=0"));
    let s = wait_done(&e, id, Duration::from_secs(10)).await;
    assert_eq!(std::fs::metadata(path_of(&s)).unwrap().len(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn names_redirects_categories_and_collisions() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;

    // Content-Disposition with a unicode name and a redirect.
    let id = add_now(&e, &server.url("/redirect/x?size=2048&cd=r%C3%A9sum%C3%A9%20CON.pdf"));
    let s = wait_done(&e, id, Duration::from_secs(10)).await;
    assert_eq!(s.file_name, "résumé CON.pdf");
    assert_eq!(s.category, "Documents");

    // Windows-reserved name from the URL.
    let id = add_now(&e, &server.url("/f/con.txt?size=10"));
    let s = wait_done(&e, id, Duration::from_secs(10)).await;
    assert_eq!(s.file_name, "_con.txt");

    // Same name twice: auto-renamed.
    let a = add_now(&e, &server.url("/f/same.zip?size=100"));
    let a = wait_done(&e, a, Duration::from_secs(10)).await;
    let b = add_now(&e, &server.url("/f/same.zip?size=100"));
    let b = wait_done(&e, b, Duration::from_secs(10)).await;
    assert_eq!(a.file_name, "same.zip");
    assert_eq!(b.file_name, "same (1).zip");

    // Probe for the Add dialog.
    let p = e
        .probe(engine::shared::RequestSpec::new(server.url("/f/probe.mkv?size=5000")))
        .await
        .unwrap();
    assert_eq!(p.file_name, "probe.mkv");
    assert_eq!(p.total, Some(5000));
    assert!(p.resumable);
    assert_eq!(p.category, "Video");
    let page = e
        .probe(engine::shared::RequestSpec::new(server.url("/page")))
        .await
        .unwrap();
    assert!(page.looks_like_page);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn checksum_verification() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 2 * MIB;
    let sha = server.state.sha256("sum.bin", size);
    let mut ok = AddRequest::now(server.url(&format!("/f/sum.bin?size={size}")));
    ok.checksum = Some(format!("sha256:{sha}"));
    let id = e.add(ok).unwrap();
    wait_done(&e, id, Duration::from_secs(10)).await;

    let mut bad = AddRequest::now(server.url(&format!("/f/sum.bin?size={size}")));
    bad.checksum = Some(format!("sha256:{}", "0".repeat(64)));
    let id = e.add(bad).unwrap();
    let s = wait_until(&e, id, Duration::from_secs(10), |s| s.state == DownloadState::Failed).await;
    assert_eq!(s.error.unwrap().code, ErrorCode::ChecksumMismatch);
}

/// US-12: with a SOCKS5 proxy every connection goes through it. The URL's
/// host doesn't resolve, so a request that skipped the proxy would fail.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn us12_socks5_proxy() {
    let server = TestServer::start().await;
    let proxy = Socks5Proxy::start(server.addr).await;
    let dir = tempfile::tempdir().unwrap();
    let e = open_engine(dir.path(), fast_tuning(), |s| {
        s.proxy.mode = ProxyMode::Manual;
        s.proxy.kind = ProxyKind::Socks5;
        s.proxy.host = "127.0.0.1".into();
        s.proxy.port = proxy.addr.port();
    })
    .await;
    let size = 8 * MIB;
    let url = format!(
        "http://downloader-test.invalid:{}/f/proxied.bin?size={size}",
        server.addr.port()
    );
    let id = add_now(&e, &url);
    let s = wait_done(&e, id, Duration::from_secs(20)).await;
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("proxied.bin", size));
    let hosts = proxy.requested_hosts.lock().unwrap().clone();
    assert!(hosts.len() >= 2, "probe + segments via proxy: {hosts:?}");
    assert!(hosts.iter().all(|h| h == "downloader-test.invalid"));
}

/// Q-1: a queue runs at most `max_concurrent` items and reports when done.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_runs_with_limit_and_finishes() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let mut events = e.subscribe();
    let q = e.create_queue("Night", 2).unwrap();
    let mut queue = e.queues().unwrap().into_iter().find(|x| x.id == q).unwrap();
    queue.on_complete = engine::shared::OnComplete::Notify;
    e.update_queue(&queue).unwrap();

    let ids: Vec<_> = (0..4)
        .map(|i| {
            let mut r = AddRequest::now(server.url(&format!("/f/q{i}.bin?size={}&rate={}", 2 * MIB, 2 * MIB)));
            r.start = StartMode::Queue(q);
            e.add(r).unwrap()
        })
        .collect();
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(e.active_count(), 0, "queue not started yet");

    e.start_queue(q).unwrap();
    let start = Instant::now();
    let mut max_active = 0;
    while ids.iter().any(|&id| e.get(id).unwrap().state != DownloadState::Completed) {
        max_active = max_active.max(e.active_count());
        assert!(start.elapsed() < Duration::from_secs(30), "queue timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(max_active, 2);
    let finished = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(engine::shared::EngineEvent::QueueFinished { queue_id, action, .. }) =
                events.recv().await
            {
                return (queue_id, action);
            }
        }
    })
    .await
    .expect("QueueFinished event");
    assert_eq!(finished, (q, engine::shared::OnComplete::Notify));
    assert!(!e.queues().unwrap().iter().find(|x| x.id == q).unwrap().running);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_deletes_part_file_and_per_download_limit() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let mut r = AddRequest::now(server.url(&format!("/f/slow.bin?size={}", 32 * MIB)));
    r.speed_limit = Some(MIB);
    let id = e.add(r).unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let got = live_downloaded(&e, id);
    assert!(got <= 4 * MIB, "per-download limit ignored: {got}");
    let s = e.get(id).unwrap();
    assert!(part_of(&s).exists());
    e.remove(id, true).await.unwrap();
    assert!(!part_of(&s).exists());
    assert!(e.get(id).is_err());
}

/// The desktop shell calls the API from threads outside the tokio runtime
/// (Tauri's sync commands run on the main thread). That must not panic.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn api_works_from_threads_outside_the_runtime() {
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let url = server.url("/f/thread.bin?size=2000000");
    let e2 = e.clone();
    let id = std::thread::spawn(move || {
        let mut r = AddRequest::now(url);
        r.start = StartMode::Paused;
        let id = e2.add(r).unwrap();
        e2.start(id).unwrap();
        id
    })
    .join()
    .expect("no panic outside the runtime");
    let s = wait_done(&e, id, Duration::from_secs(10)).await;
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("thread.bin", 2_000_000));
}
