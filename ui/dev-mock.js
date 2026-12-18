// Browser-only stand-in for the Tauri bridge, so the UI can be previewed with
// `trunk serve` in a normal browser. Inside the app, Tauri injects the real
// `window.__TAURI__` before this runs, and this file does nothing.
(function () {
  if (window.__TAURI__) return;
  const MB = 1024 * 1024;
  const now = Math.floor(Date.now() / 1000);
  const base = {
    kind: "http", dest_dir: "/Users/demo/Downloads/Other", error: null, category: "Other",
    queue_id: null, queue_pos: 0, max_connections: 8, speed_limit: null, resumable: true,
    checksum: null, completed_at: null,
  };
  const downloads = [
    { ...base, id: 1, url: "https://releases.example.org/ubuntu-24.04-desktop-amd64.iso", file_name: "ubuntu-24.04-desktop-amd64.iso", dest_dir: "/Users/demo/Downloads/Archives", category: "Archives", total: 5900 * MB, downloaded: 2300 * MB, state: "downloading", created_at: now - 600 },
    { ...base, id: 2, url: "https://cdn.example.com/video/talk.mp4", file_name: "Conference talk.mp4", dest_dir: "/Users/demo/Downloads/Video", category: "Video", total: 840 * MB, downloaded: 840 * MB, state: "completed", created_at: now - 90000, completed_at: now - 86000 },
    { ...base, id: 3, url: "https://files.example.net/dataset.zip", file_name: "dataset.zip", dest_dir: "/Users/demo/Downloads/Archives", category: "Archives", total: 12 * 1024 * MB, downloaded: 3 * 1024 * MB, state: "paused", created_at: now - 3000 },
    { ...base, id: 4, url: "https://expired.example.com/build.dmg?token=abc", file_name: "Build.dmg", dest_dir: "/Users/demo/Downloads/Programs", category: "Programs", total: 210 * MB, downloaded: 90 * MB, state: "failed", error: { code: "forbidden", message: "The server refused access (403). The link may have expired: use Refresh address." }, created_at: now - 7200 },
    { ...base, id: 5, url: "https://example.org/report.pdf", file_name: "report.pdf", dest_dir: "/Users/demo/Downloads/Documents", category: "Documents", total: 4 * MB, downloaded: 0, state: "queued", queue_id: 1, queue_pos: 1, created_at: now - 100 },
  ];
  const queues = [
    { id: 1, name: "Main queue", max_concurrent: 3, schedule: null, on_complete: "nothing", running: false },
    { id: 2, name: "Night", max_concurrent: 2, schedule: { start: "01:00", stop: "07:00", days: [] }, on_complete: "shutdown", running: true },
  ];
  const listeners = {};
  let done = 2300 * MB;
  setInterval(() => {
    done = Math.floor(Math.min(done + 4.2 * MB, 5900 * MB));
    const total = 5900 * MB;
    const segs = [];
    for (let i = 0; i < 8; i++) {
      const start = Math.floor((total / 8) * i), end = Math.floor((total / 8) * (i + 1));
      const frac = Math.min(1, (done / total) * (0.7 + 0.08 * i));
      segs.push({ start, end, done: Math.floor((end - start) * frac), active: frac < 1 });
    }
    const p = [{ id: 1, state: "downloading", downloaded: done, total, speed: 21 * MB, eta_secs: Math.floor((total - done) / (21 * MB)), connections: 8, host_limit: null, segments: segs }];
    (listeners["progress"] || []).forEach((h) => h({ payload: p }));
  }, 200);
  const responses = {
    list_downloads: () => downloads,
    list_queues: () => queues,
    get_settings: () => ({}),
    app_info: () => ({ version: "0.1.0", data_dir: "/Users/demo/Library/Application Support/dev.downloader.desktop", log_dir: "/Users/demo/Library/Application Support/dev.downloader.desktop/logs", default_download_dir: "/Users/demo/Downloads", platform: "macos" }),
    clipboard_urls: () => [],
    find_by_url: () => null,
    probe: (a) => ({ final_url: a.spec.url, file_name: a.spec.url.split("/").pop() || "download", total: 734 * MB, resumable: true, content_type: "application/zip", etag: null, last_modified: null, category: "Archives", dest_dir: "/Users/demo/Downloads/Archives", looks_like_page: false }),
    media_tools: () => ({ ytdlp: "/opt/homebrew/bin/yt-dlp", ytdlp_version: "2026.11.23", ffmpeg: "/opt/homebrew/bin/ffmpeg", ffmpeg_version: "9.0.2", js_runtime: "/opt/homebrew/bin/deno" }),
    pending_update: () => null,
    check_update: () => ({ version: "0.2.0", current_version: "0.1.0", notes: "Automatic updates.\nFaster resume." }),
    install_update: () => false,
    media_extract: (a) => ({ page_url: a.url, title: "A sample video", thumbnail: null, duration_secs: 754, uploader: "Some channel", formats: [], playlist: null }),
  };
  window.__TAURI__ = {
    core: {
      invoke: (cmd, args) => new Promise((resolve) => setTimeout(() => resolve(responses[cmd] ? responses[cmd](args || {}) : null), 30)),
    },
    event: {
      listen: (name, handler) => { (listeners[name] = listeners[name] || []).push(handler); return Promise.resolve(() => {}); },
    },
  };
})();
