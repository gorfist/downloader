//! Clipboard monitoring (CLIP-1..5): when a download link is copied, offer
//! to download it in a small prompt that doesn't take focus.
//!
//! Change detection is cheap and never reads the contents: the macOS
//! pasteboard change counter, the Windows clipboard sequence number. The text
//! is only read after a change, and it is never logged.

use crate::{AppState, system};
use engine::shared::{AddRequest, Settings};
use std::{
    collections::HashSet,
    sync::{Mutex, OnceLock},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

struct Watch {
    /// URLs already offered this session.
    seen: HashSet<String>,
    /// Text the app itself put on the clipboard.
    own: Option<String>,
    /// URL waiting for an answer in the prompt window.
    pending: Option<String>,
}

fn watch() -> &'static Mutex<Watch> {
    static W: OnceLock<Mutex<Watch>> = OnceLock::new();
    W.get_or_init(|| {
        Mutex::new(Watch {
            seen: HashSet::new(),
            own: None,
            pending: None,
        })
    })
}

pub fn read_text() -> Option<String> {
    arboard::Clipboard::new().ok()?.get_text().ok()
}

pub fn write_text(text: &str) -> Result<(), String> {
    watch().lock().unwrap().own = Some(text.to_string());
    arboard::Clipboard::new()
        .and_then(|mut c| c.set_text(text.to_string()))
        .map_err(|e| e.to_string())
}

/// All http(s) URLs in a text, one per whitespace-separated token.
pub fn extract_urls(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(|t| t.trim_matches(|c: char| matches!(c, '"' | '\'' | '<' | '>' | ',' | ';')))
        .filter(|t| t.starts_with("http://") || t.starts_with("https://"))
        .filter(|t| url::Url::parse(t).is_ok())
        .map(String::from)
        .collect()
}

/// CLIP-3: the whole clipboard is one or more URLs, each a monitored file
/// type or a media site.
pub fn matching_urls(text: &str, settings: &Settings) -> Vec<String> {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.is_empty() || tokens.len() > 50 {
        return Vec::new();
    }
    let urls = extract_urls(text);
    if urls.len() != tokens.len() {
        return Vec::new(); // not just links
    }
    let exts = settings.monitored_extensions();
    urls.into_iter()
        .filter(|u| {
            let Ok(parsed) = url::Url::parse(u) else {
                return false;
            };
            let host = parsed.host_str().unwrap_or("");
            if settings.is_media_host(host) {
                return true;
            }
            let last = parsed
                .path_segments()
                .and_then(|mut s| s.next_back())
                .unwrap_or("")
                .to_ascii_lowercase();
            last.rsplit_once('.')
                .is_some_and(|(_, ext)| exts.iter().any(|e| e == ext))
        })
        .collect()
}

#[cfg(target_os = "macos")]
fn change_count() -> i64 {
    use objc2_app_kit::NSPasteboard;
    #[allow(unused_unsafe)]
    unsafe {
        NSPasteboard::generalPasteboard().changeCount() as i64
    }
}

#[cfg(windows)]
fn change_count() -> i64 {
    unsafe { windows_sys::Win32::System::DataExchange::GetClipboardSequenceNumber() as i64 }
}

#[cfg(not(any(target_os = "macos", windows)))]
fn change_count() -> i64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    read_text().unwrap_or_default().hash(&mut h);
    h.finish() as i64
}

pub fn start(app: AppHandle) {
    std::thread::Builder::new()
        .name("clipboard-watch".into())
        .spawn(move || {
            let mut last = change_count();
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let now = change_count();
                if now == last {
                    continue;
                }
                last = now;
                let settings = app.state::<AppState>().engine.settings();
                if !settings.clipboard_monitor {
                    continue;
                }
                let Some(text) = read_text() else { continue };
                {
                    let mut w = watch().lock().unwrap();
                    if w.own.as_deref() == Some(text.as_str()) {
                        w.own = None;
                        continue;
                    }
                }
                let urls = matching_urls(&text, &settings);
                let fresh: Vec<String> = {
                    let mut w = watch().lock().unwrap();
                    urls.into_iter().filter(|u| w.seen.insert(u.clone())).collect()
                };
                if fresh.is_empty() {
                    continue;
                }
                tracing::info!(count = fresh.len(), "download link copied");
                if fresh.len() == 1 {
                    show_prompt(&app, fresh[0].clone());
                } else {
                    // Several links: batch add in the main window.
                    system::show_main(&app);
                    let _ = app.emit("open-add", fresh.join("\n"));
                }
            }
        })
        .expect("spawn clipboard thread");
}

fn show_prompt(app: &AppHandle, url: String) {
    watch().lock().unwrap().pending = Some(url);
    let app2 = app.clone();
    let _ = app.run_on_main_thread(move || {
        let app = app2;
        if let Some(w) = app.get_webview_window("prompt") {
            let _ = w.emit("prompt-url", ());
            let _ = w.show();
            return;
        }
        let (w, h) = (380.0, 132.0);
        let mut builder = WebviewWindowBuilder::new(&app, "prompt", WebviewUrl::App("index.html#prompt".into()))
            .title("Download?")
            .inner_size(w, h)
            .resizable(false)
            .decorations(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .focused(false)
            .visible(true);
        if let Ok(Some(m)) = app.primary_monitor() {
            let scale = m.scale_factor();
            let size = m.size().to_logical::<f64>(scale);
            let pos = m.position().to_logical::<f64>(scale);
            builder = builder.position(pos.x + size.width - w - 16.0, pos.y + size.height - h - 64.0);
        }
        if let Err(e) = builder.build() {
            tracing::warn!("prompt window: {e}");
        }
    });
}

pub fn pending(_app: &AppHandle) -> Option<String> {
    watch().lock().unwrap().pending.clone()
}

pub fn answer(app: &AppHandle, url: &str, action: &str) -> Result<(), String> {
    watch().lock().unwrap().pending = None;
    if let Some(w) = app.get_webview_window("prompt") {
        let _ = w.close();
    }
    let state = app.state::<AppState>();
    let is_media = url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| state.engine.settings().is_media_host(h)))
        .unwrap_or(false);
    match action {
        "download" if !is_media => {
            state
                .engine
                .add(AddRequest::now(url))
                .map(|_| ())
                .map_err(|e| e.to_string())
        }
        "download" | "options" => {
            system::show_main(app);
            let _ = app.emit("open-add", url.to_string());
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_only_download_links() {
        let s = Settings::default();
        assert_eq!(
            matching_urls("https://example.com/files/setup.exe", &s),
            vec!["https://example.com/files/setup.exe"]
        );
        assert_eq!(matching_urls("https://www.youtube.com/watch?v=x", &s).len(), 1);
        assert!(matching_urls("https://example.com/page", &s).is_empty());
        assert!(matching_urls("see https://example.com/a.zip", &s).is_empty());
        assert!(matching_urls("just text", &s).is_empty());
        assert_eq!(
            matching_urls("https://a.com/1.zip\nhttps://a.com/2.zip", &s).len(),
            2
        );
    }
}
