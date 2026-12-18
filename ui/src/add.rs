//! Add dialog: one link with a probe preview, or many links at once (ADD-1..8).

use crate::{
    api::{call, call0},
    dialogs::Modal,
    state::{Dialog, Store},
    util::{host_of, parse_speed_kb, urls_in},
};
use leptos::{prelude::*, task::spawn_local};
use shared::*;
use std::collections::BTreeMap;

fn category_dir(st: Store, category: &str) -> String {
    let settings = st.settings.get_untracked();
    let base = settings
        .download_dir
        .clone()
        .filter(|d| !d.trim().is_empty())
        .or_else(|| st.info.get_untracked().map(|i| i.default_download_dir))
        .unwrap_or_default();
    match settings.categories.iter().find(|c| c.name == category) {
        Some(c) if c.folder.starts_with('/') || c.folder.contains(":\\") => c.folder.clone(),
        Some(c) => join_path(&base, &c.folder),
        None => base,
    }
}

#[component]
pub fn AddDialog(initial: String) -> impl IntoView {
    let st = expect_context::<Store>();
    let settings = st.settings.get_untracked();

    let text = RwSignal::new(initial);
    let urls = Memo::new(move |_| urls_in(&text.get()));

    let probe = RwSignal::new(None::<Result<ProbeResult, String>>);
    let probing = RwSignal::new(false);
    let duplicate = RwSignal::new(None::<DownloadSummary>);
    let serial = StoredValue::new(0u32);

    let name = RwSignal::new(String::new());
    let name_touched = RwSignal::new(false);
    let category = RwSignal::new(String::new());
    let category_touched = RwSignal::new(false);
    let folder = RwSignal::new(String::new());
    let folder_touched = RwSignal::new(false);
    let conns = RwSignal::new(settings.connections_per_download.to_string());
    let limit = RwSignal::new(String::new());
    let checksum = RwSignal::new(String::new());
    let referer = RwSignal::new(String::new());
    let user_agent = RwSignal::new(String::new());
    let cookie = RwSignal::new(String::new());
    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let advanced = RwSignal::new(false);
    let when = RwSignal::new("now".to_string());
    let busy = RwSignal::new(false);

    let request_spec = move |url: String| -> RequestSpec {
        let mut headers = BTreeMap::new();
        for (k, v) in [
            ("Referer", referer.get_untracked()),
            ("User-Agent", user_agent.get_untracked()),
            ("Cookie", cookie.get_untracked()),
        ] {
            if !v.trim().is_empty() {
                headers.insert(k.to_string(), v.trim().to_string());
            }
        }
        let credentials = (!username.get_untracked().trim().is_empty()).then(|| Credentials {
            username: username.get_untracked().trim().to_string(),
            password: password.get_untracked(),
        });
        RequestSpec {
            url,
            headers,
            credentials,
        }
    };

    let run_probe = move |url: String, my: u32| {
        probing.set(true);
        let spec = request_spec(url.clone());
        spawn_local(async move {
            let r = call::<ProbeResult>("probe", serde_json::json!({ "spec": spec })).await;
            let dup = call::<Option<DownloadSummary>>("find_by_url", serde_json::json!({ "url": url }))
                .await
                .ok()
                .flatten();
            if serial.get_value() != my {
                return;
            }
            if let Ok(p) = &r {
                if !name_touched.get_untracked() {
                    name.set(p.file_name.clone());
                }
                if !category_touched.get_untracked() {
                    category.set(p.category.clone());
                }
                if !folder_touched.get_untracked() {
                    folder.set(p.dest_dir.clone());
                }
            }
            duplicate.set(dup);
            probe.set(Some(r));
            probing.set(false);
        });
    };

    // Probe the link (debounced) whenever there is exactly one.
    Effect::new(move |_| {
        let list = urls.get();
        serial.update_value(|s| *s += 1);
        let my = serial.get_value();
        if list.len() != 1 {
            probe.set(None);
            duplicate.set(None);
            probing.set(false);
            if !category_touched.get_untracked() {
                category.set(String::new());
            }
            return;
        }
        let url = list[0].clone();
        set_timeout(
            move || {
                if serial.get_value() == my {
                    run_probe(url, my);
                }
            },
            std::time::Duration::from_millis(350),
        );
    });

    let is_media_url = move || {
        urls.with(|u| {
            u.len() == 1 && st.settings.with(|s| s.is_media_host(&host_of(&u[0])))
        })
    };
    let looks_like_page = move || {
        probe.with(|p| matches!(p, Some(Ok(p)) if p.looks_like_page))
    };

    let submit = move || {
        let list = urls.get_untracked();
        if list.is_empty() {
            st.error("Paste at least one http or https link.");
            return;
        }
        let start = match when.get_untracked().as_str() {
            "now" => StartMode::Now,
            "paused" => StartMode::Paused,
            q => q
                .strip_prefix("queue:")
                .and_then(|id| id.parse().ok())
                .map(StartMode::Queue)
                .unwrap_or(StartMode::Now),
        };
        let single = list.len() == 1;
        let cat = category.get_untracked();
        let requests: Vec<AddRequest> = list
            .into_iter()
            .map(|url| AddRequest {
                request: request_spec(url),
                file_name: single
                    .then(|| name.get_untracked().trim().to_string())
                    .filter(|n| !n.is_empty()),
                dest_dir: if single || folder_touched.get_untracked() {
                    Some(folder.get_untracked()).filter(|f| !f.trim().is_empty())
                } else {
                    None
                },
                category: (single || category_touched.get_untracked())
                    .then(|| cat.clone())
                    .filter(|c| !c.is_empty()),
                max_connections: conns.get_untracked().trim().parse().ok(),
                speed_limit: parse_speed_kb(&limit.get_untracked()),
                checksum: single
                    .then(|| checksum.get_untracked().trim().to_string())
                    .filter(|c| !c.is_empty()),
                start,
                media: None,
            })
            .collect();
        busy.set(true);
        spawn_local(async move {
            let n = requests.len();
            let mut failed = Vec::new();
            for r in requests {
                let url = r.request.url.clone();
                if let Err(e) = call::<DownloadId>("add_download", serde_json::json!({ "request": r })).await {
                    failed.push(format!("{url}: {e}"));
                }
            }
            busy.set(false);
            if failed.is_empty() {
                st.dialog.set(Dialog::None);
                if n > 1 {
                    st.info(format!("Added {n} downloads."));
                }
            } else {
                st.error(failed.join("\n"));
            }
        });
    };

    let categories: Vec<String> = settings
        .categories
        .iter()
        .map(|c| c.name.clone())
        .chain([OTHER_CATEGORY.to_string()])
        .collect();
    let queues = st.queues.get_untracked();

    view! {
        <Modal title="Add download".to_string() wide=true>
            <textarea class="field urls" rows="3" autofocus
                placeholder="Paste one or more links, one per line"
                prop:value=move || text.get()
                on:input=move |e| text.set(event_target_value(&e))></textarea>
            <div class="hint-row">
                <span class="muted">{move || match urls.with(|u| u.len()) {
                    0 => "No links yet.".to_string(),
                    1 => "1 link".to_string(),
                    n => format!("{n} links: they'll be added together"),
                }}</span>
                <button class="btn small ghost" on:click=move |_| {
                    spawn_local(async move {
                        match call0::<Option<String>>("pick_text_file").await {
                            Ok(Some(t)) => text.update(|x| { if !x.is_empty() && !x.ends_with('\n') { x.push('\n') } x.push_str(&urls_in(&t).join("\n")) }),
                            Ok(None) => {}
                            Err(e) => st.error(e),
                        }
                    })
                }>"Import list…"</button>
            </div>

            // Probe result for a single link.
            {move || (urls.with(|u| u.len()) == 1).then(|| view! {
                <div class="probe">
                    {move || if probing.get() {
                        view! { <span class="muted">"Checking the link…"</span> }.into_any()
                    } else {
                        match probe.get() {
                            Some(Ok(p)) => view! {
                                <span class="probe-ok">
                                    <b>{p.file_name.clone()}</b>
                                    {format!(" · {}", p.total.map(format_bytes).unwrap_or_else(|| "size unknown".into()))}
                                    {if p.resumable { " · resumable, multi-connection" } else { " · single connection, can't resume" }}
                                </span>
                            }.into_any(),
                            Some(Err(e)) => view! { <span class="form-error">{e}</span> }.into_any(),
                            None => ().into_any(),
                        }
                    }}
                </div>
            })}
            {move || (is_media_url() || looks_like_page()).then(|| {
                let url = urls.with(|u| u.first().cloned().unwrap_or_default());
                view! {
                    <div class="banner">
                        {crate::util::icon("film")}
                        <span>{if is_media_url() { "This looks like a video or music page." } else { "This link is a web page, not a file." }}</span>
                        <button class="btn small primary" on:click=move |_| st.dialog.set(Dialog::Media(url.clone()))>"Get media from this page…"</button>
                    </div>
                }
            })}
            {move || duplicate.get().map(|d| view! {
                <div class="banner warn">{format!("Already in your list ({}). Adding it again saves a second copy with a new name.", d.state.label())}</div>
            })}

            <div class="form-grid">
                {move || (urls.with(|u| u.len()) <= 1).then(|| view! {
                    <label>"File name"</label>
                    <input class="field" type="text" prop:value=move || name.get()
                        on:input=move |e| { name_touched.set(true); name.set(event_target_value(&e)) } />
                })}
                <label>"Category"</label>
                <select class="field" on:change=move |e| {
                    let c = event_target_value(&e);
                    category_touched.set(true);
                    if !folder_touched.get_untracked() { folder.set(category_dir(st, &c)); }
                    category.set(c);
                }>
                    <option value="" selected=move || category.get().is_empty()>"Automatic (by file type)"</option>
                    {categories.into_iter().map(|c| {
                        let c2 = c.clone();
                        view! { <option value=c.clone() selected=move || category.get() == c2>{c.clone()}</option> }
                    }).collect_view()}
                </select>
                <label>"Save to"</label>
                <div class="inline">
                    <input class="field" type="text" placeholder="Category folder"
                        prop:value=move || folder.get()
                        on:input=move |e| { folder_touched.set(true); folder.set(event_target_value(&e)) } />
                    <button class="btn small" on:click=move |_| spawn_local(async move {
                        if let Ok(Some(f)) = call0::<Option<String>>("pick_folder").await {
                            folder_touched.set(true);
                            folder.set(f);
                        }
                    })>"Browse…"</button>
                </div>
                <label>"Connections"</label>
                <div class="inline">
                    <input class="field narrow" type="number" min="1" max="32"
                        prop:value=move || conns.get() on:input=move |e| conns.set(event_target_value(&e)) />
                    <span class="muted">"Speed limit"</span>
                    <input class="field narrow" type="number" min="1" placeholder="none"
                        prop:value=move || limit.get() on:input=move |e| limit.set(event_target_value(&e)) />
                    <span class="muted">"KB/s"</span>
                </div>
            </div>

            <button class="disclosure" on:click=move |_| advanced.update(|a| *a = !*a)>
                {move || if advanced.get() { "▾ Advanced" } else { "▸ Advanced: headers, login, checksum" }}
            </button>
            <Show when=move || advanced.get()>
                <div class="form-grid">
                    <label>"Referer"</label>
                    <input class="field" type="text" prop:value=move || referer.get() on:input=move |e| referer.set(event_target_value(&e)) />
                    <label>"User-Agent"</label>
                    <div class="inline">
                        <input class="field" type="text" placeholder="App default" prop:value=move || user_agent.get() on:input=move |e| user_agent.set(event_target_value(&e)) />
                        <button class="btn small" on:click=move |_| user_agent.set(BROWSER_USER_AGENT.into())>"Browser-like"</button>
                    </div>
                    <label>"Cookie"</label>
                    <input class="field" type="text" placeholder="name=value; other=value" prop:value=move || cookie.get() on:input=move |e| cookie.set(event_target_value(&e)) />
                    <label>"Username"</label>
                    <input class="field" type="text" autocomplete="off" prop:value=move || username.get() on:input=move |e| username.set(event_target_value(&e)) />
                    <label>"Password"</label>
                    <input class="field" type="password" autocomplete="off" prop:value=move || password.get() on:input=move |e| password.set(event_target_value(&e)) />
                    <label>"Checksum"</label>
                    <input class="field" type="text" placeholder="sha256:…, sha1:… or md5:…" prop:value=move || checksum.get() on:input=move |e| checksum.set(event_target_value(&e)) />
                </div>
                <p class="muted small">"Cookies, passwords and Authorization headers are kept in the system keychain, never in plain text."</p>
            </Show>

            <div class="modal-foot">
                <select class="field when" on:change=move |e| when.set(event_target_value(&e))>
                    <option value="now" selected=true>"Start now"</option>
                    {queues.into_iter().map(|q| view! { <option value=format!("queue:{}", q.id)>{format!("Add to {}", q.name)}</option> }).collect_view()}
                    <option value="paused">"Add paused"</option>
                </select>
                <div class="tb-spacer"></div>
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
                <button class="btn primary" disabled=move || busy.get() || urls.with(|u| u.is_empty())
                    on:click=move |_| submit()>
                    {move || match urls.with(|u| u.len()) { 0 | 1 => "Add".to_string(), n => format!("Add {n}") }}
                </button>
            </div>
        </Modal>
    }
}
