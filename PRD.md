# PRD: Downloader, a cross-platform download manager in Rust

| | |
|---|---|
| **Status** | Draft v0.1 |
| **Date** | 2026-12-18 |
| **Working title** | Downloader (final name TBD) |
| **Audience** | Personal use, unsigned builds |
| **Platforms** | macOS (Apple Silicon + Intel), Windows 10/11 x64 |

---

## 1. Summary

Downloader is a desktop download manager for macOS and Windows. It is written in Rust from the download engine to the UI. Its main job is to **download files faster than a browser does**. It opens several connections to the server at once ("segmented" or "multi-connection" downloading), and it keeps every download resumable through pauses, network drops, app restarts and crashes.

Around that engine it provides the basics of a download manager. That means a download list, queues and a scheduler, a speed limiter, file-type categories, proxy and site-login support, and clipboard capture. It can also download video and audio from media sites through `yt-dlp`.

### 1.1 Goals

1. **Faster downloads.** Split each file across up to 32 parallel connections. Keep every connection busy until the file finishes (adaptive segmentation).
2. **Downloads that don't get lost.** Pause, resume, quit, crash or lose power, and the download continues from where it stopped, without corrupt bytes.
3. **The basic controls of a download manager.** Queues, a scheduler, speed limits, categories, a proxy and authentication.
4. **One codebase for two OSes.** The same Rust code builds a `.dmg` for macOS and an installer for Windows.
5. **Light on resources.** A small installer, low memory use, no background services when the app is closed.

### 1.2 Decision log

These decisions were made during PRD scoping on 2026-12-18. Later design choices should trace back to them.

| # | Question | Decision |
|---|---|---|
| D1 | GUI approach | **Tauri 2**: Rust backend, UI in the system webview |
| D2 | UI layer language | **Leptos** (Rust compiled to WebAssembly), so the whole project is Rust |
| D3 | Protocols in v1 | **HTTP/HTTPS** (segmented) and **video sites via yt-dlp** |
| D4 | How downloads get in | **Paste URL / drag-and-drop** and **clipboard monitoring** (no browser extension in v1) |
| D5 | Audience and shipping | **Personal use, unsigned** `.dmg` and Windows installer; the user accepts OS warnings |
| D6 | v1 features | **Queue + scheduler**, **speed limiter**, **file-type categories**, **proxy + site login** |
| D7 | Acceleration strategy | **Adaptive**: 8 connections by default (user can set 1–32), rebalance work when a segment finishes, back off if the server refuses |
| D8 | PRD location | `PRD.md` in the project root |

### 1.3 Non-goals (v1)

| Item | Status | Why |
|---|---|---|
| BitTorrent / magnet links | Out of scope | Different protocol and engine; large scope increase |
| FTP / SFTP | Deferred (P2) | Not selected for v1; the engine design leaves room for it |
| Browser extension (Chrome/Firefox/Edge) | Deferred (P2) | Not selected for v1; clipboard capture covers the main need |
| Apple notarization, Windows code signing | Out of scope | Personal use (D5) |
| Auto-update of the app itself | Deferred (P2) | Personal use; manual reinstall is fine |
| Multi-user, accounts, cloud sync | Out of scope | Single-user desktop app |
| Linux builds | Not targeted | Nothing should prevent them, but they aren't tested |
| Mobile | Out of scope | — |
| Download sites' DRM-protected media | Out of scope | Not supported by yt-dlp either |

---

## 2. What "faster" means

This section sets expectations for the core feature.

A single HTTP connection is often slower than the line it runs on. There are three common reasons:

- **Per-connection throttling.** Many servers and CDNs cap each connection's speed (for example 1 MB/s per connection).
- **Latency and TCP windows.** On long-distance or high-latency links, one TCP connection can't fill a fast line.
- **Packet loss.** Loss slows down one connection a lot. Several connections recover from it in parallel.

Opening N connections to different byte ranges of the same file works around all three. **It cannot make a download faster than the internet line itself.** If one connection already fills the line, more connections add nothing. Too many connections can also get a client throttled or banned by the server. So the engine:

- opens up to N connections per file (8 by default),
- stops adding connections when they no longer raise total throughput (P1),
- caps connections per host and globally, and
- backs off when the server pushes back (HTTP 429/503, refused connections).

**Success metric (relative, measured on the local test server, §10.2):** On a server throttled to 1 MB/s per connection, a 200 MB download with default settings averages **≥ 6.5 MB/s** (≥ 80 % of the 8× ideal). On an unthrottled server, multi-connection is **never more than 5 % slower** than a single connection.

"Increasing instances of download" maps to two settings:

- **Connections per download.** Parallel byte ranges of one file (default 8, range 1–32).
- **Simultaneous downloads.** How many files download at once (default 3).

---

## 3. Users and user stories

**Primary user:** the owner of this project, on a Mac and on a Windows PC. They download large files (installers, ISOs, archives, videos) and want them faster and more reliably than the browser delivers them.

Each story has an acceptance criterion that a test can check. §10 explains how.

| ID | Story | Acceptance criterion |
|---|---|---|
| US-1 | I paste a URL and the file downloads faster than in my browser. | On the test server throttled to 1 MB/s per connection, a 200 MB file averages ≥ 6.5 MB/s with defaults. The SHA-256 of the file matches the source. |
| US-2 | I pause a download, quit the app, reopen it and resume. | Resume continues from the paused offset (loses ≤ 2 s of progress). The final SHA-256 matches. |
| US-3 | The app crashes or my Mac loses power mid-download. Nothing is corrupted. | `kill -9` the app at 20 random points during one download, relaunching each time. Once a checkpoint exists, every relaunch resumes from it (never from 0), and the final SHA-256 matches. |
| US-4 | A server doesn't support resuming. The download still works. | Server without `Accept-Ranges`: the app uses 1 connection, the UI shows "Resume not supported", and the download completes. |
| US-5 | The file changed on the server while my download was paused. The app doesn't mix old and new bytes. | The ETag changes between pause and resume. The app detects it, writes no new bytes into the old file, and asks: "Restart from the beginning?" |
| US-6 | My download link expired. I give the app a fresh link and keep my progress. | Resume returns 403. The user picks "Refresh address" and pastes a new URL for the same file (same size and ETag if present). The download continues from the existing progress. |
| US-7 | I schedule a queue to download overnight and shut down the computer when done. | Queue with 5 items, start 01:00, max 2 at once, "Shut down when done". At 01:00 two downloads start. All 5 finish. A 60-second cancellable countdown appears, then the computer shuts down. |
| US-8 | I limit total download speed so my video calls aren't affected. | Global limit 2 MB/s with 3 active downloads: total throughput averaged over 10 s is within ±5 % of 2 MB/s. |
| US-9 | Downloads are sorted into folders by type. | A `.zip` URL saves to `~/Downloads/Archives/` by default. A `.mp4` saves to `~/Downloads/Video/`. |
| US-10 | When I copy a download link, the app offers to download it. | Copying a link to a `.mp4` shows a prompt within 2 s. Copying plain text or a non-matching URL shows nothing. |
| US-11 | I can download from a site that needs a login. | A URL behind HTTP Basic auth returns 401. The app asks for credentials, offers to save them and completes. The password isn't in the database or the logs (checked with `grep`). |
| US-12 | All traffic goes through my proxy when I set one. | With a SOCKS5 proxy configured, the test proxy logs every engine connection (including yt-dlp's, MED-9). The test server rejects any request that lacks a marker header the test proxy adds, so a request that skipped the proxy fails the test. |
| US-13 | I paste a YouTube link and get the video in the quality I choose. | The format list appears within 10 s. Choosing 1080p downloads the video and audio streams and merges them into one playable file. |
| US-14 | The app doesn't hammer a single server. | Queue 10 files from one host with defaults: there are never more than 16 open connections to that host. |
| US-15 | I can install it on Windows without admin rights. | On a clean Windows 11 VM, after SmartScreen "More info → Run anyway", the installer runs per-user without admin and the app starts. |

---

## 4. Functional requirements

**Priorities:** **P0** must ship in v1. **P1** should ship in v1. **P2** comes later.

### 4.1 Adding downloads

| ID | Requirement | Pri |
|---|---|---|
| ADD-1 | **Add URL dialog** (Cmd/Ctrl+N). URL field pre-filled from the clipboard if it holds a URL. | P0 |
| ADD-2 | After a URL is entered, **probe** it (§4.2.1) and show the detected file name, size, type and whether resume is supported, before the user confirms. | P0 |
| ADD-3 | The dialog lets the user change the file name, category, save folder and connection count, and choose **Start now** or **Add to queue ▸ [queue]**. | P0 |
| ADD-4 | An expandable **Advanced** section holds custom headers (Referer, User-Agent, Cookie), credentials and a proxy override for this download. | P0 |
| ADD-5 | **Batch add**: paste many URLs (one per line). They appear as a checklist with name, size and status, and the user adds them all to a queue. | P0 |
| ADD-6 | **Drag and drop** links or selected URL text onto the main window opens the Add dialog. Dropping a `.txt` file of URLs opens batch add. | P0 |
| ADD-7 | **Paste into the list** (Cmd/Ctrl+V with the list focused) adds the URLs on the clipboard. | P1 |
| ADD-8 | If the URL is already in the list, warn and offer: open the existing one, download again with a new name, or cancel. | P1 |
| ADD-9 | Batch pattern URLs, e.g. `https://host/file[001-120].jpg`. | P2 |

### 4.2 Download engine

#### 4.2.1 Probe

| ID | Requirement | Pri |
|---|---|---|
| ENG-1 | Probe with `GET` and `Range: bytes=0-0`. Don't rely on `HEAD`, which many servers handle badly. Follow redirects and record the **final URL**. | P0 |
| ENG-2 | Read the total size from `Content-Range` (206 response) or `Content-Length` (200 response). Read `ETag`, `Last-Modified`, `Content-Type` and `Content-Disposition`. | P0 |
| ENG-3 | **Ranges are supported** only if the server answers 206 with a valid `Content-Range` and a known total size. If it answers 200 to a range request, the server ignores ranges: treat the download as single-connection and not resumable. | P0 |
| ENG-4 | **File name order:** `Content-Disposition` (including RFC 6266 `filename*`), then the last segment of the final URL path (percent-decoded), then `download`. Add an extension from `Content-Type` if the name has none. | P0 |
| ENG-5 | If the probe returns `text/html` for a URL that looks like a page, offer **"Get media from this page"** (yt-dlp, §4.9) instead of downloading the HTML. | P1 |

#### 4.2.2 Segmented downloading

| ID | Requirement | Pri |
|---|---|---|
| ENG-10 | **Initial split.** For a range-capable file of size S with N connections allowed, use `n = min(N, ceil(S / min_segment))` segments, where `min_segment` defaults to 1 MiB. Files under 2 MiB use 1 connection. | P0 |
| ENG-11 | **Staggered start.** Open the first connection at offset 0, then add the others 150 ms apart so a burst of connections doesn't trip server limits. | P0 |
| ENG-12 | **Work stealing (adaptive).** When a connection finishes its segment, find the active segment with the most bytes left. If it has more than `2 × min_segment` left, split it at the midpoint of what's left. The busy connection keeps the first half (its end offset shrinks atomically and it stops reading there) and the free connection takes the second half. Otherwise the free connection closes. A connection may fetch its range as a series of bounded range requests (for example 10 MiB each) instead of one open-ended request; some media hosts require this (MED-10). | P0 |
| ENG-13 | **Use separate TCP connections.** Segment requests use HTTP/1.1 (`http1_only`). HTTP/2 multiplexes every range over one TCP connection, which defeats per-connection limits. The probe may use HTTP/2. | P0 |
| ENG-14 | **Connection caps.** Per-download: default 8, range 1–32. **Per-host** across all downloads: default 16. **Global**: default 64. A new connection waits for a free slot instead of exceeding a cap. | P0 |
| ENG-15 | **Back off when the server pushes back.** On 429 or 503 (honor `Retry-After`), refused connections or resets during connect, lower that host's connection limit for the session (halve it, minimum 1) and retry with backoff. Show "Server limited connections to N" in the download's details. | P0 |
| ENG-16 | **Throughput-aware tuning.** The initial set of connections (ENG-10) always opens without waiting, as ENG-11 describes. Measure total throughput over 3 s windows after that. Close a connection when removing it costs less than 5 % of throughput, and stop re-adding connections through work stealing when the last one raised throughput by less than 5 %. This step must never slow the start of a download (US-1). | P1 |
| ENG-17 | **Per-site rules.** Override max connections, User-Agent, Referer, credentials and proxy for a host pattern (e.g. `*.example.com`). | P1 |
| ENG-18 | **Unknown size** (chunked response, no length): download with 1 connection. Mark the download not resumable and show the bytes received with no percentage. | P0 |
| ENG-19 | **Multiple mirrors**: download different segments of one file from several URLs with identical size and checksum. | P2 |

#### 4.2.3 Retries and errors

| ID | Requirement | Pri |
|---|---|---|
| ENG-20 | **Transient errors** (timeouts, resets, DNS failures, 5xx, 429) retry the affected segment with exponential backoff and jitter: 1 s, 2 s, 4 s … up to 30 s, 8 attempts per segment. Other segments keep running. | P0 |
| ENG-21 | **Stall detection.** If a connection receives no bytes for 30 s, drop it and reconnect from its current offset. | P0 |
| ENG-22 | **Fatal errors** stop the download and show the reason: 404/410 (file gone), 401 (needs login, §4.7), 403 (forbidden or link expired, §4.2.4), disk full, file changed on server (ENG-31), retries exhausted. | P0 |
| ENG-23 | When the network goes away, pause active downloads as "Waiting for network" and resume them automatically when it returns. | P1 |

#### 4.2.4 Resume, validation and link refresh

| ID | Requirement | Pri |
|---|---|---|
| ENG-30 | Every segment request after the first carries **`If-Range`** with the ETag (or `Last-Modified` if there is no ETag). | P0 |
| ENG-31 | **File-changed detection.** If a resumed request returns 200 instead of 206, or the total size or ETag differs from what was stored, stop. Don't write new bytes. Ask "The file changed on the server. Restart from the beginning?" | P0 |
| ENG-32 | **Refresh address.** On 403/410 for a download with progress, or by the user's choice, let the user paste a new URL. The app probes it and accepts it only if the size (and ETag, if both have one) matches. It then continues from the existing progress. | P0 |
| ENG-33 | Downloads that came from yt-dlp refresh their address automatically by re-running extraction for the same format (§4.9). | P1 |
| ENG-34 | Optional **checksum** check after completion. The user pastes an expected MD5, SHA-1 or SHA-256, and the app reports match or mismatch. | P1 |

### 4.3 Files on disk

| ID | Requirement | Pri |
|---|---|---|
| FILE-1 | Write to `<name>.part` in the destination folder. Rename it to `<name>` on completion. Writing in the destination folder avoids a slow copy between drives at the end. | P0 |
| FILE-2 | **Preallocate** the `.part` file to the full size (`set_len`) when the size is known. | P0 |
| FILE-3 | **Positional writes.** One writer task per download owns the file handle and receives `(offset, bytes)` chunks from the segment tasks over a bounded channel. This gives backpressure and caps memory at about 4 MiB of buffered data per download. Writes use `write_at` (Unix) or `seek_write` (Windows). | P0 |
| FILE-4 | **Free space check** before starting and before each resume: free space must be ≥ remaining bytes + 100 MB. For media with separate video and audio streams, require about 2× the total, because the merge writes a third file before the two inputs are deleted. Otherwise fail with "Not enough disk space (need X, have Y)". | P0 |
| FILE-5 | **Windows-safe file names** on every OS, so names stay portable. Replace `< > : " / \ \| ? *` and control characters. Rename reserved names (`CON`, `PRN`, `AUX`, `NUL`, `COM1`–`COM9`, `LPT1`–`LPT9`). Strip trailing dots and spaces. Keep the full path, including the `.part` suffix, under 260 characters by shortening the base name. | P0 |
| FILE-6 | **Name collisions.** Setting with options auto-rename (`name (1).ext`, default), ask, or overwrite. | P0 |
| FILE-7 | **Download-origin markers.** On macOS set the `com.apple.quarantine` attribute. On Windows write the Mark of the Web (`Zone.Identifier` stream with `ZoneId=3` and the source URL). Gatekeeper and SmartScreen then still check downloaded programs, as they do for browser downloads. Setting, on by default. | P1 |
| FILE-8 | Deleting a download offers "Remove from list" or "Remove and delete file". Deleted files go to the Trash or Recycle Bin, not permanent deletion. | P0 |

### 4.4 Download states

```mermaid
stateDiagram-v2
    [*] --> Queued: Add to queue
    [*] --> Probing: Start now
    Queued --> Probing: queue slot free / schedule
    Probing --> Downloading
    Probing --> Failed
    Downloading --> Paused: user / app quit
    Downloading --> WaitingNetwork: network lost
    WaitingNetwork --> Downloading: network back
    Paused --> Probing: resume (re-validate)
    Downloading --> Merging: media with separate streams
    Merging --> Completed
    Merging --> Verifying: checksum set
    Downloading --> Verifying: checksum set
    Downloading --> Completed
    Verifying --> Completed
    Downloading --> Failed: fatal error
    Failed --> Probing: retry / refresh address
    Completed --> [*]
```

On launch, downloads that were in `Downloading` when the app stopped become `Paused`. With the setting "Resume unfinished downloads on launch" (default off) they start again.

### 4.5 Queues and scheduler

| ID | Requirement | Pri |
|---|---|---|
| Q-1 | A built-in **Main queue** plus user-created queues. Each queue has a name, **max simultaneous downloads** (default 3) and an order the user can change by drag and drop. | P0 |
| Q-2 | "Start now" downloads run outside queues but still count against the global and per-host connection caps. | P0 |
| Q-3 | **Schedule per queue:** start time, optional stop time and days of the week (e.g. Mon–Fri 01:00–07:00). At the stop time, running items pause and wait for the next window. | P0 |
| Q-4 | **When the queue finishes:** do nothing, notify, quit the app, sleep or shut down. Sleep and shut down show a 60-second countdown that can be cancelled. | P0 |
| Q-5 | **Prevent system sleep** while any download is active (macOS power assertion, Windows `SetThreadExecutionState`). Setting, on by default. | P0 |
| Q-6 | The scheduler only works while the app is running. So the app has **close to tray** (§4.10) and **launch at login** (setting, default off). The scheduler screen shows a warning when launch at login is off. | P0 |
| Q-7 | "Retry failed items N times" per queue. | P1 |
| Q-8 | Wake the computer from sleep to start a scheduled queue. | P2 |

**Shutdown and sleep, per OS:**

- **macOS.** Sleep uses `pmset sleepnow`. Shut down asks System Events to shut down through `osascript`; macOS asks for Automation permission the first time.
- **Windows.** Shut down runs `shutdown /s /t 0` after the app's own countdown. Sleep calls `SetSuspendState`. If hibernation is enabled, Windows may hibernate instead; the setting's help text says so.

### 4.6 Speed limiter

| ID | Requirement | Pri |
|---|---|---|
| SPD-1 | **Global limit** (off or a custom value in KB/s or MB/s). It caps the total across all downloads. | P0 |
| SPD-2 | **Per-download limit**, set from the download's context menu or the Add dialog. | P0 |
| SPD-3 | **Implementation.** A hierarchical **token bucket**: each read takes tokens from its download's bucket and then from the one global bucket. All segments of all downloads share the global bucket. A per-connection cap would multiply by the connection count and wouldn't limit anything. While a limit is on, reads are at most 16 KiB so the rate stays smooth. | P0 |
| SPD-4 | **Accuracy:** throughput averaged over 10 s is within ±5 % of the limit. | P0 |
| SPD-5 | **Tray presets:** Off, 512 KB/s, 1 MB/s, 5 MB/s, Custom… | P0 |
| SPD-6 | Scheduled limits (e.g. 2 MB/s on weekdays 09:00–18:00). | P2 |

### 4.7 Proxy and site login

| ID | Requirement | Pri |
|---|---|---|
| NET-1 | **Proxy modes:** system proxy (default), no proxy, or manual HTTP, HTTPS or **SOCKS5** with optional username and password, plus a bypass list. | P0 |
| NET-2 | Proxy override per download and per site rule (ENG-17). | P1 |
| NET-3 | **HTTP Basic and Digest auth.** On 401, ask for a username and password and offer "Save for this site". Saved credentials are keyed by host. | P0 |
| NET-4 | **Custom headers** per download and per site: `Referer`, `User-Agent`, `Cookie`, `Authorization`, and any others. Default User-Agent is the app's own. A setting can switch to a browser-like User-Agent for servers that reject unknown clients. | P0 |
| NET-5 | **Cookies without a browser extension**, three ways: (a) paste a `Cookie` header, (b) import a Netscape `cookies.txt` for a site, (c) for media URLs, pass yt-dlp's `--cookies-from-browser <browser>` (§4.9). | P0 |
| NET-6 | **Secrets at rest.** Passwords and proxy passwords live in the OS keychain (macOS Keychain, Windows Credential Manager) through the `keyring` crate. Imported cookies can exceed the Windows Credential Manager's 2.5 KB limit, so they're stored in SQLite encrypted with XChaCha20-Poly1305 under a random key kept in the keychain. **No secret is ever stored in plain text or written to a log.** | P0 |
| NET-7 | TLS uses `rustls` with the OS trust store (`rustls-platform-verifier`), so company or proxy root certificates the user installed are trusted. | P0 |
| NET-8 | "Ignore certificate errors" per site, behind a clear warning. | P2 |

**Known limitation:** without a browser extension, the app can't pick up a browser's session automatically. For sites that need one, the user copies cookies across (NET-5). A browser extension is the planned fix (P2).

### 4.8 Categories

| ID | Requirement | Pri |
|---|---|---|
| CAT-1 | Built-in categories, each with file extensions and a default folder. The user can edit both. | P0 |
| CAT-2 | New downloads get a category from their extension (or `Content-Type`) and save to that category's folder unless the user chooses another. | P0 |
| CAT-3 | The sidebar filters the list by category. | P0 |
| CAT-4 | Users can create, rename and delete categories. | P1 |

Default categories (all folders under the OS Downloads folder):

| Category | Folder | Extensions |
|---|---|---|
| Video | `Video/` | mp4, mkv, webm, mov, avi, m4v, wmv, flv, ts |
| Music | `Music/` | mp3, m4a, aac, flac, wav, ogg, opus, wma |
| Archives | `Archives/` | zip, rar, 7z, tar, gz, tgz, bz2, xz, zst, iso |
| Programs | `Programs/` | exe, msi, msix, dmg, pkg, apk, deb, rpm, AppImage |
| Documents | `Documents/` | pdf, doc, docx, xls, xlsx, ppt, pptx, txt, csv, epub, odt |
| Images | `Images/` | jpg, jpeg, png, gif, webp, heic, svg, bmp, tiff |
| Other | Downloads root | everything else |

### 4.9 Video sites through yt-dlp

yt-dlp is an external command-line tool that pulls media out of web pages for over a thousand sites. The app uses it for **extraction**. Wherever possible it downloads with its own engine, so media downloads also get acceleration, pause/resume, the speed limiter and the queue.

| ID | Requirement | Pri |
|---|---|---|
| MED-1 | **When it's used:** the URL's host is on the media-site list (editable, seeded with common sites), the user picks "Get media from this page", or the probe returned HTML (ENG-5). | P0 |
| MED-2 | **Extraction:** run `yt-dlp -J --no-playlist <url>`. Show title, thumbnail, duration and a **format picker**: Best, 1080p, 720p, 480p, Audio only (M4A, MP3), plus "All formats…" with the full list. | P0 |
| MED-3 | **Engine routing**, based on the chosen formats' `protocol` field in the JSON: | P0 |
| | • **Progressive HTTP** (`https`/`http`), one file: download with **our engine** using the format's URL and its `http_headers`. | |
| | • **Separate video and audio**, both progressive: download both with our engine in parallel, then **merge with ffmpeg** (`-c copy`, no re-encoding) into MP4 or MKV. State `Merging`. | |
| | • **Fragmented streams** (HLS `m3u8*`, DASH `http_dash_segments`): **hand off to yt-dlp** with `-N <connections>` for parallel fragments. Read progress from `--newline --progress-template`. Pause stops the process; resume re-runs it (yt-dlp continues from its `.part` files). | |
| MED-4 | **Expired media URLs** (sites sign them for a few hours): on 403 during resume, re-run extraction for the same `format_id` and continue (ENG-33). | P1 |
| MED-5 | **Login and age-gated media:** an option "Use cookies from browser: Chrome / Firefox / Edge / Safari" passes `--cookies-from-browser`. Importing a `cookies.txt` passes `--cookies`. | P0 |
| MED-6 | **Playlists:** if the URL is a playlist, list the items with checkboxes and one format choice for all of them, then add them to a queue. | P1 |
| MED-7 | Lower per-host connection limits for media hosts (default 4 for known video CDNs), because they are quick to block. | P1 |
| MED-8 | Subtitles, thumbnail embedding, audio conversion options. | P2 |
| MED-9 | **yt-dlp follows the app's network rules.** Every yt-dlp run (extraction `-J` and HLS/DASH downloads) gets the resolved proxy through `--proxy`. Hand-off downloads also get `--limit-rate` set to their share of the global limit and their own per-download limit. While a yt-dlp download runs with `-N n`, the engine reserves `n` slots from the host and global connection caps. Without this, US-8, US-12 and US-14 fail for media. | P0 |
| MED-10 | **Bounded ranges for media.** When a format's JSON has `downloader_options.http_chunk_size`, the engine fetches that format in range requests no larger than that size (ENG-12). Some hosts, YouTube among them, throttle or reject long open-ended ranges. | P0 |

**Managing yt-dlp and ffmpeg (default, see open question OQ-2):**

- They aren't bundled in the installer. The first time media is needed, the app asks and then **downloads them** into the app's data folder (`bin/`).
- yt-dlp comes from its official GitHub release, checked against the release's published `SHA2-256SUMS`. ffmpeg comes from a pinned static build with a checksum hard-coded in the app (build source per OS decided in M4).
- If `yt-dlp` or `ffmpeg` is already on the `PATH` (e.g. from Homebrew), Settings → Media offers to use those instead.
- **Updates:** sites change often and old yt-dlp versions break. The app checks for a new yt-dlp release weekly and has an "Update now" button. When extraction fails, the error message suggests updating.
- Recent yt-dlp versions need an external JavaScript runtime (such as Deno) for full YouTube support. Confirm this at M4 and handle it the same way as ffmpeg.

Downloading media is the user's responsibility with respect to each site's terms. The app is for personal use.

### 4.10 Clipboard monitoring

| ID | Requirement | Pri |
|---|---|---|
| CLIP-1 | Watch the clipboard while the app runs (including in the tray). **On by default**, with a toggle in Settings and in the tray menu. | P0 |
| CLIP-2 | **Detection.** On macOS there's no clipboard-change event, so poll the pasteboard's change counter every 500 ms. When it changes, first ask the pasteboard's detection API (`detectPatterns`, macOS 15.4+) whether it holds a probable web URL, and read the text only if it does. Recent macOS versions can show a privacy alert when an app reads the pasteboard, and the detection API avoids it for non-URL content. Verify the current behavior in M3 (see §9). On Windows, use the clipboard-change listener (`AddClipboardFormatListener`). | P0 |
| CLIP-3 | **Matching.** React only to clipboard text that is exactly one `http(s)` URL (or several, one per line), whose path ends in a monitored extension (the category lists) **or** whose host is on the media-site list. | P0 |
| CLIP-4 | **Prompt.** Show a small window at the bottom-right corner that doesn't take focus: "Download *file name*?" with **Download**, **Options…** and **Ignore**. It closes itself after 10 s. Each URL prompts at most once per session. The app ignores clipboard changes it made itself. | P0 |
| CLIP-5 | **Privacy.** Clipboard contents are never logged or stored unless the user accepts the prompt. | P0 |

### 4.11 Main window, tray and notifications

| ID | Requirement | Pri |
|---|---|---|
| UI-1 | **Toolbar:** Add URL, Resume, Pause, Pause all, Delete, Queues, Scheduler, Settings, and a search box. | P0 |
| UI-2 | **Sidebar:** All; by status (Downloading, Queued, Paused, Completed, Failed); Categories; Queues. | P0 |
| UI-3 | **Download list:** icon and name, size, progress bar with %, speed, time left, status, active connections, date added. Sortable columns, multi-select, a context menu (Open, Show in Finder/Explorer, Copy URL, Refresh address, Move to queue, Speed limit, Download again, Remove). Virtualized, so it scrolls smoothly with 5,000 rows. | P0 |
| UI-4 | **Details panel** for the selected download: a **segment map bar** showing each connection's range and progress, a table of connections (status, offset, speed), URL and final URL, headers in use (secrets masked), and an event log. | P0 |
| UI-5 | **Speed and time left** come from a 5-second moving average. | P0 |
| UI-6 | **Tray / menu bar** icon. Menu: Open, Add URL from clipboard, Pause all, Resume all, Speed limit ▸, Clipboard monitoring ✓, Quit. On macOS, show total speed next to the icon (setting). | P0 |
| UI-7 | **Close to tray:** closing the window keeps the app running in the tray (default on, explained on first close). Quitting with active downloads asks for confirmation and pauses them cleanly. | P0 |
| UI-8 | **Single instance:** launching the app again brings up the existing window. | P0 |
| UI-9 | **Notifications** when a download completes or fails, and when a queue finishes (setting). | P0 |
| UI-10 | **Shortcuts:** Cmd/Ctrl+N add, Space pause/resume, Delete remove, Cmd/Ctrl+O open file, Cmd/Ctrl+, settings. | P1 |
| UI-11 | Light and dark mode follow the OS. | P0 |
| UI-12 | English UI. All strings sit in one place so translations can be added later (P2). | P0 |

### 4.12 Settings

| Section | Contents |
|---|---|
| General | Launch at login, close to tray, resume unfinished downloads on launch, notifications |
| Downloads | Default folder, categories (CAT-1), name collision policy, simultaneous downloads, connections per download, per-host and global caps, minimum segment size, origin markers (FILE-7) |
| Speed | Global limit, tray presets |
| Network | Proxy (NET-1), User-Agent, timeouts, retry count |
| Sites | Site rules (ENG-17), saved credentials, imported cookies |
| Clipboard | On/off, extension list, media-site list |
| Media | yt-dlp and ffmpeg location, version and Update button; default format; cookies-from-browser |
| Advanced | Open logs folder, open data folder, export/import settings, reset |

---

## 5. Architecture

### 5.1 Overview

```
┌─────────────────────────────── Tauri app process ───────────────────────────────┐
│                                                                                 │
│  ┌───────────── ui (Leptos → WASM, in webview) ─────────────┐                   │
│  │  list · add dialog · details · settings · scheduler      │                   │
│  └───────────────▲─────────────────────────┬────────────────┘                   │
│       events/Channel (≤ 5 Hz batches)      │ invoke(commands)                   │
│  ┌───────────────┴─────────────────────────▼────────────────┐                   │
│  │  app (src-tauri): commands, tray, clipboard watcher,     │                   │
│  │  notifications, scheduler clock, power/sleep, keychain   │                   │
│  └───────────────▲─────────────────────────┬────────────────┘                   │
│                  │ EngineEvent stream      │ Engine API                         │
│  ┌───────────────┴─────────────────────────▼────────────────┐   ┌────────────┐  │
│  │  engine (pure Rust lib, no Tauri):                       │──▶│ SQLite     │  │
│  │  probe · segment planner · connection pool · writer ·    │   │ (WAL)      │  │
│  │  limiter · queue manager · media (yt-dlp/ffmpeg) · store │   └────────────┘  │
│  └───────────────┬──────────────────────────────────────────┘                   │
│                  │ child processes                                              │
│              yt-dlp · ffmpeg                                                    │
└─────────────────────────────────────────────────────────────────────────────────┘
```

### 5.2 Workspace layout

```
downloader/
├── Cargo.toml              # workspace
├── PRD.md
├── crates/
│   ├── engine/             # download engine library; no Tauri, no UI; tested headless
│   ├── shared/             # serde types shared by app and ui; builds for native and wasm32
│   └── dl-cli/             # small developer CLI over the engine (testing, benchmarks)
├── app/                    # Tauri 2 shell (src-tauri): commands, tray, OS integration
├── ui/                     # Leptos CSR frontend, built with Trunk
└── tools/
    └── test-server/        # axum server: ranges, per-connection throttling, faults
```

**Rules:**

- `engine` must not depend on Tauri, so it can be tested and benchmarked on its own (M1 comes before any UI).
- `shared` must not depend on tokio or anything native, so it compiles to `wasm32-unknown-unknown`.
- The UI is CSR (client-side rendered) Leptos served by Trunk. **No Node.js toolchain is needed**: `tauri-cli` and `trunk` both install through `cargo`. Styling is plain CSS with CSS variables.

### 5.3 Engine internals

- **Runtime:** tokio (multi-threaded).
- **Per download:** one supervisor task. It plans segments, starts connection tasks within the caps (ENG-14), does work stealing (ENG-12), runs one writer task (FILE-3) and checkpoints.
- **Connection pool:** semaphores for the global cap, per-host caps (keyed by host, adjusted by ENG-15) and per-download caps.
- **Limiter:** a global token bucket plus one per download (SPD-3).
- **Queue manager:** starts queued items when a queue slot and connection slots are free and the queue's schedule allows.
- **Media module:** runs yt-dlp and ffmpeg as child processes (`tokio::process`), parses JSON and progress lines, and kills them cleanly on pause.

**Engine API (sketch):**

```rust
pub struct Engine { /* … */ }

impl Engine {
    pub async fn open(config: EngineConfig, db_path: &Path) -> Result<Engine>;
    pub async fn probe(&self, req: &RequestSpec) -> Result<ProbeResult>;
    pub async fn add(&self, req: AddRequest) -> Result<DownloadId>;   // start now or enqueue
    pub async fn pause(&self, id: DownloadId) -> Result<()>;
    pub async fn resume(&self, id: DownloadId) -> Result<()>;
    pub async fn remove(&self, id: DownloadId, delete_file: bool) -> Result<()>;
    pub async fn refresh_address(&self, id: DownloadId, new_url: Url) -> Result<()>;
    pub fn set_global_limit(&self, bytes_per_sec: Option<u64>);
    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent>;
}

pub enum EngineEvent {
    Added(DownloadSummary),
    StateChanged { id: DownloadId, state: DownloadState },
    Progress(Vec<ProgressSnapshot>),   // batched; all active downloads at once
    Completed { id: DownloadId, path: PathBuf },
    Failed { id: DownloadId, error: UserFacingError },
}
```

### 5.4 Persistence and crash safety

- **SQLite** (`rusqlite`, bundled build, WAL mode) in the app data folder:
  - macOS: `~/Library/Application Support/<bundle-id>/`
  - Windows: `%APPDATA%\<bundle-id>\`
  - Also holds `logs/` and `bin/` (yt-dlp, ffmpeg).
- **Checkpoint rule:** every 2 s per download (time-based only):
  1. the writer flushes and calls `sync_data` on the `.part` file,
  2. **then** the segment table is updated in one transaction.

  So a recorded offset never points past bytes that are on disk. After a crash, at most about 2 s of data is downloaded again, and the file is never corrupted (US-3). There is deliberately no byte-count trigger: on macOS, Rust's `sync_data` does a full flush to the drive (`F_FULLFSYNC`), which takes tens of milliseconds. A trigger such as "every 8 MiB" would cause many of those per second at high speeds and break NFR-1 and NFR-3.
- **Main tables:**

| Table | Key columns |
|---|---|
| `downloads` | id, url, final_url, file_name, dest_dir, total_size, etag, last_modified, resumable, state, error, category_id, queue_id, queue_pos, max_connections, speed_limit, headers_json (non-secret), credential_ref, media_json, created_at, completed_at |
| `segments` | download_id, idx, start, end, downloaded |
| `queues` | id, name, max_concurrent, schedule_json, on_complete, retry_count |
| `categories` | id, name, extensions, dest_dir |
| `site_rules` | id, host_pattern, max_connections, user_agent, referer, proxy_json, credential_ref |
| `cookies` | site, encrypted_blob, nonce |
| `settings` | key, value_json |

- Schema migrations run at startup (`rusqlite_migration`).

### 5.5 UI ↔ backend

- **Commands:** Tauri commands (`add`, `pause`, `probe`, `update_settings`, …) take and return `shared` types.
- **Calling Tauri from Leptos:** `wasm-bindgen` bindings to Tauri's `invoke` and `listen`, either hand-written or through a helper crate chosen in M0.
- **Progress:** one batched snapshot of all active downloads, sent **at most 5 times a second** over a Tauri `Channel`. Never one event per chunk, which floods the webview and freezes the UI. State changes, completions and failures are sent right away.
- **Drag and drop:** Tauri's native file-drop handler is turned off for the main window (`dragDropEnabled: false`), so the webview gets standard HTML drop events, including dropped link text (`text/uri-list`).

### 5.6 Main dependencies

| Need | Crate |
|---|---|
| Async runtime | `tokio` |
| HTTP | `reqwest` (features: `rustls-tls`, `socks`, `stream`), `http1_only` for segments |
| TLS trust | `rustls-platform-verifier` |
| Digest auth | `digest_auth` |
| Database | `rusqlite` (`bundled`), `rusqlite_migration` |
| Errors / logs | `thiserror`, `anyhow`, `tracing`, `tracing-subscriber`, `tracing-appender` |
| Secrets | `keyring`, `chacha20poly1305` |
| Disk space | `fs4` |
| Sleep prevention | `keepawake` |
| Clipboard | `arboard` (plus the native change counter / listener, CLIP-2) |
| File names | `sanitize-filename` (plus our own Windows rules, FILE-5) |
| Trash / Recycle Bin | `trash` |
| Time and schedules | `jiff` or `chrono` |
| Tauri plugins | `single-instance`, `notification`, `dialog`, `opener`, `autostart` |
| UI | `leptos` (CSR), `wasm-bindgen`, `serde-wasm-bindgen`, `trunk` |
| Test server | `axum`, `tower` |

---

## 6. Non-functional requirements

| ID | Area | Requirement |
|---|---|---|
| NFR-1 | Throughput | On the local test server over loopback, one download with 8 connections reaches ≥ 1 Gbit/s (≥ 110 MB/s) on an Apple Silicon Mac. |
| NFR-2 | Speed-up | See §2: ≥ 80 % of the ideal speed-up on a per-connection-throttled server, and ≤ 5 % slower than one connection when unthrottled. |
| NFR-3 | CPU | ≤ 1 CPU core in total at 1 Gbit/s. |
| NFR-4 | Memory | ≤ 200 MB total (including the webview) with 10 active downloads and 64 connections open. Idle in tray with the window closed: ≤ 80 MB. |
| NFR-5 | Start-up | Cold start to a usable window in ≤ 2 s. |
| NFR-6 | UI | Progress refresh at 4–5 Hz. No frame takes longer than 50 ms while 10 downloads run. |
| NFR-7 | Crash safety | No corrupt output after `kill -9` or power loss. At most about 2 s of progress lost (§5.4). |
| NFR-8 | Correctness | Every completed file's size equals the server's size. Integration tests compare SHA-256 against the source. |
| NFR-9 | Privacy | No telemetry or analytics. The app contacts only download servers, the yt-dlp/ffmpeg release hosts (when the user agrees) and nothing else. |
| NFR-10 | Secrets | No passwords, cookies or auth headers in SQLite (plain), logs, crash output or the UI (masked). Logs also hide URL query strings by default, because they often carry tokens. |
| NFR-11 | Logs | Rolling log files (5 × 10 MB) in the data folder, openable from Settings. |
| NFR-12 | Size | Installer ≤ 20 MB per platform (yt-dlp and ffmpeg excluded). |
| NFR-13 | Accessibility | Every control reachable by keyboard and labelled for screen readers. |

---

## 7. Platforms, packaging and installation

### 7.1 Targets

| OS | Minimum | Architectures | Package |
|---|---|---|---|
| macOS | 12 Monterey | Apple Silicon and Intel, as one universal app (`universal-apple-darwin`) | `.dmg` containing `Downloader.app` |
| Windows | 10 (1809+) and 11 | x64 (ARM64 is P2) | NSIS `-setup.exe`, per-user install, no admin. Optional `.msi`. |

### 7.2 Unsigned builds (D5)

**macOS**

- The app is **ad-hoc signed** (`signingIdentity: "-"`). Apple Silicon refuses to run code with no signature at all.
- **A build made and run on the same Mac** has no quarantine attribute and opens normally.
- **A build copied from elsewhere** (browser, AirDrop, chat) is blocked by Gatekeeper. Since macOS 15, right-click → Open no longer gets around this. The user must open **System Settings → Privacy & Security** and click **Open Anyway** after the first blocked launch, or run:

  ```bash
  xattr -dr com.apple.quarantine /Applications/Downloader.app
  ```
- A `README` in the `.dmg` explains both options.

**Windows**

- SmartScreen shows "Windows protected your PC". The user clicks **More info → Run anyway**.
- Antivirus may flag an unsigned downloader, or the `yt-dlp.exe` it fetches, by mistake. The README tells the user how to allow it.
- Windows 10 needs the **WebView2** runtime. Windows 11 has it built in. The installer downloads the WebView2 bootstrapper if it's missing (Tauri's default).

### 7.3 Where Windows builds come from (see OQ-1)

Tauri can't reliably build Windows installers on a Mac. The `.msi` needs Windows. Building NSIS installers on a Mac with `cargo-xwin` is experimental.

- **Default:** GitHub Actions in a private repository, using `tauri-action` on `macos-latest` and `windows-latest` runners. Each tag produces the `.dmg` and `-setup.exe` as build artifacts.
- **Fallback:** build on a Windows PC or VM with the MSVC Build Tools installed.

### 7.4 Developer prerequisites

On the development Mac, Rust 1.100 was already installed through rustup in `~/.cargo/bin`; it just wasn't on every shell's `PATH` (corrected 2026-12-18). M0 added the rest:

- **All platforms:**
  - `rustup` (stable toolchain)
  - `rustup target add wasm32-unknown-unknown`
  - `cargo install trunk tauri-cli --locked`
- **macOS:** Xcode Command Line Tools (`xcode-select --install`), and the `x86_64-apple-darwin` target for universal builds.
- **Windows:** Visual Studio 2022 Build Tools with "Desktop development with C++", and WebView2 (already on Windows 11).

---

## 8. Milestones

Each milestone ends with its exit criteria met. The engine comes first and is proven headless before any UI work starts.

| Milestone | Scope | Exit criteria |
|---|---|---|
| **M0: Setup** | Install the toolchain. Create the workspace layout (§5.2). Build the test server with range support, per-connection throttling and fault injection (drop connection, 429/503, ignore ranges, change ETag, stall). Set up CI (build and test on macOS and Windows). Show an empty Tauri + Leptos window. | `cargo test` passes on macOS and Windows in CI. `cargo tauri dev` opens a window that calls one Rust command. |
| **M1: Engine core** (headless, driven by `dl-cli`) | Probe. Single-connection and segmented downloads. Writer, preallocation, checkpoints, pause/resume, crash recovery. Retries, stall detection, `If-Range` validation, file-changed detection, refresh address. Work stealing. Per-download, per-host and global caps, and back-off. Global and per-download speed limiter. File-name rules and free space check. | US-1 to US-6, US-8 and US-14 pass as automated tests against the test server. The §2 benchmark meets its target. |
| **M2: Desktop app MVP** | Tauri shell, Leptos UI: list, sidebar, Add dialog, batch add, drag and drop, details panel with segment map, settings (General, Downloads, Speed), categories, tray, close to tray, single instance, notifications, origin markers. | The app works for everyday downloads on macOS. US-9 passes. |
| **M3: Control features** | Queues, scheduler, on-complete actions, sleep prevention, launch at login. Proxy (system, manual, SOCKS5). Basic and Digest auth, keychain storage, custom headers, cookie paste and `cookies.txt` import, site rules. Clipboard monitoring and the prompt window. Wait-for-network. | US-7, US-10, US-11 and US-12 pass. |
| **M4: Media** | yt-dlp and ffmpeg download, checksum check and update. Extraction and format picker. Engine routing (progressive, separate streams with merge, HLS/DASH hand-off). Proxy, speed limits and connection caps applied to yt-dlp (MED-9). Bounded ranges (MED-10). Cookies-from-browser. Automatic URL refresh. Playlists. Check whether a JS runtime is needed. | US-13 passes. |
| **M5: Packaging and hardening** | Windows build pipeline and installers. Test on clean macOS and Windows VMs. Windows file-name and long-path tests. 24-hour soak test (repeated downloads with random faults). README with first-run steps. | US-15 passes. Every NFR in §6 is measured and met, or a gap is recorded. |

---

## 9. Risks

| Risk | Impact | Mitigation |
|---|---|---|
| Servers throttle or ban many parallel connections | Downloads slow down or fail | Per-host cap (16), staggered start, back-off with learned limits (ENG-15), per-site rules, lower limits for media CDNs |
| Sites change and break yt-dlp | Media downloads fail | Weekly update check, "Update now" button, error text that suggests updating |
| yt-dlp needs a JS runtime for YouTube | YouTube extraction incomplete | Check at M4; manage it like ffmpeg (download on first use or use the system copy) |
| Leptos has fewer ready-made UI components | Slower UI work | Small set of in-house components and plain CSS; virtualized list built in M2 |
| WKWebView (macOS) and WebView2 (Windows) behave differently | UI bugs on one OS | CI builds on both; manual check of each screen on both OSes in M2 and M5 |
| Gatekeeper and SmartScreen get stricter for unsigned apps | Harder installs | Documented first-run steps; signing stays an option for later |
| Antivirus false positives on Windows | Install or yt-dlp blocked | README instructions; consider signing if this becomes common |
| Sites that need a browser session can't be reached without an extension | Manual cookie copying | Cookie paste, `cookies.txt` import, yt-dlp cookies-from-browser; browser extension planned (P2) |
| Scheduler only runs while the app runs | Missed schedules | Tray mode, launch at login, a warning when it's off |
| macOS shows a privacy alert when apps read the pasteboard | Clipboard monitoring nags the user, or is blocked | Check pasteboard detection APIs before reading (CLIP-2); verify on the current macOS in M3; if a permission prompt is unavoidable, explain it on first run before turning monitoring on (affects OQ-4) |

---

## 10. Testing

### 10.1 Levels

- **Unit tests** (`engine`): segment planning and work-stealing math, token bucket, file-name rules (including Windows reserved names), `Content-Disposition` parsing, checkpoint ordering.
- **Integration tests** (`engine` with the test server): every user story from M1 and M3 that doesn't need the UI. They run in CI on macOS and Windows.
- **Crash test:** a harness starts `dl-cli`, kills it at random times, restarts it and finally compares SHA-256 (US-3).
- **Manual checklist** for UI, tray, clipboard, scheduler and installers on both OSes, run before each milestone ends.

### 10.2 Test server

`tools/test-server` (axum) serves generated files of known content and SHA-256. Options per request:

- throttle each connection to X bytes/s
- ignore `Range` (always answer 200)
- answer 429/503 after K concurrent connections from one client
- drop the connection after N bytes
- stall for T seconds
- change the ETag (simulates a file changed on the server)
- require Basic or Digest auth
- send `Content-Disposition` names, including unicode and Windows-reserved names
- send chunked responses with no length

---

## 11. Open questions

Each has a default, so work can proceed without an answer.

| ID | Question | Default if not answered |
|---|---|---|
| OQ-1 | Where are Windows builds made: GitHub Actions in a private repo, or a Windows PC/VM? | GitHub Actions (§7.3) |
| OQ-2 | Bundle yt-dlp and ffmpeg in the installer, or download them on first use? | Download on first use, checksum-verified, with the option to use system copies (§4.9) |
| OQ-3 | Final app name and bundle identifier. | "Downloader", bundle ID `dev.downloader.desktop` until decided (Tauri warns about IDs ending in `.app`) |
| OQ-4 | Should clipboard monitoring be on by default? | On, with the toggle explained on first run |

---

## Appendix A: Glossary

| Term | Meaning |
|---|---|
| Segment | A byte range of a file downloaded by one connection |
| Work stealing | Splitting a busy segment so a free connection can take half of what's left |
| Range request | An HTTP request for part of a file (`Range: bytes=start-end`); the server answers `206 Partial Content` |
| ETag | A server-provided version tag for a file; used to detect changes between pause and resume |
| `If-Range` | A request header that says "send this range only if the file is still this version" |
| Token bucket | A rate-limiting method: data can be sent only when "tokens" are available, and tokens refill at the limit rate |
| HLS / DASH | Streaming formats that split media into many small fragment files |
| Mark of the Web / quarantine | OS flags on downloaded files that make Windows SmartScreen and macOS Gatekeeper check them before they run |
