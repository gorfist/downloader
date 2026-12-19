//! App-wide reactive state, shared through context.

use crate::api::{call, call0};
use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;
use shared::*;
use std::collections::{BTreeSet, HashMap};

#[derive(Debug, Clone, PartialEq)]
pub enum Filter {
    All,
    Status(StatusFilter),
    Category(String),
    Queue(QueueId),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusFilter {
    Downloading,
    Queued,
    Paused,
    Completed,
    Failed,
}

impl StatusFilter {
    pub const ALL: [StatusFilter; 5] = [
        Self::Downloading,
        Self::Queued,
        Self::Paused,
        Self::Completed,
        Self::Failed,
    ];

    pub fn matches(self, s: DownloadState) -> bool {
        match self {
            Self::Downloading => s.is_active(),
            Self::Queued => s == DownloadState::Queued,
            Self::Paused => s == DownloadState::Paused,
            Self::Completed => s == DownloadState::Completed,
            Self::Failed => s == DownloadState::Failed,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Downloading => "Downloading",
            Self::Queued => "Queued",
            Self::Paused => "Paused",
            Self::Completed => "Completed",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Progress,
    Status,
    Added,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
    None,
    /// Add dialog, pre-filled with URLs (one per line).
    Add(String),
    /// Settings, opened on a tab.
    Settings(String),
    Queues(Option<QueueId>),
    Refresh(DownloadId),
    Delete(Vec<DownloadId>),
    SpeedLimit(Vec<DownloadId>),
    Countdown { name: String, action: OnComplete },
    /// Media format picker for a page URL.
    Media(String),
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct AppInfo {
    pub version: String,
    pub data_dir: String,
    pub log_dir: String,
    pub default_download_dir: String,
    pub platform: String,
}

/// A newer version announced by the update server.
#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UpdateInfo {
    pub version: String,
    pub current_version: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available(UpdateInfo),
    /// Bytes downloaded and the total, when known.
    Downloading(UpdateInfo, u64, Option<u64>),
    /// Downloads are paused and the app is about to restart.
    Installing,
    Failed(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Toast {
    pub text: String,
    pub error: bool,
    pub serial: u32,
}

#[derive(Clone, Copy)]
pub struct Store {
    pub downloads: RwSignal<Vec<DownloadSummary>>,
    pub progress: RwSignal<HashMap<DownloadId, ProgressSnapshot>>,
    pub queues: RwSignal<Vec<Queue>>,
    pub settings: RwSignal<Settings>,
    pub info: RwSignal<Option<AppInfo>>,
    pub update: RwSignal<UpdateState>,
    pub selected: RwSignal<BTreeSet<DownloadId>>,
    pub anchor: RwSignal<Option<DownloadId>>,
    pub filter: RwSignal<Filter>,
    pub search: RwSignal<String>,
    pub sort: RwSignal<(SortKey, bool)>,
    pub dialog: RwSignal<Dialog>,
    pub toast: RwSignal<Option<Toast>>,
    pub menu: RwSignal<Option<(i32, i32)>>,
}

impl Store {
    pub fn new() -> Self {
        Self {
            downloads: RwSignal::new(Vec::new()),
            progress: RwSignal::new(HashMap::new()),
            queues: RwSignal::new(Vec::new()),
            settings: RwSignal::new(Settings::default()),
            info: RwSignal::new(None),
            update: RwSignal::new(UpdateState::Idle),
            selected: RwSignal::new(BTreeSet::new()),
            anchor: RwSignal::new(None),
            filter: RwSignal::new(Filter::All),
            search: RwSignal::new(String::new()),
            sort: RwSignal::new((SortKey::Added, false)),
            dialog: RwSignal::new(Dialog::None),
            toast: RwSignal::new(None),
            menu: RwSignal::new(None),
        }
    }

    pub fn load(self) {
        spawn_local(async move {
            match call0::<Vec<DownloadSummary>>("list_downloads").await {
                Ok(v) => self.downloads.set(v),
                Err(e) => self.error(e),
            }
        });
        self.load_queues();
        self.load_settings();
        spawn_local(async move {
            if let Ok(info) = call0::<AppInfo>("app_info").await {
                self.info.set(Some(info));
            }
        });
        // An update the launch check found before the page loaded.
        spawn_local(async move {
            if let Ok(Some(u)) = call0::<Option<UpdateInfo>>("pending_update").await {
                self.update_available(u);
            }
        });
    }

    pub fn update_available(self, info: UpdateInfo) {
        let busy = self.update.with_untracked(|u| {
            matches!(u, UpdateState::Downloading(..) | UpdateState::Installing)
        });
        if !busy {
            self.update.set(UpdateState::Available(info));
        }
    }

    pub fn check_update(self) {
        self.update.set(UpdateState::Checking);
        spawn_local(async move {
            self.update.set(match call0::<Option<UpdateInfo>>("check_update").await {
                Ok(Some(u)) => UpdateState::Available(u),
                Ok(None) => UpdateState::UpToDate,
                Err(e) => UpdateState::Failed(e),
            });
        });
    }

    /// Download and install the available update; the app then restarts.
    pub fn install_update(self) {
        let UpdateState::Available(info) = self.update.get_untracked() else {
            return;
        };
        self.update.set(UpdateState::Downloading(info.clone(), 0, None));
        spawn_local(async move {
            match call0::<bool>("install_update").await {
                Ok(true) => self.update.set(UpdateState::Installing),
                // Cancelled because downloads are running.
                Ok(false) => self.update.set(UpdateState::Available(info)),
                Err(e) => self.update.set(UpdateState::Failed(e)),
            }
        });
    }

    pub fn load_queues(self) {
        spawn_local(async move {
            if let Ok(q) = call0::<Vec<Queue>>("list_queues").await {
                self.queues.set(q);
            }
        });
    }

    pub fn load_settings(self) {
        spawn_local(async move {
            if let Ok(s) = call0::<Settings>("get_settings").await {
                self.settings.set(s);
            }
        });
    }

    pub fn apply(self, ev: EngineEvent) {
        match ev {
            EngineEvent::Added { download } => self.downloads.update(|v| {
                if !v.iter().any(|d| d.id == download.id) {
                    v.push(download);
                }
            }),
            EngineEvent::Updated { download } => {
                if !download.state.is_active() {
                    self.progress.update(|p| {
                        p.remove(&download.id);
                    });
                }
                self.downloads.update(|v| match v.iter_mut().find(|d| d.id == download.id) {
                    Some(d) => *d = download,
                    None => v.push(download),
                });
            }
            EngineEvent::Removed { id } => {
                self.downloads.update(|v| v.retain(|d| d.id != id));
                self.selected.update(|s| {
                    s.remove(&id);
                });
                self.progress.update(|p| {
                    p.remove(&id);
                });
            }
            EngineEvent::QueuesChanged => self.load_queues(),
            EngineEvent::SettingsChanged => self.load_settings(),
            EngineEvent::Completed { .. }
            | EngineEvent::Failed { .. }
            | EngineEvent::QueueFinished { .. } => {}
        }
    }

    pub fn set_progress(self, list: Vec<ProgressSnapshot>) {
        self.progress
            .set(list.into_iter().map(|p| (p.id, p)).collect());
    }

    pub fn info(self, text: impl Into<String>) {
        self.show_toast(text.into(), false);
    }

    pub fn error(self, text: impl Into<String>) {
        self.show_toast(text.into(), true);
    }

    fn show_toast(self, text: String, error: bool) {
        let serial = self
            .toast
            .with_untracked(|t| t.as_ref().map(|t| t.serial + 1).unwrap_or(1));
        self.toast.set(Some(Toast {
            text,
            error,
            serial,
        }));
        let toast = self.toast;
        set_timeout(
            move || {
                if toast.with_untracked(|t| t.as_ref().map(|t| t.serial)) == Some(serial) {
                    toast.set(None);
                }
            },
            std::time::Duration::from_millis(if error { 6000 } else { 3000 }),
        );
    }

    /// Run a command; show its error as a toast.
    pub fn run(self, cmd: &'static str, args: serde_json::Value) {
        spawn_local(async move {
            if let Err(e) = call::<()>(cmd, args).await {
                self.error(e);
            }
        });
    }

    pub fn selected_ids(self) -> Vec<DownloadId> {
        self.selected.with_untracked(|s| s.iter().copied().collect())
    }

    pub fn get(self, id: DownloadId) -> Option<DownloadSummary> {
        self.downloads
            .with_untracked(|v| v.iter().find(|d| d.id == id).cloned())
    }

    /// The selected download when exactly one is selected (tracked).
    pub fn single_selected(self) -> Option<DownloadSummary> {
        let ids = self.selected.get();
        if ids.len() != 1 {
            return None;
        }
        let id = *ids.iter().next().unwrap();
        self.downloads
            .with(|v| v.iter().find(|d| d.id == id).cloned())
    }

    pub fn queue_name(self, id: QueueId) -> String {
        self.queues.with(|q| {
            q.iter()
                .find(|x| x.id == id)
                .map(|x| x.name.clone())
                .unwrap_or_else(|| "Queue".into())
        })
    }

    pub fn pause(self, ids: Vec<DownloadId>) {
        self.run("pause", serde_json::json!({ "ids": ids }));
    }

    pub fn start(self, ids: Vec<DownloadId>) {
        self.run("start", serde_json::json!({ "ids": ids }));
    }

    /// Resume the selection if anything in it is stopped, else pause it.
    pub fn toggle_selected(self) {
        let ids = self.selected_ids();
        if ids.is_empty() {
            return;
        }
        let any_active = ids
            .iter()
            .filter_map(|&id| self.get(id))
            .any(|d| d.state.is_active() || d.state == DownloadState::Queued);
        if any_active {
            self.pause(ids);
        } else {
            let startable: Vec<_> = ids
                .into_iter()
                .filter(|&id| {
                    self.get(id)
                        .is_some_and(|d| d.state != DownloadState::Completed)
                })
                .collect();
            if !startable.is_empty() {
                self.start(startable);
            }
        }
    }
}
