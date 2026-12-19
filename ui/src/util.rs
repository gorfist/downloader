//! Small view helpers: icons, formatting, live numbers.

use crate::state::Store;
use leptos::prelude::*;
use shared::*;

pub fn icon(name: &'static str) -> impl IntoView {
    let d = match name {
        "plus" => "M12 5v14M5 12h14",
        "play" => "M7 5l11 7-11 7z",
        "pause" => "M8 5v14M16 5v14",
        "stop" => "M6 6h12v12H6z",
        "trash" => "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13",
        "queue" => "M4 6h16M4 12h10M4 18h7M17 15l4 3-4 3z",
        "gear" => "M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zM19.4 15a1.7 1.7 0 0 0 .3 1.8l.1.1a2 2 0 1 1-2.8 2.8l-.1-.1a1.7 1.7 0 0 0-1.8-.3 1.7 1.7 0 0 0-1 1.5V21a2 2 0 1 1-4 0v-.1a1.7 1.7 0 0 0-1.1-1.5 1.7 1.7 0 0 0-1.8.3l-.1.1a2 2 0 1 1-2.8-2.8l.1-.1a1.7 1.7 0 0 0 .3-1.8 1.7 1.7 0 0 0-1.5-1H3a2 2 0 1 1 0-4h.1a1.7 1.7 0 0 0 1.5-1.1 1.7 1.7 0 0 0-.3-1.8l-.1-.1a2 2 0 1 1 2.8-2.8l.1.1a1.7 1.7 0 0 0 1.8.3H9a1.7 1.7 0 0 0 1-1.5V3a2 2 0 1 1 4 0v.1a1.7 1.7 0 0 0 1 1.5 1.7 1.7 0 0 0 1.8-.3l.1-.1a2 2 0 1 1 2.8 2.8l-.1.1a1.7 1.7 0 0 0-.3 1.8V9a1.7 1.7 0 0 0 1.5 1H21a2 2 0 1 1 0 4h-.1a1.7 1.7 0 0 0-1.5 1z",
        "search" => "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM21 21l-5-5",
        "folder" => "M3 6a1 1 0 0 1 1-1h5l2 2h9a1 1 0 0 1 1 1v10a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1z",
        "refresh" => "M20 11a8 8 0 1 0-2.3 5.7M20 5v6h-6",
        "speed" => "M12 14l4-4M4 18a9 9 0 1 1 16 0",
        "down" => "M12 4v12M7 11l5 5 5-5M5 20h14",
        "check" => "M5 12l5 5 9-10",
        "x" => "M6 6l12 12M18 6L6 18",
        "up" => "M12 19V5M5 12l7-7 7 7",
        "film" => "M4 5h16v14H4zM8 5v14M16 5v14M4 9h4M16 9h4M4 15h4M16 15h4",
        _ => "",
    };
    view! {
        <svg class="icon" viewBox="0 0 24 24" fill="none" stroke="currentColor"
            stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d=d />
        </svg>
    }
}

/// Live numbers for a download: progress snapshot if running, else stored values.
#[derive(Clone, PartialEq)]
pub struct LiveView {
    pub downloaded: u64,
    pub total: Option<u64>,
    pub speed: u64,
    pub eta: Option<u64>,
    pub connections: u32,
}

pub fn live(st: Store, d: &DownloadSummary) -> LiveView {
    st.progress.with(|p| match p.get(&d.id) {
        Some(p) => LiveView {
            downloaded: p.downloaded,
            total: p.total.or(d.total),
            speed: p.speed,
            eta: p.eta_secs,
            connections: p.connections,
        },
        None => LiveView {
            downloaded: d.downloaded,
            total: d.total,
            speed: 0,
            eta: None,
            connections: 0,
        },
    })
}

pub fn percent(downloaded: u64, total: Option<u64>) -> Option<f64> {
    match total {
        Some(0) => Some(100.0),
        Some(t) => Some((downloaded as f64 / t as f64 * 100.0).min(100.0)),
        None => None,
    }
}

pub fn ext_of(name: &str) -> String {
    name.rsplit_once('.')
        .map(|(_, e)| e.to_ascii_uppercase())
        .filter(|e| e.len() <= 4)
        .unwrap_or_default()
}

pub fn host_of(url: &str) -> String {
    url.split("://")
        .nth(1)
        .and_then(|r| r.split('/').next())
        .unwrap_or("")
        .to_string()
}

pub fn date_label(ts: i64) -> String {
    let d = js_sys::Date::new(&wasm_bindgen::JsValue::from_f64(ts as f64 * 1000.0));
    let now = js_sys::Date::new_0();
    let same_day = d.get_full_year() == now.get_full_year()
        && d.get_month() == now.get_month()
        && d.get_date() == now.get_date();
    if same_day {
        format!("{:02}:{:02}", d.get_hours(), d.get_minutes())
    } else {
        const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
        let m = MONTHS[(d.get_month() as usize).min(11)];
        if d.get_full_year() == now.get_full_year() {
            format!("{m} {}", d.get_date())
        } else {
            format!("{m} {}, {}", d.get_date(), d.get_full_year())
        }
    }
}

pub fn status_text(d: &DownloadSummary, _l: &LiveView) -> String {
    match d.state {
        DownloadState::Failed => d
            .error
            .as_ref()
            .map(|e| match e.code {
                ErrorCode::Forbidden => "Link expired?".to_string(),
                ErrorCode::FileChanged => "File changed".to_string(),
                ErrorCode::AuthRequired => "Login needed".to_string(),
                ErrorCode::DiskFull => "Disk full".to_string(),
                ErrorCode::NotFound => "Not found".to_string(),
                _ => "Failed".to_string(),
            })
            .unwrap_or_else(|| "Failed".into()),
        // Started outside a queue, waiting for a free download slot.
        DownloadState::Queued if d.queue_id.is_none() => "Waiting".to_string(),
        s => s.label().to_string(),
    }
}

pub fn status_class(s: DownloadState) -> &'static str {
    match s {
        DownloadState::Completed => "st-done",
        DownloadState::Failed => "st-failed",
        DownloadState::Paused => "st-paused",
        DownloadState::Queued => "st-queued",
        _ => "st-active",
    }
}

pub fn parse_speed_kb(s: &str) -> Option<u64> {
    let v: f64 = s.trim().parse().ok()?;
    (v > 0.0).then(|| (v * 1024.0) as u64)
}

pub fn kb_string(bytes: Option<u64>) -> String {
    bytes.map(|b| (b / 1024).to_string()).unwrap_or_default()
}

/// URLs in pasted text, one per whitespace-separated token.
pub fn urls_in(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';')))
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .map(String::from)
        .collect()
}
