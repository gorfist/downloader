//! The public engine API and its shared state.

use crate::{
    download,
    error::{EngineError, Result, user_err},
    filename::{self, part_path},
    http::{self, Clients, RequestCtx, build_clients},
    limits::{Gate, HostGate, RateLimiter},
    queue,
    secrets::{self, SecretStore},
    store::{NewDownload, Store},
    transfer::{SegTable, Tuning, seg_views},
};
use shared::{
    AddRequest, Credentials, DownloadId, DownloadKind, DownloadState, DownloadSummary,
    EngineEvent, ErrorCode, ProbeResult, ProgressSnapshot, Queue, QueueId, RequestSpec, Settings,
    StartMode,
};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::broadcast, task::JoinHandle};
use tokio_util::sync::CancellationToken;

pub struct EngineConfig {
    /// Folder for the database (and, for the app, logs and tools).
    pub data_dir: PathBuf,
    /// Used when settings don't name a download folder. Defaults to the OS Downloads folder.
    pub default_download_dir: Option<PathBuf>,
    pub secrets: Arc<dyn SecretStore>,
    pub tuning: Tuning,
}

impl EngineConfig {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
            default_download_dir: None,
            secrets: Arc::new(secrets::MemorySecrets::default()),
            tuning: Tuning::default(),
        }
    }
}

/// Hosts that get at most 4 connections (MED-7).
const MEDIA_CDNS: &[&str] = &["googlevideo.com", "vimeocdn.com", "akamaized.net"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StopReason {
    None,
    Pause,
    Requeue,
    Shutdown,
    Remove,
}

/// Live numbers for a running download.
pub(crate) struct Live {
    pub state: Mutex<DownloadState>,
    pub received: Arc<AtomicU64>,
    /// `u64::MAX` = unknown.
    pub total: AtomicU64,
    pub speed: AtomicU64,
    pub conns: Arc<AtomicU32>,
    pub segs: Mutex<Option<SegTable>>,
    pub limiter: Arc<RateLimiter>,
    pub host: Mutex<Option<Arc<HostGate>>>,
}

pub(crate) struct Active {
    cancel: CancellationToken,
    reason: Arc<Mutex<StopReason>>,
    pub live: Arc<Live>,
    task: Option<JoinHandle<()>>,
}

pub(crate) struct Inner {
    pub store: Store,
    settings: RwLock<Settings>,
    pub secrets: Arc<dyn SecretStore>,
    clients: RwLock<Arc<Clients>>,
    pub global_gate: Arc<Gate>,
    hosts: Mutex<HashMap<String, Arc<HostGate>>>,
    pub global_limiter: Arc<RateLimiter>,
    active: Mutex<HashMap<DownloadId, Active>>,
    events: broadcast::Sender<EngineEvent>,
    pub tuning: Tuning,
    pub default_dir: PathBuf,
    pub data_dir: PathBuf,
    pub queue_kick: tokio::sync::Notify,
    pub queue_runs: Mutex<HashMap<QueueId, usize>>,
    pub shutting_down: AtomicBool,
    /// The runtime the engine was opened in. Tasks are spawned on it, so the
    /// API can be called from any thread (Tauri runs sync commands on the
    /// main thread, outside the runtime).
    rt: tokio::runtime::Handle,
}

impl Inner {
    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap().clone()
    }

    pub fn clients(&self) -> Arc<Clients> {
        self.clients.read().unwrap().clone()
    }

    pub fn emit(&self, e: EngineEvent) {
        let _ = self.events.send(e);
    }

    pub fn emit_updated(&self, id: DownloadId) {
        if let Ok(row) = self.store.get_download(id) {
            let mut summary = row.summary();
            if let Some(a) = self.active.lock().unwrap().get(&id) {
                summary.downloaded = a.live.received.load(Ordering::Relaxed);
            }
            self.emit(EngineEvent::Updated { download: summary });
        }
    }

    pub fn host_gate(&self, host: &str) -> Arc<HostGate> {
        let settings = self.settings();
        let mut limit = settings
            .site_rule(host)
            .and_then(|r| r.max_connections)
            .unwrap_or(settings.per_host_connections) as usize;
        // MED-7: video CDNs block aggressive clients quickly.
        if MEDIA_CDNS.iter().any(|c| host == *c || host.ends_with(&format!(".{c}"))) {
            limit = limit.min(4);
        }
        self.hosts
            .lock()
            .unwrap()
            .entry(host.to_string())
            .or_insert_with(|| HostGate::new(limit))
            .clone()
    }

    pub fn download_base_dir(&self, settings: &Settings) -> PathBuf {
        settings
            .download_dir
            .as_ref()
            .filter(|d| !d.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.default_dir.clone())
    }

    /// Folder for a category: absolute paths as-is, else under the download folder.
    pub fn category_dir(&self, settings: &Settings, category: &str) -> String {
        let base = self.download_base_dir(settings);
        let dir = settings
            .categories
            .iter()
            .find(|c| c.name == category)
            .map(|c| {
                let p = Path::new(&c.folder);
                if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(&c.folder)
                }
            })
            .unwrap_or(base);
        dir.to_string_lossy().into_owned()
    }

    /// Headers, login and site rules for a request (NET-3, NET-4, ENG-17).
    pub fn request_ctx(
        &self,
        id: DownloadId,
        url: &str,
        stored_headers: &BTreeMap<String, String>,
    ) -> RequestCtx {
        let settings = self.settings();
        let mut headers: BTreeMap<String, String> = stored_headers.clone();
        if id > 0 {
            if let Some(json) = self.secrets.get(&secrets::download_headers_key(id)) {
                if let Ok(secret) = serde_json::from_str::<BTreeMap<String, String>>(&json) {
                    headers.extend(secret);
                }
            }
        }
        let mut creds: Option<Credentials> = (id > 0)
            .then(|| self.secrets.get(&secrets::download_creds_key(id)))
            .flatten()
            .and_then(|j| serde_json::from_str(&j).ok());
        let host = url::Url::parse(url)
            .ok()
            .and_then(|u| u.host_str().map(String::from))
            .unwrap_or_default();
        if let Some(rule) = settings.site_rule(&host) {
            let has = |h: &BTreeMap<String, String>, k: &str| {
                h.keys().any(|x| x.eq_ignore_ascii_case(k))
            };
            if let Some(ua) = rule.user_agent.as_ref().filter(|s| !s.is_empty()) {
                if !has(&headers, "user-agent") {
                    headers.insert("User-Agent".into(), ua.clone());
                }
            }
            if let Some(r) = rule.referer.as_ref().filter(|s| !s.is_empty()) {
                if !has(&headers, "referer") {
                    headers.insert("Referer".into(), r.clone());
                }
            }
            if creds.is_none() {
                if let Some(user) = rule.username.as_ref().filter(|s| !s.is_empty()) {
                    if let Some(pw) = self
                        .secrets
                        .get(&secrets::site_password_key(&rule.host_pattern))
                    {
                        creds = Some(Credentials {
                            username: user.clone(),
                            password: pw,
                        });
                    }
                }
            }
            if rule.has_cookies && !has(&headers, "cookie") {
                if let Some(cookie) = crate::cookies::cookie_header_for(self, &rule.host_pattern) {
                    headers.insert("Cookie".into(), cookie);
                }
            }
        }
        let list: Vec<(String, String)> = headers.into_iter().collect();
        RequestCtx::new(&list, creds)
    }

    pub fn finish_task(&self, id: DownloadId) {
        self.active.lock().unwrap().remove(&id);
        self.queue_kick.notify_one();
    }

    pub fn is_active(&self, id: DownloadId) -> bool {
        self.active.lock().unwrap().contains_key(&id)
    }

    pub fn active_ids(&self) -> Vec<DownloadId> {
        self.active.lock().unwrap().keys().copied().collect()
    }

    pub fn start_task(self: &Arc<Self>, id: DownloadId) {
        if self.shutting_down.load(Ordering::SeqCst) {
            return;
        }
        let mut active = self.active.lock().unwrap();
        if active.contains_key(&id) {
            return;
        }
        let speed_limit = self.store.get_download(id).ok().and_then(|r| r.speed_limit);
        let live = Arc::new(Live {
            state: Mutex::new(DownloadState::Probing),
            received: Arc::new(AtomicU64::new(0)),
            total: AtomicU64::new(u64::MAX),
            speed: AtomicU64::new(0),
            conns: Arc::new(AtomicU32::new(0)),
            segs: Mutex::new(None),
            limiter: Arc::new(RateLimiter::new(speed_limit)),
            host: Mutex::new(None),
        });
        let cancel = CancellationToken::new();
        let reason = Arc::new(Mutex::new(StopReason::None));
        let task = self.rt.spawn(download::run(
            self.clone(),
            id,
            cancel.clone(),
            reason.clone(),
            live.clone(),
        ));
        active.insert(
            id,
            Active {
                cancel,
                reason,
                live,
                task: Some(task),
            },
        );
    }

    /// Stop a running task and wait for it to save its state.
    pub async fn stop_task(&self, id: DownloadId, why: StopReason) {
        let handle = {
            let mut active = self.active.lock().unwrap();
            match active.get_mut(&id) {
                Some(a) => {
                    *a.reason.lock().unwrap() = why;
                    a.cancel.cancel();
                    a.task.take()
                }
                None => None,
            }
        };
        if let Some(h) = handle {
            let _ = h.await;
        } else {
            // Someone else is already stopping it; wait until it's gone.
            while self.is_active(id) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }

    fn snapshot(&self, id: DownloadId, a: &Active) -> ProgressSnapshot {
        let live = &a.live;
        let downloaded = live.received.load(Ordering::Relaxed);
        let total = match live.total.load(Ordering::Relaxed) {
            u64::MAX => None,
            t => Some(t),
        };
        let speed = live.speed.load(Ordering::Relaxed);
        let eta_secs = match (total, speed) {
            (Some(t), s) if s > 0 && t >= downloaded => Some((t - downloaded) / s),
            _ => None,
        };
        let segments = live
            .segs
            .lock()
            .unwrap()
            .as_ref()
            .map(seg_views)
            .unwrap_or_default();
        ProgressSnapshot {
            id,
            state: *live.state.lock().unwrap(),
            downloaded,
            total,
            speed,
            eta_secs,
            connections: live.conns.load(Ordering::Relaxed),
            host_limit: live
                .host
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|h| h.reduced_limit()),
            segments,
        }
    }
}

/// The download engine. Cheap to clone.
#[derive(Clone)]
pub struct Engine {
    inner: Arc<Inner>,
}

fn invalid(msg: impl Into<String>) -> EngineError {
    EngineError::Invalid(msg.into())
}

impl Engine {
    /// Open (or create) the database in `config.data_dir` and start the queue scheduler.
    /// Must be called inside a tokio runtime.
    pub async fn open(config: EngineConfig) -> Result<Engine> {
        let store = Store::open(&config.data_dir.join("downloader.db"))?;
        let settings = store.load_settings()?;
        let proxy_pw = config.secrets.get(secrets::PROXY_PASSWORD_KEY);
        let clients = build_clients(&settings, proxy_pw).map_err(invalid)?;
        let default_dir = config
            .default_download_dir
            .or_else(dirs::download_dir)
            .or_else(|| dirs::home_dir().map(|h| h.join("Downloads")))
            .unwrap_or_else(|| PathBuf::from("."));
        let (events, _) = broadcast::channel(1024);
        let inner = Arc::new(Inner {
            store,
            global_gate: Gate::new(settings.global_connections as usize),
            global_limiter: Arc::new(RateLimiter::new(settings.global_speed_limit)),
            settings: RwLock::new(settings.clone()),
            secrets: config.secrets,
            clients: RwLock::new(Arc::new(clients)),
            hosts: Mutex::new(HashMap::new()),
            active: Mutex::new(HashMap::new()),
            events,
            tuning: config.tuning,
            default_dir,
            data_dir: config.data_dir,
            queue_kick: tokio::sync::Notify::new(),
            queue_runs: Mutex::new(HashMap::new()),
            shutting_down: AtomicBool::new(false),
            rt: tokio::runtime::Handle::current(),
        });

        // Recover downloads that were running when the app stopped (§4.4).
        let rows = inner.store.list_downloads()?;
        if !settings.resume_on_launch {
            for q in inner.store.list_queues()? {
                if q.running {
                    inner.store.set_queue_running(q.id, false)?;
                }
            }
        }
        for r in rows.iter().filter(|r| r.state.is_active()) {
            if r.queue_id.is_some() {
                inner.store.set_state(r.id, DownloadState::Queued, None)?;
            } else if settings.resume_on_launch {
                inner.start_task(r.id);
            } else {
                inner.store.set_state(r.id, DownloadState::Paused, None)?;
            }
        }
        inner.rt.spawn(queue::queue_loop(inner.clone()));
        Ok(Engine { inner })
    }

    pub fn subscribe(&self) -> broadcast::Receiver<EngineEvent> {
        self.inner.events.subscribe()
    }

    pub fn data_dir(&self) -> &Path {
        &self.inner.data_dir
    }

    // -- settings -------------------------------------------------------------

    pub fn settings(&self) -> Settings {
        self.inner.settings()
    }

    pub fn update_settings(&self, s: Settings) -> Result<()> {
        let proxy_pw = self.inner.secrets.get(secrets::PROXY_PASSWORD_KEY);
        let clients = build_clients(&s, proxy_pw).map_err(invalid)?;
        self.inner.store.save_settings(&s)?;
        *self.inner.clients.write().unwrap() = Arc::new(clients);
        self.inner
            .global_gate
            .set_limit(s.global_connections as usize);
        self.inner.global_limiter.set_rate(s.global_speed_limit);
        for (host, gate) in self.inner.hosts.lock().unwrap().iter() {
            let limit = s
                .site_rule(host)
                .and_then(|r| r.max_connections)
                .unwrap_or(s.per_host_connections);
            gate.configure(limit as usize);
        }
        *self.inner.settings.write().unwrap() = s;
        self.inner.emit(EngineEvent::SettingsChanged);
        Ok(())
    }

    pub fn set_global_limit(&self, limit: Option<u64>) -> Result<()> {
        let mut s = self.settings();
        s.global_speed_limit = limit.filter(|&l| l > 0);
        self.update_settings(s)
    }

    /// Save (or with `None`, forget) the manual proxy's password in the secret store.
    pub fn set_proxy_password(&self, password: Option<&str>) -> Result<()> {
        match password {
            Some(p) => self
                .inner
                .secrets
                .set(secrets::PROXY_PASSWORD_KEY, p)
                .map_err(invalid)?,
            None => self.inner.secrets.delete(secrets::PROXY_PASSWORD_KEY),
        }
        let s = self.settings();
        self.update_settings(s)
    }

    /// Save a site login: username in settings, password in the secret store.
    pub fn save_site_login(&self, host_pattern: &str, creds: &Credentials) -> Result<()> {
        self.inner
            .secrets
            .set(&secrets::site_password_key(host_pattern), &creds.password)
            .map_err(invalid)?;
        let mut s = self.settings();
        match s
            .site_rules
            .iter_mut()
            .find(|r| r.host_pattern.eq_ignore_ascii_case(host_pattern))
        {
            Some(r) => r.username = Some(creds.username.clone()),
            None => s.site_rules.push(shared::SiteRule {
                host_pattern: host_pattern.to_string(),
                username: Some(creds.username.clone()),
                ..Default::default()
            }),
        }
        self.update_settings(s)
    }

    pub fn forget_site_login(&self, host_pattern: &str) -> Result<()> {
        self.inner
            .secrets
            .delete(&secrets::site_password_key(host_pattern));
        let mut s = self.settings();
        for r in s.site_rules.iter_mut() {
            if r.host_pattern.eq_ignore_ascii_case(host_pattern) {
                r.username = None;
            }
        }
        self.update_settings(s)
    }

    /// Store cookies for a site from a `Cookie` header value or a Netscape cookies.txt (NET-5).
    pub fn import_cookies(&self, host_pattern: &str, text: &str) -> Result<usize> {
        let n = crate::cookies::import(&self.inner, host_pattern, text)?;
        let mut s = self.settings();
        match s
            .site_rules
            .iter_mut()
            .find(|r| r.host_pattern.eq_ignore_ascii_case(host_pattern))
        {
            Some(r) => r.has_cookies = true,
            None => s.site_rules.push(shared::SiteRule {
                host_pattern: host_pattern.to_string(),
                has_cookies: true,
                ..Default::default()
            }),
        }
        self.update_settings(s)?;
        Ok(n)
    }

    pub fn forget_cookies(&self, host_pattern: &str) -> Result<()> {
        crate::cookies::forget(&self.inner, host_pattern)?;
        let mut s = self.settings();
        for r in s.site_rules.iter_mut() {
            if r.host_pattern.eq_ignore_ascii_case(host_pattern) {
                r.has_cookies = false;
            }
        }
        self.update_settings(s)
    }

    // -- downloads --------------------------------------------------------------

    /// Ask the server about a URL before adding it (ADD-2).
    pub async fn probe(&self, spec: RequestSpec) -> Result<ProbeResult> {
        let settings = self.settings();
        let mut ctx_headers: BTreeMap<String, String> = spec.headers.clone();
        ctx_headers.retain(|k, v| !k.trim().is_empty() && !v.trim().is_empty());
        let ctx = {
            let base = self.inner.request_ctx(0, &spec.url, &ctx_headers);
            match spec.credentials.clone().filter(|c| !c.username.is_empty()) {
                Some(c) => RequestCtx::new(&ctx_headers.clone().into_iter().collect::<Vec<_>>(), Some(c)),
                None => base,
            }
        };
        let timeout = Duration::from_secs(
            (settings.connect_timeout_secs + settings.stall_timeout_secs).max(5) as u64,
        );
        let info = http::probe(&self.inner.clients().probe, &spec.url, &ctx, timeout)
            .await
            .map_err(EngineError::User)?;
        let category = settings.category_for(&info.file_name);
        let dest_dir = self.inner.category_dir(&settings, &category);
        Ok(ProbeResult {
            final_url: info.final_url.to_string(),
            looks_like_page: info.looks_like_page(),
            file_name: info.file_name,
            total: info.total,
            resumable: info.resumable,
            content_type: info.content_type,
            etag: info.etag,
            last_modified: info.last_modified,
            category,
            dest_dir,
        })
    }

    pub fn add(&self, req: AddRequest) -> Result<DownloadId> {
        let settings = self.settings();
        let url = url::Url::parse(req.request.url.trim())
            .map_err(|e| invalid(format!("That isn't a valid URL: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(invalid("Only http and https links are supported."));
        }
        if let Some(c) = req.checksum.as_deref().filter(|c| !c.trim().is_empty()) {
            crate::checksum::parse(c).map_err(EngineError::User)?;
        }
        let kind = if req.media.is_some() {
            DownloadKind::Media
        } else {
            DownloadKind::Http
        };
        let user_name = req
            .file_name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(filename::sanitize);
        let guessed = user_name.clone().unwrap_or_else(|| match &req.media {
            Some(m) => filename::sanitize(&m.title),
            None => filename::from_url(&url)
                .map(|n| filename::sanitize(&n))
                .unwrap_or_default(),
        });
        let category = req
            .category
            .clone()
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| {
                if kind == DownloadKind::Media {
                    let audio = req
                        .media
                        .as_ref()
                        .is_some_and(|m| m.format.starts_with("audio"));
                    if audio { "Music" } else { "Video" }.to_string()
                } else {
                    settings.category_for(&guessed)
                }
            });
        let dest_dir = req
            .dest_dir
            .clone()
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| self.inner.category_dir(&settings, &category));

        let mut stored = BTreeMap::new();
        let mut secret = BTreeMap::new();
        for (k, v) in &req.request.headers {
            if k.trim().is_empty() || v.trim().is_empty() {
                continue;
            }
            if secrets::is_secret_header(k) {
                secret.insert(k.clone(), v.clone());
            } else {
                stored.insert(k.clone(), v.clone());
            }
        }
        let (state, queue_id) = match req.start {
            StartMode::Now => (DownloadState::Queued, None),
            StartMode::Queue(q) => {
                self.inner
                    .store
                    .get_queue(q)?
                    .ok_or_else(|| invalid("That queue doesn't exist."))?;
                (DownloadState::Queued, Some(q))
            }
            StartMode::Paused => (DownloadState::Paused, None),
        };
        let id = self.inner.store.insert_download(&NewDownload {
            kind,
            url: url.to_string(),
            file_name: guessed,
            name_locked: user_name.is_some(),
            dest_dir,
            dir_locked: req.dest_dir.as_deref().is_some_and(|d| !d.trim().is_empty()),
            category,
            category_locked: req.category.as_deref().is_some_and(|c| !c.is_empty()),
            state,
            queue_id,
            max_connections: req
                .max_connections
                .unwrap_or(settings.connections_per_download)
                .clamp(1, 32),
            speed_limit: req.speed_limit.filter(|&l| l > 0),
            headers: stored,
            checksum: req.checksum.clone().filter(|c| !c.trim().is_empty()),
            media_json: req
                .media
                .as_ref()
                .and_then(|m| serde_json::to_string(&crate::media::MediaState::new(m.clone())).ok()),
        })?;
        if !secret.is_empty() {
            let json = serde_json::to_string(&secret).unwrap_or_default();
            self.inner
                .secrets
                .set(&secrets::download_headers_key(id), &json)
                .map_err(invalid)?;
        }
        if let Some(c) = req.request.credentials.as_ref().filter(|c| !c.username.is_empty()) {
            let json = serde_json::to_string(c).unwrap_or_default();
            self.inner
                .secrets
                .set(&secrets::download_creds_key(id), &json)
                .map_err(invalid)?;
        }
        let summary = self.inner.store.get_download(id)?.summary();
        self.inner.emit(EngineEvent::Added { download: summary });
        match req.start {
            StartMode::Now => self.inner.start_task(id),
            _ => self.inner.queue_kick.notify_one(),
        }
        Ok(id)
    }

    pub fn list(&self) -> Result<Vec<DownloadSummary>> {
        let active = self.inner.active.lock().unwrap();
        Ok(self
            .inner
            .store
            .list_downloads()?
            .into_iter()
            .map(|r| {
                let mut s = r.summary();
                if let Some(a) = active.get(&s.id) {
                    s.downloaded = a.live.received.load(Ordering::Relaxed);
                }
                s
            })
            .collect())
    }

    pub fn get(&self, id: DownloadId) -> Result<DownloadSummary> {
        Ok(self.inner.store.get_download(id)?.summary())
    }

    /// An unfinished download of the same URL, if any (ADD-8).
    pub fn find_by_url(&self, url: &str) -> Result<Option<DownloadSummary>> {
        let url = url.trim();
        Ok(self
            .inner
            .store
            .list_downloads()?
            .into_iter()
            .find(|r| r.url == url || r.final_url.as_deref() == Some(url))
            .map(|r| r.summary()))
    }

    /// Start or resume now.
    pub fn start(&self, id: DownloadId) -> Result<()> {
        let row = self.inner.store.get_download(id)?;
        if row.state == DownloadState::Completed {
            return Err(invalid("This download is already complete."));
        }
        if !self.inner.is_active(id) {
            self.inner.start_task(id);
        }
        Ok(())
    }

    pub async fn pause(&self, id: DownloadId) -> Result<()> {
        if self.inner.is_active(id) {
            self.inner.stop_task(id, StopReason::Pause).await;
        } else {
            let row = self.inner.store.get_download(id)?;
            if row.state == DownloadState::Queued {
                self.inner.store.set_state(id, DownloadState::Paused, None)?;
                self.inner.emit_updated(id);
            }
        }
        Ok(())
    }

    pub async fn pause_all(&self) {
        for id in self.inner.active_ids() {
            self.inner.stop_task(id, StopReason::Pause).await;
        }
    }

    pub fn resume_all(&self) -> Result<()> {
        for r in self.inner.store.list_downloads()? {
            if matches!(r.state, DownloadState::Paused | DownloadState::Failed) && r.queue_id.is_none() {
                self.inner.start_task(r.id);
            }
        }
        Ok(())
    }

    /// Remove from the list; the `.part` file always goes, the finished file
    /// goes to the Trash when `delete_file` is set (FILE-8).
    pub async fn remove(&self, id: DownloadId, delete_file: bool) -> Result<()> {
        if self.inner.is_active(id) {
            self.inner.stop_task(id, StopReason::Remove).await;
        }
        let row = self.inner.store.get_download(id)?;
        if !row.file_name.is_empty() {
            let final_path = Path::new(&row.dest_dir).join(&row.file_name);
            let _ = std::fs::remove_file(part_path(&final_path));
            crate::media::remove_part_files(&row);
            if delete_file && row.state == DownloadState::Completed && final_path.exists() {
                if let Err(e) = trash::delete(&final_path) {
                    tracing::warn!("move to trash failed: {e}");
                    return Err(invalid(format!("Couldn't move the file to the Trash: {e}")));
                }
            }
        }
        self.inner.secrets.delete(&secrets::download_creds_key(id));
        self.inner.secrets.delete(&secrets::download_headers_key(id));
        self.inner.store.delete_download(id)?;
        self.inner.emit(EngineEvent::Removed { id });
        Ok(())
    }

    /// Throw away progress and download again from the start.
    pub async fn restart(&self, id: DownloadId) -> Result<()> {
        if self.inner.is_active(id) {
            self.inner.stop_task(id, StopReason::Pause).await;
        }
        let row = self.inner.store.get_download(id)?;
        if !row.file_name.is_empty() {
            let final_path = Path::new(&row.dest_dir).join(&row.file_name);
            let _ = std::fs::remove_file(part_path(&final_path));
            crate::media::remove_part_files(&row);
        }
        self.inner.store.reset_progress(id)?;
        crate::media::reset(&self.inner, &row);
        self.inner.store.set_state(id, DownloadState::Queued, None)?;
        self.inner.start_task(id);
        Ok(())
    }

    /// Continue from existing progress with a new link to the same file (ENG-32).
    pub async fn refresh_address(&self, id: DownloadId, new_url: &str) -> Result<()> {
        let row = self.inner.store.get_download(id)?;
        if row.kind == DownloadKind::Media {
            return Err(invalid("Media downloads refresh their links automatically."));
        }
        if self.inner.is_active(id) {
            self.inner.stop_task(id, StopReason::Pause).await;
        }
        let ctx = self.inner.request_ctx(id, new_url, &row.headers);
        let settings = self.settings();
        let timeout = Duration::from_secs(
            (settings.connect_timeout_secs + settings.stall_timeout_secs).max(5) as u64,
        );
        let info = http::probe(&self.inner.clients().probe, new_url, &ctx, timeout)
            .await
            .map_err(EngineError::User)?;
        if row.total.is_some() && info.total != row.total {
            return Err(EngineError::User(user_err(
                ErrorCode::FileChanged,
                format!(
                    "The new link points to a different file ({} instead of {}).",
                    info.total.map(shared::format_bytes).unwrap_or_else(|| "unknown size".into()),
                    row.total.map(shared::format_bytes).unwrap_or_default()
                ),
            )));
        }
        if let (Some(a), Some(b)) = (&row.etag, &info.etag) {
            if a != b {
                return Err(EngineError::User(user_err(
                    ErrorCode::FileChanged,
                    "The new link points to a different version of the file.",
                )));
            }
        }
        self.inner.store.set_url(id, new_url.trim())?;
        self.inner.store.set_state(id, DownloadState::Queued, None)?;
        self.inner.start_task(id);
        Ok(())
    }

    pub fn set_speed_limit(&self, id: DownloadId, limit: Option<u64>) -> Result<()> {
        let limit = limit.filter(|&l| l > 0);
        self.inner.store.set_speed_limit(id, limit)?;
        if let Some(a) = self.inner.active.lock().unwrap().get(&id) {
            a.live.limiter.set_rate(limit);
        }
        self.inner.emit_updated(id);
        Ok(())
    }

    /// Live progress for every running download.
    pub fn progress(&self) -> Vec<ProgressSnapshot> {
        let active = self.inner.active.lock().unwrap();
        active
            .iter()
            .map(|(id, a)| self.inner.snapshot(*id, a))
            .collect()
    }

    pub fn active_count(&self) -> usize {
        self.inner.active.lock().unwrap().len()
    }

    /// Stop every task and wait. Downloads keep their state so the next launch can recover them.
    pub async fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        self.inner.queue_kick.notify_one();
        // Cancel everything first, then wait, so tasks stop in parallel.
        let handles: Vec<JoinHandle<()>> = {
            let mut active = self.inner.active.lock().unwrap();
            active
                .values_mut()
                .filter_map(|a| {
                    *a.reason.lock().unwrap() = StopReason::Shutdown;
                    a.cancel.cancel();
                    a.task.take()
                })
                .collect()
        };
        for h in handles {
            let _ = h.await;
        }
    }

    // -- queues ------------------------------------------------------------------

    pub fn queues(&self) -> Result<Vec<Queue>> {
        self.inner.store.list_queues()
    }

    pub fn create_queue(&self, name: &str, max_concurrent: u32) -> Result<QueueId> {
        let id = self
            .inner
            .store
            .create_queue(name.trim(), max_concurrent.max(1))?;
        self.inner.emit(EngineEvent::QueuesChanged);
        Ok(id)
    }

    pub fn update_queue(&self, q: &Queue) -> Result<()> {
        if let Some(s) = &q.schedule {
            queue::parse_hhmm(&s.start).ok_or_else(|| invalid("Start time must be HH:MM."))?;
            if let Some(stop) = &s.stop {
                queue::parse_hhmm(stop).ok_or_else(|| invalid("Stop time must be HH:MM."))?;
            }
        }
        self.inner.store.update_queue(q)?;
        self.inner.emit(EngineEvent::QueuesChanged);
        self.inner.queue_kick.notify_one();
        Ok(())
    }

    pub fn delete_queue(&self, id: QueueId) -> Result<()> {
        if id == shared::MAIN_QUEUE_ID {
            return Err(invalid("The main queue can't be deleted."));
        }
        self.inner.store.delete_queue(id)?;
        self.inner.emit(EngineEvent::QueuesChanged);
        Ok(())
    }

    pub fn start_queue(&self, id: QueueId) -> Result<()> {
        self.inner.store.set_queue_running(id, true)?;
        self.inner.queue_runs.lock().unwrap().insert(id, 0);
        // Failed and paused items in the queue get another go.
        for r in self.inner.store.list_downloads()? {
            if r.queue_id == Some(id)
                && matches!(r.state, DownloadState::Paused | DownloadState::Failed)
            {
                self.inner.store.set_state(r.id, DownloadState::Queued, None)?;
                self.inner.emit_updated(r.id);
            }
        }
        self.inner.emit(EngineEvent::QueuesChanged);
        self.inner.queue_kick.notify_one();
        Ok(())
    }

    pub async fn stop_queue(&self, id: QueueId) -> Result<()> {
        self.inner.store.set_queue_running(id, false)?;
        queue::requeue_running(&self.inner, id).await;
        self.inner.emit(EngineEvent::QueuesChanged);
        Ok(())
    }

    pub fn move_to_queue(&self, ids: &[DownloadId], queue: Option<QueueId>) -> Result<()> {
        for &id in ids {
            self.inner.store.set_queue(id, queue)?;
            let row = self.inner.store.get_download(id)?;
            if queue.is_some() && matches!(row.state, DownloadState::Paused | DownloadState::Failed) {
                self.inner.store.set_state(id, DownloadState::Queued, None)?;
            }
            if queue.is_none() && row.state == DownloadState::Queued && !self.inner.is_active(id) {
                self.inner.store.set_state(id, DownloadState::Paused, None)?;
            }
            self.inner.emit_updated(id);
        }
        self.inner.queue_kick.notify_one();
        Ok(())
    }

    pub fn reorder_queue(&self, ids: &[DownloadId]) -> Result<()> {
        self.inner.store.reorder_queue(ids)?;
        for &id in ids {
            self.inner.emit_updated(id);
        }
        Ok(())
    }

    /// Internal access for the media module and tests.
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.inner
    }
}
