//! Media downloads through yt-dlp: the format picker (MED-2, MED-6) and the
//! Media settings tab.

use crate::{
    api::{call, call0},
    dialogs::Modal,
    state::{Dialog, Store},
};
use leptos::{prelude::*, task::spawn_local};
use serde::Deserialize;
use shared::*;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct MediaTools {
    pub ytdlp: Option<String>,
    pub ytdlp_version: Option<String>,
    pub ffmpeg: Option<String>,
    pub ffmpeg_version: Option<String>,
    pub js_runtime: Option<String>,
}

fn format_label(f: &MediaFormat) -> String {
    let kind = match (f.has_video(), f.has_audio()) {
        (true, true) => "video+audio",
        (true, false) => "video only",
        (false, true) => "audio only",
        _ => "other",
    };
    let size = f.filesize.map(|s| format!(" · {}", format_bytes(s))).unwrap_or_default();
    format!("{} · {} · {}{} [{}]", f.note, f.ext, kind, size, f.format_id)
}

#[component]
pub fn MediaDialog(url: String) -> impl IntoView {
    let st = expect_context::<Store>();
    let info = RwSignal::new(None::<Result<MediaInfo, String>>);
    let preset = RwSignal::new(st.settings.get_untracked().default_media_format);
    let explicit = RwSignal::new(String::new());
    let chosen = RwSignal::new(Vec::<bool>::new());
    let when = RwSignal::new("now".to_string());
    let busy = RwSignal::new(false);
    let installing = RwSignal::new(false);

    let fetch = {
        let url = url.clone();
        move || {
            info.set(None);
            let url = url.clone();
            spawn_local(async move {
                let r = call::<MediaInfo>("media_extract", serde_json::json!({ "url": url })).await;
                if let Ok(i) = &r {
                    chosen.set(vec![true; i.playlist.as_ref().map(|p| p.len()).unwrap_or(0)]);
                }
                info.set(Some(r));
            });
        }
    };
    fetch();
    let refetch = fetch.clone();

    let submit = move || {
        let Some(Ok(i)) = info.get_untracked() else { return };
        let start = match when.get_untracked().as_str() {
            "paused" => StartMode::Paused,
            q => q.strip_prefix("queue:").and_then(|x| x.parse().ok()).map(StartMode::Queue).unwrap_or(StartMode::Now),
        };
        let format = if explicit.get_untracked().is_empty() { preset.get_untracked() } else { explicit.get_untracked() };
        let targets: Vec<(String, String)> = match &i.playlist {
            Some(entries) => {
                let picks = chosen.get_untracked();
                entries.iter().zip(picks).filter(|(_, on)| *on).map(|(e, _)| (e.url.clone(), e.title.clone())).collect()
            }
            None => vec![(i.page_url.clone(), i.title.clone())],
        };
        if targets.is_empty() {
            st.error("Pick at least one item.");
            return;
        }
        busy.set(true);
        spawn_local(async move {
            let n = targets.len();
            let mut errors = vec![];
            for (page_url, title) in targets {
                let mut r = AddRequest::now(page_url.clone());
                r.start = start;
                r.media = Some(MediaSelection { page_url, format: format.clone(), title });
                if let Err(e) = call::<DownloadId>("add_download", serde_json::json!({ "request": r })).await {
                    errors.push(e);
                }
            }
            busy.set(false);
            if errors.is_empty() {
                st.dialog.set(Dialog::None);
                if n > 1 { st.info(format!("Added {n} items.")); }
            } else {
                st.error(errors.join("\n"));
            }
        });
    };

    let install = move || {
        installing.set(true);
        let refetch = refetch.clone();
        spawn_local(async move {
            match call0::<String>("media_install_ytdlp").await {
                Ok(v) => { st.info(format!("yt-dlp {v} installed.")); refetch(); }
                Err(e) => st.error(e),
            }
            installing.set(false);
        });
    };
    let queues = st.queues.get_untracked();

    view! {
        <Modal title="Get media".to_string() wide=true>
            {move || match info.get() {
                None => view! { <div class="loading">"Asking yt-dlp about this page… (this can take a few seconds)"</div> }.into_any(),
                Some(Err(e)) => {
                    let missing = e.contains("yt-dlp isn't installed") || e.contains("not found");
                    let install = install.clone();
                    view! {
                        <div class="form-error">{e.clone()}</div>
                        {missing.then(|| view! {
                            <div class="inline">
                                <button class="btn primary small" disabled=move || installing.get() on:click=move |_| install()>
                                    {move || if installing.get() { "Installing…" } else { "Download and install yt-dlp" }}
                                </button>
                                <button class="btn small ghost" on:click=move |_| st.dialog.set(Dialog::Settings("media".into()))>"Media settings"</button>
                            </div>
                        })}
                    }.into_any()
                }
                Some(Ok(i)) => {
                    let formats = i.formats.clone();
                    let playlist = i.playlist.clone();
                    view! {
                        <div class="media-head">
                            {i.thumbnail.clone().map(|t| view! { <img class="thumb" src=t alt="" /> })}
                            <div>
                                <div class="media-title">{i.title.clone()}</div>
                                <div class="muted">{
                                    let mut parts = vec![];
                                    if let Some(u) = &i.uploader { parts.push(u.clone()); }
                                    if let Some(d) = i.duration_secs { parts.push(format_duration(d as u64)); }
                                    if let Some(p) = &i.playlist { parts.push(format!("playlist, {} items", p.len())); }
                                    parts.join(" · ")
                                }</div>
                            </div>
                        </div>
                        <div class="presets">
                            {MEDIA_PRESETS.iter().map(|(key, label)| {
                                let k = key.to_string();
                                let k2 = k.clone();
                                let k3 = k.clone();
                                view! {
                                    <label class="preset" class:on=move || preset.get() == k2 && explicit.get().is_empty()>
                                        <input type="radio" name="preset" prop:checked=move || preset.get() == k && explicit.get().is_empty()
                                            on:change=move |_| { preset.set(k3.clone()); explicit.set(String::new()); } />
                                        {*label}
                                    </label>
                                }
                            }).collect_view()}
                        </div>
                        {(!formats.is_empty()).then(|| view! {
                            <div class="form-grid">
                                <label>"Exact format"</label>
                                <select class="field" on:change=move |e| explicit.set(event_target_value(&e))>
                                    <option value="" selected=true>"Use the preset above"</option>
                                    {formats.iter().rev().map(|f| view! { <option value=f.format_id.clone()>{format_label(f)}</option> }).collect_view()}
                                </select>
                            </div>
                        })}
                        {playlist.map(|entries| view! {
                            <div class="playlist">
                                <div class="inline">
                                    <button class="btn small ghost" on:click=move |_| chosen.update(|c| c.iter_mut().for_each(|x| *x = true))>"Select all"</button>
                                    <button class="btn small ghost" on:click=move |_| chosen.update(|c| c.iter_mut().for_each(|x| *x = false))>"Select none"</button>
                                </div>
                                {entries.into_iter().enumerate().map(|(i, e)| view! {
                                    <label class="check">
                                        <input type="checkbox" prop:checked=move || chosen.with(|c| c.get(i).copied().unwrap_or(false))
                                            on:change=move |ev| chosen.update(|c| if let Some(x) = c.get_mut(i) { *x = event_target_checked(&ev) }) />
                                        <span class="truncate">{e.title}</span>
                                    </label>
                                }).collect_view()}
                            </div>
                        })}
                    }.into_any()
                }
            }}
            <div class="modal-foot">
                <select class="field when" on:change=move |e| when.set(event_target_value(&e))>
                    <option value="now" selected=true>"Start now"</option>
                    {queues.into_iter().map(|q| view! { <option value=format!("queue:{}", q.id)>{format!("Add to {}", q.name)}</option> }).collect_view()}
                    <option value="paused">"Add paused"</option>
                </select>
                <div class="tb-spacer"></div>
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
                <button class="btn primary" disabled=move || busy.get() || !matches!(info.get(), Some(Ok(_))) on:click=move |_| submit()>"Download"</button>
            </div>
        </Modal>
    }
}

pub fn media_settings(st: Store, d: RwSignal<Settings>) -> impl IntoView {
    let tools = RwSignal::new(None::<MediaTools>);
    let busy = RwSignal::new(false);
    let load = move || spawn_local(async move {
        if let Ok(t) = call0::<MediaTools>("media_tools").await {
            tools.set(Some(t));
        }
    });
    load();
    let browsers = [("", "Don't use browser cookies"), ("chrome", "Chrome"), ("firefox", "Firefox"), ("edge", "Edge"), ("safari", "Safari"), ("brave", "Brave")];
    view! {
        <div class="tools">
            {move || match tools.get() {
                None => view! { <span class="muted">"Looking for yt-dlp and ffmpeg…"</span> }.into_any(),
                Some(t) => view! {
                    <div class="form-grid">
                        <label>"yt-dlp"</label>
                        <span>{match (&t.ytdlp, &t.ytdlp_version) {
                            (Some(p), Some(v)) => format!("{v} — {p}"),
                            (Some(p), None) => p.clone(),
                            _ => "Not found".into(),
                        }}</span>
                        <label>"ffmpeg"</label>
                        <span>{match (&t.ffmpeg, &t.ffmpeg_version) {
                            (Some(p), Some(v)) => format!("{v} — {p}"),
                            (Some(p), None) => p.clone(),
                            _ => "Not found: needed to merge separate video and audio".into(),
                        }}</span>
                        <label>"JavaScript runtime"</label>
                        <span>{t.js_runtime.clone().unwrap_or_else(|| "Not found (some YouTube formats may be missing)".into())}</span>
                    </div>
                }.into_any(),
            }}
            <div class="inline">
                <button class="btn small" disabled=move || busy.get() on:click=move |_| {
                    busy.set(true);
                    spawn_local(async move {
                        match call0::<String>("media_install_ytdlp").await {
                            Ok(v) => st.info(format!("yt-dlp {v} is ready.")),
                            Err(e) => st.error(e),
                        }
                        busy.set(false);
                        load();
                    });
                }>{move || if busy.get() { "Working…" } else { "Download / update yt-dlp" }}</button>
            </div>
        </div>
        <div class="form-grid">
            <label>"yt-dlp path"</label>
            <input class="field" type="text" placeholder="Automatic"
                prop:value=move || d.with(|s| s.ytdlp_path.clone().unwrap_or_default())
                on:input=move |e| { let v = event_target_value(&e); d.update(|s| s.ytdlp_path = (!v.trim().is_empty()).then_some(v)) } />
            <label>"ffmpeg path"</label>
            <input class="field" type="text" placeholder="Automatic"
                prop:value=move || d.with(|s| s.ffmpeg_path.clone().unwrap_or_default())
                on:input=move |e| { let v = event_target_value(&e); d.update(|s| s.ffmpeg_path = (!v.trim().is_empty()).then_some(v)) } />
            <label>"Login cookies"</label>
            <select class="field" on:change=move |e| { let v = event_target_value(&e); d.update(|s| s.cookies_from_browser = (!v.is_empty()).then_some(v)) }>
                {browsers.into_iter().map(|(v, l)| view! {
                    <option value=v selected=move || d.with(|s| s.cookies_from_browser.as_deref().unwrap_or("") == v)>{l}</option>
                }).collect_view()}
            </select>
            <label>"Default quality"</label>
            <select class="field" on:change=move |e| d.update(|s| s.default_media_format = event_target_value(&e))>
                {MEDIA_PRESETS.iter().map(|(k, l)| view! {
                    <option value=*k selected=move || d.with(|s| s.default_media_format == *k)>{*l}</option>
                }).collect_view()}
            </select>
        </div>
        <p class="muted small">"Downloading media is your responsibility under each site's terms."</p>
    }
}
