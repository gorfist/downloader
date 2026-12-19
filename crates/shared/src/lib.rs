//! Types shared between the download engine, the desktop shell and the UI.
//!
//! This crate must stay dependency-light and compile for `wasm32-unknown-unknown`:
//! no tokio, no filesystem, no networking.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type DownloadId = i64;
pub type QueueId = i64;

/// Id of the built-in queue that always exists.
pub const MAIN_QUEUE_ID: QueueId = 1;

// ---------------------------------------------------------------------------
// Downloads
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadState {
    Queued,
    Probing,
    Downloading,
    Paused,
    Merging,
    Verifying,
    Completed,
    Failed,
}

impl DownloadState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Probing => "probing",
            Self::Downloading => "downloading",
            Self::Paused => "paused",
            Self::Merging => "merging",
            Self::Verifying => "verifying",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "queued" => Self::Queued,
            "probing" => Self::Probing,
            "downloading" => Self::Downloading,
            "paused" => Self::Paused,
            "merging" => Self::Merging,
            "verifying" => Self::Verifying,
            "completed" => Self::Completed,
            "failed" => Self::Failed,
            _ => return None,
        })
    }

    /// A task is running for this download.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Self::Probing | Self::Downloading | Self::Merging | Self::Verifying
        )
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Probing => "Connecting",
            Self::Downloading => "Downloading",
            Self::Paused => "Paused",
            Self::Merging => "Merging",
            Self::Verifying => "Verifying",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }
}

/// Machine-readable reason a download failed, so the UI can offer the right fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// 404 / 410.
    NotFound,
    /// 401: needs (different) credentials.
    AuthRequired,
    /// 403: forbidden, often an expired link. Fix: refresh address.
    Forbidden,
    /// Size or ETag changed since the download started. Fix: restart.
    FileChanged,
    DiskFull,
    /// Ran out of retries on network errors.
    Network,
    /// Server sent something we can't use.
    Protocol,
    /// Local file-system error.
    Io,
    ChecksumMismatch,
    /// yt-dlp / ffmpeg problem.
    Media,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DownloadKind {
    Http,
    Media,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DownloadSummary {
    pub id: DownloadId,
    pub kind: DownloadKind,
    pub url: String,
    pub file_name: String,
    pub dest_dir: String,
    pub total: Option<u64>,
    pub downloaded: u64,
    pub state: DownloadState,
    pub error: Option<UserError>,
    pub category: String,
    pub queue_id: Option<QueueId>,
    pub queue_pos: i64,
    pub max_connections: u32,
    pub speed_limit: Option<u64>,
    /// `None` until the first probe.
    pub resumable: Option<bool>,
    pub checksum: Option<String>,
    pub created_at: i64,
    pub completed_at: Option<i64>,
}

impl DownloadSummary {
    pub fn path(&self) -> String {
        join_path(&self.dest_dir, &self.file_name)
    }
}

/// Join a directory and a file name with the separator the directory already uses.
pub fn join_path(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        return name.to_string();
    }
    let sep = if dir.contains('\\') && !dir.contains('/') {
        '\\'
    } else {
        '/'
    };
    if dir.ends_with(['/', '\\']) {
        format!("{dir}{name}")
    } else {
        format!("{dir}{sep}{name}")
    }
}

/// One byte range of a file and how much of it is done, for the segment map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentView {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    pub active: bool,
}

/// Live numbers for one running download. Sent to the UI a few times a second.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProgressSnapshot {
    pub id: DownloadId,
    pub state: DownloadState,
    pub downloaded: u64,
    pub total: Option<u64>,
    /// Bytes per second, 5-second moving average.
    pub speed: u64,
    pub eta_secs: Option<u64>,
    pub connections: u32,
    /// Server-imposed connection limit, if the engine had to back off.
    pub host_limit: Option<u32>,
    pub segments: Vec<SegmentView>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "mode", content = "queue_id")]
pub enum StartMode {
    Now,
    Queue(QueueId),
    /// Add paused; the user starts it later.
    Paused,
}

/// Everything needed to talk to a server: URL, headers and login.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RequestSpec {
    pub url: String,
    /// Extra headers (Referer, User-Agent, Cookie, ...). Non-secret ones are stored.
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub credentials: Option<Credentials>,
}

impl RequestSpec {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AddRequest {
    pub request: RequestSpec,
    /// Override the detected file name.
    #[serde(default)]
    pub file_name: Option<String>,
    /// Override the category folder.
    #[serde(default)]
    pub dest_dir: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub max_connections: Option<u32>,
    #[serde(default)]
    pub speed_limit: Option<u64>,
    /// Expected checksum: `sha256:<hex>`, `sha1:<hex>` or `md5:<hex>`.
    #[serde(default)]
    pub checksum: Option<String>,
    pub start: StartMode,
    /// Set by the media flow; plain downloads leave it empty.
    #[serde(default)]
    pub media: Option<MediaSelection>,
}

impl AddRequest {
    pub fn now(url: impl Into<String>) -> Self {
        Self {
            request: RequestSpec::new(url),
            file_name: None,
            dest_dir: None,
            category: None,
            max_connections: None,
            speed_limit: None,
            checksum: None,
            start: StartMode::Now,
            media: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResult {
    pub final_url: String,
    pub file_name: String,
    pub total: Option<u64>,
    pub resumable: bool,
    pub content_type: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub category: String,
    pub dest_dir: String,
    /// The response was a web page; offer "Get media from this page".
    pub looks_like_page: bool,
}

/// Things that happen in the engine. Progress numbers are not events: poll
/// the engine for [`ProgressSnapshot`]s instead (a few times a second).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EngineEvent {
    Added { download: DownloadSummary },
    Updated { download: DownloadSummary },
    Removed { id: DownloadId },
    Completed { id: DownloadId, name: String, path: String },
    Failed { id: DownloadId, name: String, error: UserError },
    QueuesChanged,
    QueueFinished { queue_id: QueueId, name: String, action: OnComplete },
    SettingsChanged,
}

// ---------------------------------------------------------------------------
// Queues
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnComplete {
    #[default]
    Nothing,
    Notify,
    Quit,
    Sleep,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Schedule {
    /// "HH:MM", local time.
    pub start: String,
    /// "HH:MM", local time. At this time running items pause until the next window.
    #[serde(default)]
    pub stop: Option<String>,
    /// Monday = 0 ... Sunday = 6. Empty means every day.
    #[serde(default)]
    pub days: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Queue {
    pub id: QueueId,
    pub name: String,
    pub max_concurrent: u32,
    pub schedule: Option<Schedule>,
    pub on_complete: OnComplete,
    /// Started by the user (or by the schedule) and not finished yet.
    pub running: bool,
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Category {
    pub name: String,
    pub extensions: Vec<String>,
    /// Folder name under the download folder, or an absolute path.
    pub folder: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollisionPolicy {
    #[default]
    AutoRename,
    Overwrite,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    System,
    None,
    Manual,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyKind {
    #[default]
    Http,
    Https,
    Socks5,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProxySettings {
    pub mode: ProxyMode,
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// The password itself lives in the OS keychain; this only says one is saved.
    #[serde(default)]
    pub has_password: bool,
    /// Hosts that skip the proxy, comma-separated.
    #[serde(default)]
    pub bypass: String,
}

impl ProxySettings {
    /// Proxy URL without credentials, e.g. `socks5h://127.0.0.1:1080`.
    pub fn url(&self) -> Option<String> {
        if self.mode != ProxyMode::Manual || self.host.is_empty() {
            return None;
        }
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Https => "https",
            // socks5h: let the proxy resolve host names (no DNS leaks).
            ProxyKind::Socks5 => "socks5h",
        };
        Some(format!("{scheme}://{}:{}", self.host, self.port))
    }
}

/// Per-site overrides (ENG-17 subset) and saved logins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteRule {
    /// `example.com` or `*.example.com`.
    pub host_pattern: String,
    #[serde(default)]
    pub max_connections: Option<u32>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    /// Username of a login saved in the keychain for this site.
    #[serde(default)]
    pub username: Option<String>,
    /// A cookie jar (from a pasted header or cookies.txt) is stored for this site.
    #[serde(default)]
    pub has_cookies: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `None`: the OS Downloads folder.
    pub download_dir: Option<String>,
    pub connections_per_download: u32,
    /// Downloads started outside a queue ("Start now", Resume) that may run at
    /// once; the rest wait as `Queued`. Queues have their own limit.
    pub max_concurrent_downloads: u32,
    pub per_host_connections: u32,
    pub global_connections: u32,
    /// Smallest piece the initial split creates.
    pub min_segment_bytes: u64,
    /// Bytes per second; `None` = unlimited.
    pub global_speed_limit: Option<u64>,
    pub collision: CollisionPolicy,
    pub categories: Vec<Category>,
    pub proxy: ProxySettings,
    pub user_agent: String,
    pub retry_attempts: u32,
    pub stall_timeout_secs: u32,
    pub connect_timeout_secs: u32,
    pub site_rules: Vec<SiteRule>,

    // Desktop shell
    pub launch_at_login: bool,
    pub close_to_tray: bool,
    pub resume_on_launch: bool,
    pub notify_complete: bool,
    pub notify_failed: bool,
    pub prevent_sleep: bool,
    pub origin_markers: bool,
    pub show_speed_in_menu_bar: bool,
    pub speed_presets: Vec<u64>,
    /// Look for a new version on GitHub when the app starts.
    pub check_updates_on_launch: bool,

    // Clipboard
    pub clipboard_monitor: bool,
    pub media_sites: Vec<String>,

    // Media
    pub ytdlp_path: Option<String>,
    pub ffmpeg_path: Option<String>,
    pub cookies_from_browser: Option<String>,
    pub default_media_format: String,
}

pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

pub fn default_user_agent() -> String {
    format!("Downloader/{}", env!("CARGO_PKG_VERSION"))
}

pub fn default_categories() -> Vec<Category> {
    fn c(name: &str, folder: &str, exts: &[&str]) -> Category {
        Category {
            name: name.into(),
            folder: folder.into(),
            extensions: exts.iter().map(|s| s.to_string()).collect(),
        }
    }
    vec![
        c(
            "Video",
            "Video",
            &["mp4", "mkv", "webm", "mov", "avi", "m4v", "wmv", "flv", "ts"],
        ),
        c(
            "Music",
            "Music",
            &["mp3", "m4a", "aac", "flac", "wav", "ogg", "opus", "wma"],
        ),
        c(
            "Archives",
            "Archives",
            &["zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso"],
        ),
        c(
            "Programs",
            "Programs",
            &["exe", "msi", "msix", "dmg", "pkg", "apk", "deb", "rpm", "appimage"],
        ),
        c(
            "Documents",
            "Documents",
            &[
                "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "txt", "csv", "epub", "odt",
            ],
        ),
        c(
            "Images",
            "Images",
            &["jpg", "jpeg", "png", "gif", "webp", "heic", "svg", "bmp", "tiff"],
        ),
    ]
}

pub const OTHER_CATEGORY: &str = "Other";

pub fn default_media_sites() -> Vec<String> {
    [
        "youtube.com",
        "youtu.be",
        "vimeo.com",
        "dailymotion.com",
        "twitch.tv",
        "soundcloud.com",
        "x.com",
        "twitter.com",
        "instagram.com",
        "tiktok.com",
        "facebook.com",
        "reddit.com",
        "bandcamp.com",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            download_dir: None,
            connections_per_download: 8,
            max_concurrent_downloads: 4,
            per_host_connections: 16,
            global_connections: 64,
            min_segment_bytes: 1024 * 1024,
            global_speed_limit: None,
            collision: CollisionPolicy::AutoRename,
            categories: default_categories(),
            proxy: ProxySettings::default(),
            user_agent: default_user_agent(),
            retry_attempts: 8,
            stall_timeout_secs: 30,
            connect_timeout_secs: 15,
            site_rules: Vec::new(),
            launch_at_login: false,
            close_to_tray: true,
            resume_on_launch: false,
            notify_complete: true,
            notify_failed: true,
            prevent_sleep: true,
            origin_markers: true,
            show_speed_in_menu_bar: false,
            speed_presets: vec![512 * 1024, 1024 * 1024, 5 * 1024 * 1024],
            check_updates_on_launch: true,
            clipboard_monitor: true,
            media_sites: default_media_sites(),
            ytdlp_path: None,
            ffmpeg_path: None,
            cookies_from_browser: None,
            default_media_format: "best".into(),
        }
    }
}

impl Settings {
    /// Category for a file name, by extension.
    pub fn category_for(&self, file_name: &str) -> String {
        let ext = file_name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        if ext.is_empty() {
            return OTHER_CATEGORY.into();
        }
        self.categories
            .iter()
            .find(|c| c.extensions.iter().any(|e| e.eq_ignore_ascii_case(&ext)))
            .map(|c| c.name.clone())
            .unwrap_or_else(|| OTHER_CATEGORY.into())
    }

    /// All file extensions that clipboard monitoring reacts to.
    pub fn monitored_extensions(&self) -> Vec<String> {
        self.categories
            .iter()
            .flat_map(|c| c.extensions.iter().map(|e| e.to_ascii_lowercase()))
            .collect()
    }

    /// Host matches the media-site list (exact host or a subdomain of it).
    pub fn is_media_host(&self, host: &str) -> bool {
        let host = host.to_ascii_lowercase();
        self.media_sites.iter().any(|site| {
            let site = site.to_ascii_lowercase();
            host == site || host.ends_with(&format!(".{site}"))
        })
    }

    pub fn site_rule(&self, host: &str) -> Option<&SiteRule> {
        let host = host.to_ascii_lowercase();
        self.site_rules.iter().find(|r| host_matches(&r.host_pattern, &host))
    }
}

/// `*.example.com` matches `a.example.com` and `example.com`; `example.com` matches exactly.
pub fn host_matches(pattern: &str, host: &str) -> bool {
    let pattern = pattern.trim().to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    if let Some(base) = pattern.strip_prefix("*.") {
        host == base || host.ends_with(&format!(".{base}"))
    } else {
        host == pattern
    }
}

// ---------------------------------------------------------------------------
// Media (yt-dlp)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaFormat {
    pub format_id: String,
    pub ext: String,
    pub note: String,
    pub height: Option<u32>,
    pub vcodec: Option<String>,
    pub acodec: Option<String>,
    pub filesize: Option<u64>,
    pub protocol: String,
    pub tbr: Option<f64>,
}

impl MediaFormat {
    pub fn has_video(&self) -> bool {
        self.vcodec.as_deref().is_some_and(|c| c != "none")
    }
    pub fn has_audio(&self) -> bool {
        self.acodec.as_deref().is_some_and(|c| c != "none")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub url: String,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaInfo {
    pub page_url: String,
    pub title: String,
    pub thumbnail: Option<String>,
    pub duration_secs: Option<f64>,
    pub uploader: Option<String>,
    pub formats: Vec<MediaFormat>,
    /// Set when the URL is a playlist; `formats` is then empty.
    pub playlist: Option<Vec<PlaylistEntry>>,
}

/// Presets offered in the format picker.
pub const MEDIA_PRESETS: &[(&str, &str)] = &[
    ("best", "Best quality"),
    ("1080", "1080p"),
    ("720", "720p"),
    ("480", "480p"),
    ("audio_m4a", "Audio only (M4A)"),
    ("audio_mp3", "Audio only (MP3)"),
];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaSelection {
    pub page_url: String,
    /// A preset key from [`MEDIA_PRESETS`] or an explicit yt-dlp format id.
    pub format: String,
    pub title: String,
}

// ---------------------------------------------------------------------------
// Formatting helpers (used by the CLI and the UI)
// ---------------------------------------------------------------------------

pub fn format_bytes(n: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else if v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

pub fn format_speed(bps: u64) -> String {
    format!("{}/s", format_bytes(bps))
}

pub fn format_duration(secs: u64) -> String {
    let (h, m, s) = (secs / 3600, (secs % 3600) / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m:02}m")
    } else if m > 0 {
        format!("{m}m {s:02}s")
    } else {
        format!("{s}s")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categories_by_extension() {
        let s = Settings::default();
        assert_eq!(s.category_for("a.ZIP"), "Archives");
        assert_eq!(s.category_for("movie.mkv"), "Video");
        assert_eq!(s.category_for("README"), "Other");
        assert_eq!(s.category_for("x.unknown"), "Other");
    }

    #[test]
    fn host_patterns() {
        assert!(host_matches("*.example.com", "a.example.com"));
        assert!(host_matches("*.example.com", "example.com"));
        assert!(!host_matches("*.example.com", "badexample.com"));
        assert!(host_matches("example.com", "EXAMPLE.com"));
        assert!(!host_matches("example.com", "a.example.com"));
    }

    #[test]
    fn media_hosts() {
        let s = Settings::default();
        assert!(s.is_media_host("www.youtube.com"));
        assert!(s.is_media_host("youtu.be"));
        assert!(!s.is_media_host("notyoutube.com"));
    }

    #[test]
    fn bytes_format() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KB");
        assert_eq!(format_bytes(200 * 1024 * 1024), "200 MB");
    }

    #[test]
    fn update_check_defaults_on_for_old_settings() {
        // Settings saved before the field existed turn the launch check on.
        let s: Settings = serde_json::from_str(r#"{"close_to_tray": false}"#).unwrap();
        assert!(s.check_updates_on_launch);
        assert!(!s.close_to_tray);
        let s: Settings = serde_json::from_str(r#"{"check_updates_on_launch": false}"#).unwrap();
        assert!(!s.check_updates_on_launch);
    }

    #[test]
    fn path_join() {
        assert_eq!(join_path("/a/b", "c.zip"), "/a/b/c.zip");
        assert_eq!(join_path("C:\\Users\\x", "c.zip"), "C:\\Users\\x\\c.zip");
        assert_eq!(join_path("/a/", "c"), "/a/c");
    }
}
