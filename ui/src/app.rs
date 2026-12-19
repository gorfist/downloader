//! Main window: toolbar, sidebar, list, details, status bar.

use crate::{
    api::{self, call0},
    dialogs::{ContextMenu, DialogHost, ToastView},
    details::Details,
    list::DownloadList,
    state::{Dialog, Filter, StatusFilter, Store, UpdateInfo, UpdateState},
    util::{icon, urls_in},
};
use leptos::{ev, prelude::*, task::spawn_local};
use shared::*;
use wasm_bindgen::JsCast;

#[component]
pub fn App() -> impl IntoView {
    let st = Store::new();
    provide_context(st);
    st.load();

    api::listen::<EngineEvent>("engine-event", move |ev| {
        if let Ok(v) = serde_json::to_value(&ev) {
            let kind = v.get("type").and_then(|t| t.as_str()).unwrap_or("?").to_string();
            api::log("debug", &format!("event {kind}"));
        }
        st.apply(ev)
    });
    let ticks = StoredValue::new(0u32);
    api::listen::<Vec<ProgressSnapshot>>("progress", move |p| {
        ticks.update_value(|t| *t += 1);
        if ticks.get_value() % 10 == 1 {
            if let Some(x) = p.first() {
                api::log("debug", &format!("progress {} bytes, {} B/s, {} conns, {} segments", x.downloaded, x.speed, x.connections, x.segments.len()));
            }
        }
        st.set_progress(p)
    });
    // Debug-build self test (see DOWNLOADER_SELFTEST_URL in the app).
    api::listen::<(String, String)>("selftest-add", move |(url, dir)| {
        let mut r = AddRequest::now(url);
        r.dest_dir = (!dir.is_empty()).then_some(dir);
        spawn_local(async move {
            match api::call::<DownloadId>("add_download", serde_json::json!({ "request": r })).await {
                Ok(id) => api::log("info", &format!("selftest: added download {id}")),
                Err(e) => api::log("error", &format!("selftest: add failed: {e}")),
            }
        });
    });
    api::listen::<()>("resync", move |_| st.load());
    api::listen::<String>("open-add", move |urls| st.dialog.set(Dialog::Add(urls)));
    api::listen::<String>("open-settings", move |tab| st.dialog.set(Dialog::Settings(tab)));
    api::listen::<String>("toast", move |t| st.error(t));
    api::listen::<(String, OnComplete)>("power-countdown", move |(name, action)| {
        st.dialog.set(Dialog::Countdown { name, action })
    });
    api::listen::<UpdateInfo>("update-available", move |u| st.update_available(u));
    api::listen::<(u64, Option<u64>)>("update-progress", move |(done, total)| {
        st.update.update(|u| {
            if let UpdateState::Downloading(_, d, t) = u {
                *d = done;
                *t = total;
            }
        })
    });
    api::listen::<()>("update-installing", move |_| st.update.set(UpdateState::Installing));

    // Keyboard shortcuts (UI-10).
    let _keys = window_event_listener(ev::keydown, move |e: web_sys::KeyboardEvent| {
        let in_field = e
            .target()
            .and_then(|t| t.dyn_into::<web_sys::Element>().ok())
            .is_some_and(|el| matches!(el.tag_name().as_str(), "INPUT" | "TEXTAREA" | "SELECT"));
        let dialog_open = st.dialog.with_untracked(|d| *d != Dialog::None);
        let cmd = e.meta_key() || e.ctrl_key();
        if e.key() == "Escape" {
            st.menu.set(None);
            if dialog_open {
                st.dialog.set(Dialog::None);
            }
            return;
        }
        if in_field || dialog_open {
            return;
        }
        match (cmd, e.key().as_str()) {
            (true, "n") => {
                e.prevent_default();
                open_add_from_clipboard(st);
            }
            (true, ",") => {
                e.prevent_default();
                st.dialog.set(Dialog::Settings("general".into()));
            }
            (true, "a") => {
                e.prevent_default();
                let ids = crate::list::visible_ids(st);
                st.selected.set(ids.into_iter().collect());
            }
            (true, "o") => {
                e.prevent_default();
                if let Some(d) = st.single_selected() {
                    if d.state == DownloadState::Completed {
                        st.run("open_file", serde_json::json!({ "id": d.id }));
                    }
                }
            }
            (true, "v") => {
                // ADD-7: paste links straight into the list.
                e.prevent_default();
                open_add_from_clipboard(st);
            }
            (false, " ") => {
                e.prevent_default();
                st.toggle_selected();
            }
            (false, "Delete") | (false, "Backspace") => {
                let ids = st.selected_ids();
                if !ids.is_empty() {
                    e.prevent_default();
                    st.dialog.set(Dialog::Delete(ids));
                }
            }
            _ => {}
        }
    });
    let _click = window_event_listener(ev::click, move |_| st.menu.set(None));

    // ADD-6: drop links (or a .txt of links) onto the window.
    let on_drop = move |e: web_sys::DragEvent| {
        e.prevent_default();
        let Some(dt) = e.data_transfer() else { return };
        let text = dt
            .get_data("text/uri-list")
            .ok()
            .filter(|s| !s.is_empty())
            .or_else(|| dt.get_data("text/plain").ok())
            .unwrap_or_default();
        let urls = urls_in(&text);
        if !urls.is_empty() {
            st.dialog.set(Dialog::Add(urls.join("\n")));
            return;
        }
        if let Some(file) = dt.files().and_then(|f| f.get(0)) {
            spawn_local(async move {
                let text = wasm_bindgen_futures::JsFuture::from(file.text())
                    .await
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default();
                let urls = urls_in(&text);
                if urls.is_empty() {
                    st.error("No links found in that file.");
                } else {
                    st.dialog.set(Dialog::Add(urls.join("\n")));
                }
            });
        }
    };

    view! {
        <div class="app"
            on:dragover=move |e: web_sys::DragEvent| e.prevent_default()
            on:drop=on_drop
        >
            <Toolbar />
            <div class="body">
                <Sidebar />
                <main class="main">
                    <DownloadList />
                    <Details />
                </main>
            </div>
            <StatusBar />
            <DialogHost />
            <ContextMenu />
            <ToastView />
        </div>
    }
}

pub fn open_add_from_clipboard(st: Store) {
    spawn_local(async move {
        let urls = call0::<Vec<String>>("clipboard_urls").await.unwrap_or_default();
        st.dialog.set(Dialog::Add(urls.join("\n")));
    });
}

#[component]
fn Toolbar() -> impl IntoView {
    let st = expect_context::<Store>();
    let has_sel = move || st.selected.with(|s| !s.is_empty());
    let can_resume = move || {
        let ids = st.selected.get();
        st.downloads.with(|v| {
            v.iter().any(|d| {
                ids.contains(&d.id)
                    && matches!(
                        d.state,
                        DownloadState::Paused | DownloadState::Failed | DownloadState::Queued
                    )
            })
        })
    };
    let can_pause = move || {
        let ids = st.selected.get();
        st.downloads
            .with(|v| v.iter().any(|d| ids.contains(&d.id) && (d.state.is_active() || d.state == DownloadState::Queued)))
    };
    let limit = move || st.settings.with(|s| s.global_speed_limit);
    let new_version = move || {
        st.update.with(|u| match u {
            UpdateState::Available(i) | UpdateState::Downloading(i, ..) => Some(i.version.clone()),
            _ => None,
        })
    };

    view! {
        <header class="toolbar">
            <button class="btn primary" title="Add download (⌘N)" on:click=move |_| open_add_from_clipboard(st)>
                {icon("plus")} <span>"Add URL"</span>
            </button>
            <div class="tb-group">
                <button class="btn ghost" title="Resume" disabled=move || !can_resume()
                    on:click=move |_| st.start(st.selected_ids())>
                    {icon("play")} <span>"Resume"</span>
                </button>
                <button class="btn ghost" title="Pause" disabled=move || !can_pause()
                    on:click=move |_| st.pause(st.selected_ids())>
                    {icon("pause")} <span>"Pause"</span>
                </button>
                <button class="btn ghost" title="Pause all"
                    on:click=move |_| st.run("pause_all", serde_json::json!({}))>
                    {icon("stop")} <span>"Pause all"</span>
                </button>
                <button class="btn ghost" title="Remove (Delete)" disabled=move || !has_sel()
                    on:click=move |_| st.dialog.set(Dialog::Delete(st.selected_ids()))>
                    {icon("trash")} <span>"Remove"</span>
                </button>
                <button class="btn ghost keep-label" title="Remove everything in this list"
                    disabled=move || st.downloads.with(|v| v.is_empty())
                    on:click=move |_| {
                        let ids = crate::list::visible_ids(st);
                        if ids.is_empty() {
                            st.info("Nothing to remove in this list.");
                        } else {
                            st.dialog.set(Dialog::Delete(ids));
                        }
                    }>
                    {icon("trash")} <span>"Remove all"</span>
                </button>
            </div>
            <div class="tb-group">
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::Queues(None))>
                    {icon("queue")} <span>"Queues"</span>
                </button>
                <button class="btn ghost" title="Settings (⌘,)"
                    on:click=move |_| st.dialog.set(Dialog::Settings("general".into()))>
                    {icon("gear")} <span>"Settings"</span>
                </button>
            </div>
            <div class="tb-spacer"></div>
            {move || new_version().map(|v| view! {
                <button class="limit-pill update" title="Install the new version"
                    on:click=move |_| st.dialog.set(Dialog::Settings("advanced".into()))>
                    {icon("down")} {format!("Update to {v}")}
                </button>
            })}
            <button class="limit-pill" class:on=move || limit().is_some()
                title="Global speed limit"
                on:click=move |_| st.dialog.set(Dialog::Settings("speed".into()))>
                {icon("speed")}
                {move || match limit() {
                    Some(l) => format!("Limit {}", format_speed(l)),
                    None => "No limit".into(),
                }}
            </button>
            <label class="search">
                {icon("search")}
                <input type="search" placeholder="Search"
                    prop:value=move || st.search.get()
                    on:input=move |e| st.search.set(event_target_value(&e)) />
            </label>
        </header>
    }
}

#[component]
fn Sidebar() -> impl IntoView {
    let st = expect_context::<Store>();
    let count = move |f: Filter| {
        st.downloads.with(|v| {
            v.iter()
                .filter(|d| crate::list::matches_filter(d, &f))
                .count()
        })
    };
    let item = move |label: String, f: Filter, extra: Option<&'static str>| {
        let f2 = f.clone();
        let f3 = f.clone();
        view! {
            <button class="side-item" class:active=move || st.filter.with(|x| *x == f2)
                on:click=move |_| st.filter.set(f.clone())>
                <span class="side-label">{label}</span>
                {extra.map(|c| view! { <span class=format!("dot {c}")></span> })}
                <span class="count">{move || { let n = count(f3.clone()); if n > 0 { n.to_string() } else { String::new() } }}</span>
            </button>
        }
    };

    view! {
        <nav class="sidebar">
            {item("All downloads".into(), Filter::All, None)}
            <div class="side-title">"Status"</div>
            {StatusFilter::ALL.iter().map(|s| item(s.label().into(), Filter::Status(*s), None)).collect_view()}
            <div class="side-title">"Categories"</div>
            {move || {
                let mut names: Vec<String> = st.settings.with(|s| s.categories.iter().map(|c| c.name.clone()).collect());
                names.push(OTHER_CATEGORY.into());
                names.into_iter().map(|n| item(n.clone(), Filter::Category(n), None)).collect_view()
            }}
            <div class="side-title">
                "Queues"
                <button class="mini" title="Manage queues" on:click=move |_| st.dialog.set(Dialog::Queues(None))>
                    {icon("gear")}
                </button>
            </div>
            {move || st.queues.get().into_iter().map(|q| {
                let running = if q.running { Some("running") } else { None };
                item(q.name.clone(), Filter::Queue(q.id), running)
            }).collect_view()}
        </nav>
    }
}

#[component]
fn StatusBar() -> impl IntoView {
    let st = expect_context::<Store>();
    let total_speed = move || st.progress.with(|p| p.values().map(|x| x.speed).sum::<u64>());
    let active = move || st.progress.with(|p| p.len());
    let conns = move || st.progress.with(|p| p.values().map(|x| x.connections).sum::<u32>());
    view! {
        <footer class="statusbar">
            <span>{move || match active() {
                0 => "Idle".to_string(),
                n => format!("{n} active · {} connections", conns()),
            }}</span>
            <span class="sb-speed">{icon("down")} {move || format_speed(total_speed())}</span>
            <span class="sb-right">{move || st.downloads.with(|v| format!("{} items", v.len()))}</span>
        </footer>
    }
}
