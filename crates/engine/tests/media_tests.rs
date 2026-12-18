//! Media path (§4.9) against the local test server, using yt-dlp's generic
//! extractor. Skipped when yt-dlp isn't installed.

mod common;

use common::*;
use engine::shared::{AddRequest, DownloadKind, MediaSelection};
use std::time::Duration;
use test_server::TestServer;

fn have_ytdlp() -> bool {
    ["/opt/homebrew/bin/yt-dlp", "/usr/local/bin/yt-dlp", "/usr/bin/yt-dlp"]
        .iter()
        .any(|p| std::path::Path::new(p).exists())
        || std::process::Command::new("yt-dlp").arg("--version").output().is_ok()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_extract_and_download_through_the_engine() {
    if !have_ytdlp() {
        eprintln!("yt-dlp not installed; skipping");
        return;
    }
    let server = TestServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let size = 8 * MIB;
    let page = server.url(&format!("/f/clip.mp4?size={size}&ctype=video/mp4&rate={}", 2 * MIB));

    let info = e.media_extract(&page).await.expect("extract");
    assert!(!info.formats.is_empty() || info.title.contains("clip"), "{info:?}");

    let mut req = AddRequest::now(&page);
    req.media = Some(MediaSelection {
        page_url: page.clone(),
        format: "best".into(),
        title: info.title.clone(),
    });
    let id = e.add(req).unwrap();
    let s = wait_done(&e, id, Duration::from_secs(60)).await;
    assert_eq!(s.kind, DownloadKind::Media);
    assert_eq!(s.category, "Video");
    assert!(s.file_name.ends_with(".mp4"), "{}", s.file_name);
    assert_eq!(sha256_file(&path_of(&s)), server.state.sha256("clip.mp4", size));
    // Our segmented engine did the transfer, not yt-dlp: several connections.
    let stats = server.state.stats();
    assert!(
        stats.max_concurrent_by_name["clip.mp4"] >= 4,
        "expected a multi-connection transfer, saw {}",
        stats.max_concurrent_by_name["clip.mp4"]
    );
    // No leftovers.
    let leftovers: Vec<_> = std::fs::read_dir(&s.dest_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".part"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn media_tools_are_found() {
    if !have_ytdlp() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let e = engine(dir.path()).await;
    let t = e.media_tools().await;
    assert!(t.ytdlp.is_some());
    assert!(t.ytdlp_version.is_some(), "{t:?}");
}
