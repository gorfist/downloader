# Downloader

A download manager for macOS and Windows, written in Rust. It splits each file
across several connections to download faster, survives pauses, crashes and
restarts without corrupting anything, and can grab video and audio from media
sites through [yt-dlp](https://github.com/yt-dlp/yt-dlp).

See [PRD.md](PRD.md) for the full product requirements and design.

## Features

- **Multi-connection downloads.** Up to 32 connections per file (8 by
  default). When a connection finishes its part, it takes half of the slowest
  remaining part, so all connections stay busy until the end.
- **Resumable everywhere.** Pause, quit, crash or lose power: progress is
  checkpointed every 2 seconds, only after the bytes are safely on disk.
  Changed files on the server are detected (ETag / `If-Range`); expired links
  can be replaced with **Refresh address** without losing progress.
- **Polite to servers.** Per-server (16) and total (64) connection caps; backs
  off automatically when a server answers 429/503.
- **Queues and scheduler.** Several queues, each with its own concurrency,
  start/stop times and days, and an action when done (notify, quit, sleep,
  shut down with a 60-second cancellable countdown).
- **Speed limiter.** One global limit shared by all downloads, plus
  per-download limits. Presets in the tray menu.
- **Categories.** Files are sorted into Video, Music, Archives, Programs,
  Documents and Images folders by extension. Editable.
- **Proxy and site login.** System, none, or manual HTTP/HTTPS/SOCKS5 proxy;
  Basic and Digest auth; custom headers; cookies from a pasted header or a
  `cookies.txt`. Passwords live in the OS keychain; cookies are encrypted.
- **Clipboard capture.** Copy a link to a file (or a video page) and a small
  prompt offers to download it. The clipboard is never logged or stored.
- **Media sites.** Format picker (best, 1080p, 720p, 480p, audio M4A/MP3) and
  playlists. Plain HTTP streams go through the same accelerated engine;
  video and audio are merged with ffmpeg. HLS/DASH streams are handed to
  yt-dlp, which gets the app's proxy, speed limit and connection share.
- **Tray / menu bar app**, launch at login, notifications, sleep prevention,
  light and dark mode, keyboard shortcuts.

## Install (unsigned builds)

These builds are not signed by Apple or Microsoft, so the OS warns the first
time.

**macOS** — open the `.dmg` and drag Downloader to Applications.

- A build you made on this Mac opens normally.
- A build you copied from elsewhere (browser, AirDrop, chat) is blocked the
  first time. Open **System Settings → Privacy & Security** and click
  **Open Anyway**, or run:

  ```bash
  xattr -dr com.apple.quarantine /Applications/Downloader.app
  ```

**Windows** — run `Downloader_x.y.z_x64-setup.exe`. When SmartScreen says
"Windows protected your PC", click **More info → Run anyway**. It installs for
your user only, with no admin rights. Windows 10 may download the WebView2
runtime on first install; Windows 11 already has it. If antivirus flags the
app or the `yt-dlp.exe` it downloads, allow it.

**Media tools** — the app finds `yt-dlp`, `ffmpeg` and `deno` from Homebrew
or your `PATH` (macOS: `brew install yt-dlp ffmpeg deno`). Settings → Media
can also download yt-dlp for you (checked against its published SHA-256 sums)
and shows what was found.

## Build from source

Prerequisites:

```bash
rustup target add wasm32-unknown-unknown
```

```bash
brew install trunk
```

```bash
cargo install tauri-cli --version "^2" --locked
```

- macOS: Xcode Command Line Tools (`xcode-select --install`).
- Windows: Visual Studio 2022 Build Tools with "Desktop development with C++".

Run the app in development mode (hot-reloads the UI):

```bash
cargo tauri dev
```

Build the installer for this machine (`target/release/bundle/`):

```bash
cargo tauri build
```

Build a universal macOS app (Apple Silicon + Intel):

```bash
rustup target add x86_64-apple-darwin && cargo tauri build --target universal-apple-darwin
```

Windows installers can't be built reliably on a Mac: use a release (below)
or run `cargo tauri build` on a Windows machine.

## Releases and updates

Pushing a version tag builds the installers and the signed update files on
GitHub and attaches them to a draft release in the public
[gorfist/downloader-releases](https://github.com/gorfist/downloader-releases)
repository ([.github/workflows/release.yml](.github/workflows/release.yml)).
The source stays private; the app checks that public repo's `latest.json`
for updates (on launch, unless turned off, and from Settings → Advanced).

1. Bump `version` in `app/tauri.conf.json` and `Cargo.toml`. The workflow
   stops if the tag doesn't match both.
2. Tag and push:

   ```bash
   git tag v0.2.0 && git push origin v0.2.0
   ```

3. When the run finishes (about 20–30 minutes), open the **Releases** page of
   downloader-releases, check the draft, and click **Publish release**.
   Installed apps see the update only once it is published. Tags with a
   suffix (`v0.2.0-rc.1`) become pre-releases, which apps never install.

The draft gets a universal macOS `.dmg` (Apple Silicon + Intel), a Windows
`-setup.exe` and `.msi`, the update archives with their `.sig` signatures, and
`latest.json`. Everyday pushes only run the tests
([.github/workflows/build.yml](.github/workflows/build.yml)), because macOS
build minutes cost 10× on private repositories.

### One-time setup

Updates are signed with a Tauri updater key (separate from Apple and Microsoft
code signing; the installers stay unsigned). Its public half is
`plugins.updater.pubkey` in `app/tauri.conf.json`; the private half and its
password are repository secrets and never go in the repo. Keep a backup of
both: if they're lost, installed copies can't be updated anymore.

1. Create the key (it asks for a password):

   ```bash
   mkdir -p ~/.tauri && cargo tauri signer generate -w ~/.tauri/downloader.key
   ```

   Put the contents of `~/.tauri/downloader.key.pub` in `plugins.updater.pubkey`.
2. Store the private key and its password as secrets of this repository:

   ```bash
   gh secret set TAURI_SIGNING_PRIVATE_KEY -R gorfist/downloader < ~/.tauri/downloader.key
   ```

   ```bash
   gh secret set TAURI_SIGNING_PRIVATE_KEY_PASSWORD -R gorfist/downloader
   ```

3. Create the public releases repository (it needs one commit before
   releases can be attached to it):

   ```bash
   gh repo create gorfist/downloader-releases --public --add-readme
   ```

4. Create a fine-grained personal access token with access to only
   downloader-releases and **Contents: Read and write**, and store it as
   `RELEASES_TOKEN`:

   ```bash
   gh secret set RELEASES_TOKEN -R gorfist/downloader
   ```

Local `cargo tauri build` doesn't make update files, so it needs no key. In
debug builds, `DOWNLOADER_UPDATE_URL=https://…/latest.json` points the update
check somewhere else, and `cargo tauri dev --config '{"version":"0.1.0"}'`
pretends to be an older version.

## Command-line tool

`dl-cli` drives the same engine from a terminal:

```bash
cargo run --release -p dl-cli -- get "https://example.com/big.iso" -c 16
```

```bash
cargo run --release -p dl-cli -- list
```

Ctrl-C pauses; `dl-cli resume all` continues.

## Tests

```bash
cargo test
```

The engine is tested against a local server (`tools/test-server`) that can
throttle each connection, drop connections, stall, refuse with 503/429,
change files between requests, expire links, require Basic/Digest auth and
act as a SOCKS5 proxy. Highlights:

| Test | What it proves |
|---|---|
| `us1_multi_connection_speedup` | 8 connections reach ≥ 80 % of 8× the per-connection limit (measured ~91 %) |
| `us3_survives_repeated_kill_9` | 20 × `kill -9`: every checkpointed byte is correct on disk; final SHA-256 matches |
| `us5_file_changed_is_detected` | a changed file stops the download without writing new bytes |
| `us6_refresh_address_keeps_progress` | a new link to the same file continues from existing progress |
| `us8_global_speed_limit` | 3 downloads under a 2 MiB/s global limit stay within ±5 % |
| `us12_socks5_proxy` | every connection goes through the proxy (the URL's host doesn't resolve without it) |
| `us14_per_host_cap` | never more than 16 connections to one server |
| `media_extract_and_download_through_the_engine` | yt-dlp extraction + accelerated download (skipped without yt-dlp) |

To preview the UI in a normal browser, run `trunk serve` in `ui/`: a small
mock (`ui/dev-mock.js`) stands in for the backend there and does nothing
inside the app.

## Status against the PRD

All P0 requirements are built. Not done yet:

| PRD item | Status |
|---|---|
| ENG-16 throughput-aware connection tuning (P1) | Not built; work stealing and 429/503 back-off are |
| ENG-23 pause while offline, resume when the network returns (P1) | Not built; retries with back-off cover short drops |
| NET-2 proxy override per download / per site (P1) | Not built; one app-wide proxy |
| CLIP-2 macOS pasteboard detection API | Not built; the change counter is used. Whether current macOS shows a paste-privacy alert is unverified |
| yt-dlp weekly update check | Not built; Settings → Media has an update button |
| ffmpeg download on first use | Not built; uses ffmpeg from Homebrew / `PATH` or a configured path |
| Windows build | Written for Windows and set up in CI, but not yet built or run on Windows |
| P2 items (browser extension, FTP, mirrors, scheduled limits, wake from sleep, auto-update, translations) | Deferred, as planned |

## Layout

```
crates/shared     types shared by engine, app and UI (also builds for wasm32)
crates/engine     the download engine: no UI, tested headless
crates/dl-cli     command-line front end
app               Tauri shell: commands, tray, clipboard, keychain, OS actions
ui                Leptos UI compiled to WebAssembly (built with Trunk)
tools/test-server test HTTP server with throttling and fault injection
```

Data lives in `~/Library/Application Support/dev.downloader.desktop/`
(macOS) or `%APPDATA%\dev.downloader.desktop\` (Windows): the SQLite
database, logs and downloaded tools.

Downloading media is your responsibility under each site's terms.
