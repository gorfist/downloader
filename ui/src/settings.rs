//! Settings dialog (§4.12).

use crate::{
    api::{call, call0},
    dialogs::Modal,
    state::{Dialog, Store, UpdateState},
    util::{kb_string, parse_speed_kb},
};
use leptos::{prelude::*, task::spawn_local};
use shared::*;

type Draft = RwSignal<Settings>;

fn check(d: Draft, label: &'static str, get: fn(&Settings) -> bool, set: fn(&mut Settings, bool)) -> impl IntoView {
    view! {
        <label class="check">
            <input type="checkbox" prop:checked=move || d.with(get)
                on:change=move |e| d.update(|s| set(s, event_target_checked(&e))) />
            <span>{label}</span>
        </label>
    }
}

fn num(d: Draft, label: &'static str, min: u32, max: u32, get: fn(&Settings) -> u32, set: fn(&mut Settings, u32)) -> impl IntoView {
    view! {
        <label>{label}</label>
        <input class="field narrow" type="number" min=min max=max
            prop:value=move || d.with(get).to_string()
            on:change=move |e| {
                if let Ok(v) = event_target_value(&e).trim().parse::<u32>() {
                    d.update(|s| set(s, v.clamp(min, max)));
                }
            } />
    }
}

fn text(d: Draft, label: &'static str, placeholder: &'static str, get: fn(&Settings) -> String, set: fn(&mut Settings, String)) -> impl IntoView {
    view! {
        <label>{label}</label>
        <input class="field" type="text" placeholder=placeholder
            prop:value=move || d.with(get)
            on:input=move |e| d.update(|s| set(s, event_target_value(&e))) />
    }
}

const TABS: &[(&str, &str)] = &[
    ("general", "General"),
    ("downloads", "Downloads"),
    ("categories", "Categories"),
    ("speed", "Speed"),
    ("network", "Network"),
    ("sites", "Sites"),
    ("clipboard", "Clipboard"),
    ("media", "Media"),
    ("advanced", "Advanced"),
];

#[component]
pub fn SettingsDialog(tab: String) -> impl IntoView {
    let st = expect_context::<Store>();
    let draft: Draft = RwSignal::new(st.settings.get_untracked());
    let tab = RwSignal::new(if TABS.iter().any(|(k, _)| *k == tab) { tab } else { "general".into() });
    let saving = RwSignal::new(false);

    let save = move || {
        saving.set(true);
        let s = draft.get_untracked();
        spawn_local(async move {
            match call::<()>("save_settings", serde_json::json!({ "settings": s })).await {
                Ok(()) => {
                    st.settings.set(draft.get_untracked());
                    st.dialog.set(Dialog::None);
                    st.info("Settings saved.");
                }
                Err(e) => st.error(e),
            }
            saving.set(false);
        });
    };

    view! {
        <Modal title="Settings".to_string() wide=true>
            <div class="settings">
                <nav class="tabs">
                    {TABS.iter().map(|(key, label)| {
                        let key = key.to_string();
                        let k2 = key.clone();
                        view! { <button class="tab" class:active=move || tab.get() == k2 on:click=move |_| tab.set(key.clone())>{*label}</button> }
                    }).collect_view()}
                </nav>
                <div class="tab-body">
                    {move || match tab.get().as_str() {
                        "general" => general(draft).into_any(),
                        "downloads" => downloads(st, draft).into_any(),
                        "categories" => categories(draft).into_any(),
                        "speed" => speed(draft).into_any(),
                        "network" => network(st, draft).into_any(),
                        "sites" => sites(st, draft).into_any(),
                        "clipboard" => clipboard(draft).into_any(),
                        "media" => crate::media::media_settings(st, draft).into_any(),
                        _ => advanced(st, draft).into_any(),
                    }}
                </div>
            </div>
            <div class="modal-foot">
                <div class="tb-spacer"></div>
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
                <button class="btn primary" disabled=move || saving.get() on:click=move |_| save()>"Save"</button>
            </div>
        </Modal>
    }
}

fn general(d: Draft) -> impl IntoView {
    view! {
        <div class="stack">
            {check(d, "Launch at login (needed for schedules to run)", |s| s.launch_at_login, |s, v| s.launch_at_login = v)}
            {check(d, "Keep running in the tray when the window is closed", |s| s.close_to_tray, |s, v| s.close_to_tray = v)}
            {check(d, "Resume unfinished downloads when the app starts", |s| s.resume_on_launch, |s, v| s.resume_on_launch = v)}
            {check(d, "Notify when a download completes", |s| s.notify_complete, |s, v| s.notify_complete = v)}
            {check(d, "Notify when a download fails", |s| s.notify_failed, |s, v| s.notify_failed = v)}
            {check(d, "Keep the computer awake while downloading", |s| s.prevent_sleep, |s, v| s.prevent_sleep = v)}
            {check(d, "Show total speed next to the menu bar icon (macOS)", |s| s.show_speed_in_menu_bar, |s, v| s.show_speed_in_menu_bar = v)}
        </div>
    }
}

fn downloads(st: Store, d: Draft) -> impl IntoView {
    let default_dir = move || st.info.with(|i| i.as_ref().map(|i| i.default_download_dir.clone()).unwrap_or_default());
    view! {
        <div class="form-grid">
            <label>"Download folder"</label>
            <div class="inline">
                <input class="field" type="text" placeholder=default_dir
                    prop:value=move || d.with(|s| s.download_dir.clone().unwrap_or_default())
                    on:input=move |e| { let v = event_target_value(&e); d.update(|s| s.download_dir = (!v.trim().is_empty()).then_some(v)) } />
                <button class="btn small" on:click=move |_| spawn_local(async move {
                    if let Ok(Some(f)) = call0::<Option<String>>("pick_folder").await {
                        d.update(|s| s.download_dir = Some(f));
                    }
                })>"Browse…"</button>
            </div>
            <label>"If the file exists"</label>
            <select class="field" on:change=move |e| {
                let v = event_target_value(&e);
                d.update(|s| s.collision = if v == "overwrite" { CollisionPolicy::Overwrite } else { CollisionPolicy::AutoRename });
            }>
                <option value="rename" selected=move || d.with(|s| s.collision == CollisionPolicy::AutoRename)>"Rename the new file: name (1).ext"</option>
                <option value="overwrite" selected=move || d.with(|s| s.collision == CollisionPolicy::Overwrite)>"Overwrite the old file"</option>
            </select>
            {num(d, "Downloads at the same time", 1, 32, |s| s.max_concurrent_downloads, |s, v| s.max_concurrent_downloads = v)}
            {num(d, "Connections per download", 1, 32, |s| s.connections_per_download, |s, v| s.connections_per_download = v)}
            {num(d, "Connections per server", 1, 64, |s| s.per_host_connections, |s, v| s.per_host_connections = v)}
            {num(d, "Connections in total", 1, 256, |s| s.global_connections, |s, v| s.global_connections = v)}
            <label>"Smallest piece"</label>
            <div class="inline">
                <input class="field narrow" type="number" min="64"
                    prop:value=move || d.with(|s| (s.min_segment_bytes / 1024).to_string())
                    on:change=move |e| { if let Ok(v) = event_target_value(&e).trim().parse::<u64>() { d.update(|s| s.min_segment_bytes = v.max(64) * 1024) } } />
                <span class="muted">"KB"</span>
            </div>
        </div>
        <div class="stack">
            {check(d, "Mark downloaded files as coming from the internet (Gatekeeper / SmartScreen check them)", |s| s.origin_markers, |s, v| s.origin_markers = v)}
        </div>
        <p class="muted small">"Links you start beyond the limit wait as Queued and start on their own as others finish. Queues have their own limit."</p>
        <p class="muted small">"More connections help when a server limits each connection's speed. They can't make a download faster than your internet line, and too many can get you blocked."</p>
    }
}

fn categories(d: Draft) -> impl IntoView {
    view! {
        <p class="muted small">"Files are sorted by extension. Folders are relative to the download folder unless you give a full path."</p>
        <div class="cat-table">
            <div class="cat-row head"><span>"Name"</span><span>"Folder"</span><span>"Extensions"</span><span></span></div>
            {move || (0..d.with(|s| s.categories.len())).map(|i| view! {
                <div class="cat-row">
                    <input class="field" prop:value=move || d.with(|s| s.categories.get(i).map(|c| c.name.clone()).unwrap_or_default())
                        on:change=move |e| d.update(|s| if let Some(c) = s.categories.get_mut(i) { c.name = event_target_value(&e) }) />
                    <input class="field" prop:value=move || d.with(|s| s.categories.get(i).map(|c| c.folder.clone()).unwrap_or_default())
                        on:change=move |e| d.update(|s| if let Some(c) = s.categories.get_mut(i) { c.folder = event_target_value(&e) }) />
                    <input class="field" prop:value=move || d.with(|s| s.categories.get(i).map(|c| c.extensions.join(", ")).unwrap_or_default())
                        on:change=move |e| d.update(|s| if let Some(c) = s.categories.get_mut(i) {
                            c.extensions = event_target_value(&e).split([',', ' ']).map(|x| x.trim().trim_start_matches('.').to_ascii_lowercase()).filter(|x| !x.is_empty()).collect();
                        }) />
                    <button class="mini" title="Remove category" on:click=move |_| d.update(|s| { if i < s.categories.len() { s.categories.remove(i); } })>"✕"</button>
                </div>
            }).collect_view()}
        </div>
        <div class="inline">
            <button class="btn small" on:click=move |_| d.update(|s| s.categories.push(Category { name: "New".into(), folder: "New".into(), extensions: vec![] }))>"Add category"</button>
            <button class="btn small ghost" on:click=move |_| d.update(|s| s.categories = default_categories())>"Restore defaults"</button>
        </div>
    }
}

fn speed(d: Draft) -> impl IntoView {
    view! {
        <div class="form-grid">
            <label>"Global speed limit"</label>
            <div class="inline">
                <input class="field narrow" type="number" min="1" placeholder="No limit"
                    prop:value=move || d.with(|s| kb_string(s.global_speed_limit))
                    on:input=move |e| d.update(|s| s.global_speed_limit = parse_speed_kb(&event_target_value(&e))) />
                <span class="muted">"KB/s, for all downloads together"</span>
            </div>
            <label>"Menu presets"</label>
            <input class="field" type="text"
                prop:value=move || d.with(|s| s.speed_presets.iter().map(|p| (p / 1024).to_string()).collect::<Vec<_>>().join(", "))
                on:change=move |e| d.update(|s| s.speed_presets = event_target_value(&e).split(',').filter_map(|x| parse_speed_kb(x)).collect()) />
        </div>
        <p class="muted small">"Presets are in KB/s, separated by commas. They appear in the tray menu."</p>
    }
}

fn network(st: Store, d: Draft) -> impl IntoView {
    let proxy_pw = RwSignal::new(String::new());
    let manual = move || d.with(|s| s.proxy.mode == ProxyMode::Manual);
    view! {
        <div class="form-grid">
            <label>"Proxy"</label>
            <select class="field" on:change=move |e| {
                let v = event_target_value(&e);
                d.update(|s| s.proxy.mode = match v.as_str() { "none" => ProxyMode::None, "manual" => ProxyMode::Manual, _ => ProxyMode::System });
            }>
                <option value="system" selected=move || d.with(|s| s.proxy.mode == ProxyMode::System)>"Use system proxy settings"</option>
                <option value="none" selected=move || d.with(|s| s.proxy.mode == ProxyMode::None)>"No proxy"</option>
                <option value="manual" selected=move || d.with(|s| s.proxy.mode == ProxyMode::Manual)>"Manual"</option>
            </select>
        </div>
        <Show when=manual>
            <div class="form-grid">
                <label>"Type"</label>
                <select class="field" on:change=move |e| {
                    let v = event_target_value(&e);
                    d.update(|s| s.proxy.kind = match v.as_str() { "https" => ProxyKind::Https, "socks5" => ProxyKind::Socks5, _ => ProxyKind::Http });
                }>
                    <option value="http" selected=move || d.with(|s| s.proxy.kind == ProxyKind::Http)>"HTTP"</option>
                    <option value="https" selected=move || d.with(|s| s.proxy.kind == ProxyKind::Https)>"HTTPS"</option>
                    <option value="socks5" selected=move || d.with(|s| s.proxy.kind == ProxyKind::Socks5)>"SOCKS5"</option>
                </select>
                {text(d, "Host", "proxy.example.com", |s| s.proxy.host.clone(), |s, v| s.proxy.host = v.trim().to_string())}
                <label>"Port"</label>
                <input class="field narrow" type="number" min="1" max="65535"
                    prop:value=move || d.with(|s| if s.proxy.port == 0 { String::new() } else { s.proxy.port.to_string() })
                    on:input=move |e| d.update(|s| s.proxy.port = event_target_value(&e).trim().parse().unwrap_or(0)) />
                {text(d, "Username", "optional", |s| s.proxy.username.clone(), |s, v| s.proxy.username = v)}
                <label>"Password"</label>
                <div class="inline">
                    <input class="field" type="password" autocomplete="off"
                        placeholder=move || if d.with(|s| s.proxy.has_password) { "saved in keychain" } else { "optional" }
                        prop:value=move || proxy_pw.get() on:input=move |e| proxy_pw.set(event_target_value(&e)) />
                    <button class="btn small" on:click=move |_| {
                        let pw = proxy_pw.get_untracked();
                        let has = !pw.is_empty();
                        spawn_local(async move {
                            match call::<()>("set_proxy_password", serde_json::json!({ "password": if has { Some(pw) } else { None } })).await {
                                Ok(()) => { d.update(|s| s.proxy.has_password = has); proxy_pw.set(String::new()); st.info(if has { "Proxy password saved." } else { "Proxy password removed." }); }
                                Err(e) => st.error(e),
                            }
                        });
                    }>"Save password"</button>
                </div>
                {text(d, "Don't proxy", "localhost, *.local", |s| s.proxy.bypass.clone(), |s, v| s.proxy.bypass = v)}
            </div>
        </Show>
        <div class="form-grid">
            <label>"User-Agent"</label>
            <div class="inline">
                <input class="field" type="text" prop:value=move || d.with(|s| s.user_agent.clone())
                    on:input=move |e| d.update(|s| s.user_agent = event_target_value(&e)) />
                <button class="btn small" on:click=move |_| d.update(|s| s.user_agent = BROWSER_USER_AGENT.into())>"Browser-like"</button>
                <button class="btn small ghost" on:click=move |_| d.update(|s| s.user_agent = default_user_agent())>"Default"</button>
            </div>
            {num(d, "Connect timeout (s)", 1, 120, |s| s.connect_timeout_secs, |s, v| s.connect_timeout_secs = v)}
            {num(d, "No-data timeout (s)", 1, 600, |s| s.stall_timeout_secs, |s, v| s.stall_timeout_secs = v)}
            {num(d, "Retries per piece", 0, 50, |s| s.retry_attempts, |s, v| s.retry_attempts = v)}
        </div>
    }
}

fn sites(st: Store, d: Draft) -> impl IntoView {
    let pattern = RwSignal::new(String::new());
    let user = RwSignal::new(String::new());
    let pass = RwSignal::new(String::new());
    let cookies = RwSignal::new(String::new());
    let save_login = move || {
        let (p, u, pw) = (pattern.get_untracked(), user.get_untracked(), pass.get_untracked());
        if p.trim().is_empty() || u.trim().is_empty() {
            st.error("Enter a site and a username.");
            return;
        }
        spawn_local(async move {
            match call::<()>("save_site_login", serde_json::json!({ "pattern": p.trim(), "username": u.trim(), "password": pw })).await {
                Ok(()) => { pass.set(String::new()); st.info("Login saved in the keychain."); if let Ok(s) = call0::<Settings>("get_settings").await { d.update(|x| x.site_rules = s.site_rules); } }
                Err(e) => st.error(e),
            }
        });
    };
    let import = move || {
        let (p, t) = (pattern.get_untracked(), cookies.get_untracked());
        if p.trim().is_empty() || t.trim().is_empty() {
            st.error("Enter a site and paste cookies.");
            return;
        }
        spawn_local(async move {
            match call::<usize>("import_cookies", serde_json::json!({ "pattern": p.trim(), "text": t })).await {
                Ok(n) => { cookies.set(String::new()); st.info(format!("Saved {n} cookies, encrypted.")); if let Ok(s) = call0::<Settings>("get_settings").await { d.update(|x| x.site_rules = s.site_rules); } }
                Err(e) => st.error(e),
            }
        });
    };
    view! {
        <p class="muted small">"Per-site rules apply to every download from a matching host. Use example.com or *.example.com."</p>
        <div class="site-list">
            {move || d.get().site_rules.into_iter().enumerate().map(|(i, r)| {
                let p1 = r.host_pattern.clone();
                let p2 = r.host_pattern.clone();
                view! {
                    <div class="site-rule">
                        <b>{r.host_pattern.clone()}</b>
                        <span class="muted">{
                            let mut parts = vec![];
                            if let Some(u) = &r.username { parts.push(format!("login: {u}")); }
                            if r.has_cookies { parts.push("cookies".into()); }
                            if let Some(c) = r.max_connections { parts.push(format!("max {c} connections")); }
                            if r.referer.is_some() { parts.push("referer".into()); }
                            if r.user_agent.is_some() { parts.push("user-agent".into()); }
                            parts.join(" · ")
                        }</span>
                        <div class="inline">
                            <input class="field narrow" type="number" min="1" max="32" placeholder="conns"
                                prop:value=r.max_connections.map(|c| c.to_string()).unwrap_or_default()
                                on:change=move |e| d.update(|s| if let Some(x) = s.site_rules.get_mut(i) { x.max_connections = event_target_value(&e).trim().parse().ok() }) />
                            <input class="field" type="text" placeholder="Referer"
                                prop:value=r.referer.clone().unwrap_or_default()
                                on:change=move |e| d.update(|s| if let Some(x) = s.site_rules.get_mut(i) { let v = event_target_value(&e); x.referer = (!v.trim().is_empty()).then_some(v) }) />
                            {r.username.is_some().then(|| view! {
                                <button class="btn small ghost" on:click=move |_| { let p = p1.clone(); spawn_local(async move {
                                    if call::<()>("forget_site_login", serde_json::json!({ "pattern": p })).await.is_ok() { d.update(|s| if let Some(x) = s.site_rules.get_mut(i) { x.username = None }) }
                                }) }>"Forget login"</button>
                            })}
                            {r.has_cookies.then(|| view! {
                                <button class="btn small ghost" on:click=move |_| { let p = p2.clone(); spawn_local(async move {
                                    if call::<()>("forget_cookies", serde_json::json!({ "pattern": p })).await.is_ok() { d.update(|s| if let Some(x) = s.site_rules.get_mut(i) { x.has_cookies = false }) }
                                }) }>"Forget cookies"</button>
                            })}
                            <button class="mini" title="Remove rule" on:click=move |_| d.update(|s| { if i < s.site_rules.len() { s.site_rules.remove(i); } })>"✕"</button>
                        </div>
                    </div>
                }
            }).collect_view()}
        </div>
        <h3>"Add a login or cookies for a site"</h3>
        <div class="form-grid">
            <label>"Site"</label>
            <input class="field" type="text" placeholder="example.com" prop:value=move || pattern.get() on:input=move |e| pattern.set(event_target_value(&e)) />
            <label>"Username"</label>
            <input class="field" type="text" autocomplete="off" prop:value=move || user.get() on:input=move |e| user.set(event_target_value(&e)) />
            <label>"Password"</label>
            <div class="inline">
                <input class="field" type="password" autocomplete="off" prop:value=move || pass.get() on:input=move |e| pass.set(event_target_value(&e)) />
                <button class="btn small" on:click=move |_| save_login()>"Save login"</button>
            </div>
            <label>"Cookies"</label>
            <div class="stack">
                <textarea class="field" rows="3" placeholder="Paste a Cookie header (a=1; b=2) or the contents of a cookies.txt file"
                    prop:value=move || cookies.get() on:input=move |e| cookies.set(event_target_value(&e))></textarea>
                <div><button class="btn small" on:click=move |_| import()>"Save cookies"</button></div>
            </div>
        </div>
        <p class="muted small">"Passwords go to the system keychain. Cookies are encrypted with a key kept in the keychain."</p>
    }
}

fn clipboard(d: Draft) -> impl IntoView {
    view! {
        <div class="stack">
            {check(d, "Offer to download links I copy", |s| s.clipboard_monitor, |s, v| s.clipboard_monitor = v)}
        </div>
        <p class="muted small">"The app reacts only when the clipboard holds just links to files with the extensions in your categories, or to the media sites below. It never stores or logs what you copy."</p>
        <div class="form-grid">
            <label>"Media sites"</label>
            <textarea class="field" rows="6"
                prop:value=move || d.with(|s| s.media_sites.join("\n"))
                on:change=move |e| d.update(|s| s.media_sites = event_target_value(&e).lines().map(|l| l.trim().to_ascii_lowercase()).filter(|l| !l.is_empty()).collect())></textarea>
        </div>
    }
}

fn update_status(u: &UpdateState) -> String {
    match u {
        UpdateState::Idle => String::new(),
        UpdateState::Checking => "Checking…".into(),
        UpdateState::UpToDate => "You have the latest version.".into(),
        UpdateState::Available(i) => format!("Version {} is available.", i.version),
        UpdateState::Downloading(i, done, Some(total)) if *total > 0 => {
            format!("Downloading {}… {}%", i.version, done * 100 / total)
        }
        UpdateState::Downloading(i, done, _) => format!("Downloading {}… {}", i.version, format_bytes(*done)),
        UpdateState::Installing => "Installing. Downloader restarts in a moment.".into(),
        UpdateState::Failed(e) => e.clone(),
    }
}

fn advanced(st: Store, d: Draft) -> impl IntoView {
    let info = move || st.info.get();
    let busy = move || st.update.with(|u| matches!(u, UpdateState::Checking | UpdateState::Downloading(..) | UpdateState::Installing));
    let available = move || st.update.with(|u| matches!(u, UpdateState::Available(_)));
    let failed = move || st.update.with(|u| matches!(u, UpdateState::Failed(_)));
    let notes = move || st.update.with(|u| match u {
        UpdateState::Available(i) | UpdateState::Downloading(i, ..) => i.notes.clone(),
        _ => None,
    });
    view! {
        <div class="form-grid">
            <label>"Version"</label><span>{move || info().map(|i| i.version).unwrap_or_default()}</span>
            <label class="top">"Updates"</label>
            <div class="stack tight">
                <div class="inline">
                    <button class="btn small" disabled=busy on:click=move |_| st.check_update()>"Check for updates"</button>
                    <Show when=available>
                        <button class="btn small primary" on:click=move |_| st.install_update()>"Install and restart"</button>
                    </Show>
                    <span class=move || if failed() { "form-error" } else { "muted" }>{move || st.update.with(update_status)}</span>
                </div>
                {move || notes().map(|n| view! { <p class="muted small update-notes">{n}</p> })}
                {check(d, "Check for updates when the app starts", |s| s.check_updates_on_launch, |s, v| s.check_updates_on_launch = v)}
            </div>
            <label>"Data folder"</label>
            <div class="inline">
                <span class="mono truncate">{move || info().map(|i| i.data_dir).unwrap_or_default()}</span>
                <button class="btn small" on:click=move |_| if let Some(i) = info() { st.run("open_folder", serde_json::json!({ "path": i.data_dir })) }>"Open"</button>
            </div>
            <label>"Logs"</label>
            <div class="inline">
                <span class="mono truncate">{move || info().map(|i| i.log_dir).unwrap_or_default()}</span>
                <button class="btn small" on:click=move |_| if let Some(i) = info() { st.run("open_folder", serde_json::json!({ "path": i.log_dir })) }>"Open"</button>
            </div>
        </div>
        <div class="inline">
            <button class="btn small danger" on:click=move |_| {
                let keep_sites = d.with_untracked(|s| s.site_rules.clone());
                d.set(Settings { site_rules: keep_sites, ..Settings::default() });
                st.info("Defaults restored. Save to apply.");
            }>"Restore default settings"</button>
        </div>
    }
}
