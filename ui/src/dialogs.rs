//! Dialog host and the small dialogs: remove, refresh address, speed limit,
//! power countdown. Also the context menu and toasts.

use crate::{
    add::AddDialog,
    api::call,
    media::MediaDialog,
    queues::QueuesDialog,
    settings::SettingsDialog,
    state::{Dialog, Store},
    util::{kb_string, parse_speed_kb},
};
use leptos::{prelude::*, task::spawn_local};
use shared::*;

/// Modal frame. Clicking the backdrop closes it.
#[component]
pub fn Modal(
    title: String,
    #[prop(optional)] wide: bool,
    children: Children,
) -> impl IntoView {
    let st = expect_context::<Store>();
    view! {
        <div class="backdrop" on:mousedown=move |e: web_sys::MouseEvent| {
            use wasm_bindgen::JsCast;
            if e.target().and_then(|t| t.dyn_into::<web_sys::Element>().ok()).is_some_and(|el| el.class_list().contains("backdrop")) {
                st.dialog.set(Dialog::None);
            }
        }>
            <div class="modal" class:wide=wide role="dialog">
                <div class="modal-head">
                    <h2>{title}</h2>
                    <button class="mini close" title="Close (Esc)" on:click=move |_| st.dialog.set(Dialog::None)>"✕"</button>
                </div>
                {children()}
            </div>
        </div>
    }
}

#[component]
pub fn DialogHost() -> impl IntoView {
    let st = expect_context::<Store>();
    move || match st.dialog.get() {
        Dialog::None => ().into_any(),
        Dialog::Add(urls) => view! { <AddDialog initial=urls /> }.into_any(),
        Dialog::Settings(tab) => view! { <SettingsDialog tab=tab /> }.into_any(),
        Dialog::Queues(q) => view! { <QueuesDialog initial=q /> }.into_any(),
        Dialog::Refresh(id) => view! { <RefreshDialog id=id /> }.into_any(),
        Dialog::Delete(ids) => view! { <DeleteDialog ids=ids /> }.into_any(),
        Dialog::SpeedLimit(ids) => view! { <SpeedLimitDialog ids=ids /> }.into_any(),
        Dialog::Countdown { name, action } => view! { <CountdownDialog name=name action=action /> }.into_any(),
        Dialog::Media(url) => view! { <MediaDialog url=url /> }.into_any(),
    }
}

#[component]
fn DeleteDialog(ids: Vec<DownloadId>) -> impl IntoView {
    let st = expect_context::<Store>();
    let n = ids.len();
    let any_done = ids
        .iter()
        .filter_map(|&id| st.get(id))
        .any(|d| d.state == DownloadState::Completed);
    let ids2 = ids.clone();
    let remove = move |delete_file: bool, ids: Vec<DownloadId>| {
        st.dialog.set(Dialog::None);
        st.run("remove", serde_json::json!({ "ids": ids, "delete_file": delete_file }));
    };
    let title = if n == 1 {
        let name = ids.first().and_then(|&id| st.get(id)).map(|d| d.file_name).unwrap_or_default();
        format!("Remove “{name}”?")
    } else {
        format!("Remove {n} downloads?")
    };
    view! {
        <Modal title=title>
            <p class="muted">"Unfinished parts are deleted. Finished files stay on disk unless you choose to delete them; they go to the Trash."</p>
            <div class="modal-foot">
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
                {any_done.then(|| {
                    let ids = ids2.clone();
                    view! { <button class="btn danger" on:click=move |_| remove(true, ids.clone())>"Remove and move files to Trash"</button> }
                })}
                <button class="btn primary" on:click=move |_| remove(false, ids.clone())>"Remove from list"</button>
            </div>
        </Modal>
    }
}

#[component]
fn RefreshDialog(id: DownloadId) -> impl IntoView {
    let st = expect_context::<Store>();
    let url = RwSignal::new(String::new());
    let busy = RwSignal::new(false);
    let err = RwSignal::new(None::<String>);
    let name = st.get(id).map(|d| d.file_name).unwrap_or_default();
    let submit = move || {
        let u = url.get_untracked().trim().to_string();
        if u.is_empty() {
            return;
        }
        busy.set(true);
        err.set(None);
        spawn_local(async move {
            match call::<()>("refresh_address", serde_json::json!({ "id": id, "url": u })).await {
                Ok(()) => {
                    st.dialog.set(Dialog::None);
                    st.info("New address accepted; continuing.");
                }
                Err(e) => err.set(Some(e)),
            }
            busy.set(false);
        });
    };
    view! {
        <Modal title="Refresh address".to_string()>
            <p class="muted">{format!("Paste a new link for “{name}”. Progress is kept if the new link points to the same file (same size and version).")}</p>
            <input class="field" type="url" placeholder="https://…" autofocus
                prop:value=move || url.get() on:input=move |e| url.set(event_target_value(&e))
                on:keydown=move |e: web_sys::KeyboardEvent| if e.key() == "Enter" { submit() } />
            {move || err.get().map(|e| view! { <div class="form-error">{e}</div> })}
            <div class="modal-foot">
                <button class="btn ghost" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
                <button class="btn primary" disabled=move || busy.get() on:click=move |_| submit()>
                    {move || if busy.get() { "Checking…" } else { "Use this address" }}
                </button>
            </div>
        </Modal>
    }
}

#[component]
fn SpeedLimitDialog(ids: Vec<DownloadId>) -> impl IntoView {
    let st = expect_context::<Store>();
    let current = ids.first().and_then(|&id| st.get(id)).and_then(|d| d.speed_limit);
    let value = RwSignal::new(kb_string(current));
    let apply = move |limit: Option<u64>| {
        for &id in &ids {
            st.run("set_speed_limit", serde_json::json!({ "id": id, "limit": limit }));
        }
        st.dialog.set(Dialog::None);
    };
    let apply2 = apply.clone();
    view! {
        <Modal title="Speed limit for this download".to_string()>
            <label class="row-field">
                <span>"Limit (KB/s)"</span>
                <input class="field" type="number" min="1" placeholder="No limit"
                    prop:value=move || value.get() on:input=move |e| value.set(event_target_value(&e)) />
            </label>
            <div class="modal-foot">
                <button class="btn ghost" on:click=move |_| apply2(None)>"Remove limit"</button>
                <button class="btn primary" on:click=move |_| apply(parse_speed_kb(&value.get_untracked()))>"Apply"</button>
            </div>
        </Modal>
    }
}

#[component]
fn CountdownDialog(name: String, action: OnComplete) -> impl IntoView {
    let st = expect_context::<Store>();
    let left = RwSignal::new(60i32);
    let verb = if action == OnComplete::Shutdown { "shut down" } else { "go to sleep" };
    let handle = set_interval_with_handle(
        move || {
            let n = left.get_untracked() - 1;
            left.set(n);
            if n == 0 {
                st.dialog.set(Dialog::None);
                st.run("power_action", serde_json::json!({ "action": action }));
            }
        },
        std::time::Duration::from_secs(1),
    )
    .ok();
    on_cleanup(move || {
        if let Some(h) = handle {
            h.clear();
        }
    });
    view! {
        <Modal title=format!("Queue “{name}” finished")>
            <p class="countdown">{move || format!("The computer will {verb} in {} seconds.", left.get().max(0))}</p>
            <div class="modal-foot">
                <button class="btn ghost" on:click=move |_| {
                    st.dialog.set(Dialog::None);
                    st.run("power_action", serde_json::json!({ "action": action }));
                }>{format!("{} now", if action == OnComplete::Shutdown { "Shut down" } else { "Sleep" })}</button>
                <button class="btn primary" on:click=move |_| st.dialog.set(Dialog::None)>"Cancel"</button>
            </div>
        </Modal>
    }
}

#[component]
pub fn ContextMenu() -> impl IntoView {
    let st = expect_context::<Store>();
    move || {
        let (x, y) = st.menu.get()?;
        let ids = st.selected_ids();
        let items: Vec<DownloadSummary> = ids.iter().filter_map(|&id| st.get(id)).collect();
        if items.is_empty() {
            return None;
        }
        let one = (items.len() == 1).then(|| items[0].clone());
        let any_active = items.iter().any(|d| d.state.is_active());
        let any_stopped = items.iter().any(|d| {
            matches!(d.state, DownloadState::Paused | DownloadState::Failed | DownloadState::Queued)
        });
        let queues = st.queues.get();
        let close = move || st.menu.set(None);
        let ids_m = ids.clone();
        Some(view! {
            <div class="ctx" style:left=format!("{x}px") style:top=format!("{y}px")
                on:click=move |e: web_sys::MouseEvent| e.stop_propagation()>
                {one.clone().filter(|d| d.state == DownloadState::Completed).map(|d| view! {
                    <button on:click=move |_| { close(); st.run("open_file", serde_json::json!({ "id": d.id })) }>"Open"</button>
                })}
                {one.clone().map(|d| view! {
                    <button on:click=move |_| { close(); st.run("show_in_folder", serde_json::json!({ "id": d.id })) }>"Show in folder"</button>
                    <button on:click={let u = d.url.clone(); move |_| { close(); st.run("copy_text", serde_json::json!({ "text": u.clone() })) }}>"Copy address"</button>
                })}
                <hr/>
                {any_stopped.then(|| view! { <button on:click=move |_| { close(); st.start(st.selected_ids()) }>"Resume"</button> })}
                {any_active.then(|| view! { <button on:click=move |_| { close(); st.pause(st.selected_ids()) }>"Pause"</button> })}
                {one.clone().filter(|d| d.kind == DownloadKind::Http && d.state != DownloadState::Completed).map(|d| view! {
                    <button on:click=move |_| { close(); st.dialog.set(Dialog::Refresh(d.id)) }>"Refresh address…"</button>
                })}
                <button on:click=move |_| { close(); crate::list::open_speed_limit(st) }>"Speed limit…"</button>
                {one.clone().map(|d| view! {
                    <button on:click=move |_| { close(); st.run("restart", serde_json::json!({ "id": d.id })) }>"Download again"</button>
                })}
                <hr/>
                <div class="ctx-label">"Move to queue"</div>
                {queues.into_iter().map(|q| {
                    let ids = ids_m.clone();
                    view! { <button class="indent" on:click=move |_| { close(); st.run("move_to_queue", serde_json::json!({ "ids": ids.clone(), "queue_id": q.id })) }>{q.name.clone()}</button> }
                }).collect_view()}
                {
                    let ids = ids_m.clone();
                    view! { <button class="indent" on:click=move |_| { close(); st.run("move_to_queue", serde_json::json!({ "ids": ids.clone(), "queue_id": null })) }>"No queue"</button> }
                }
                <hr/>
                <button class="danger" on:click=move |_| { close(); st.dialog.set(Dialog::Delete(st.selected_ids())) }>"Remove…"</button>
            </div>
        })
    }
}

#[component]
pub fn ToastView() -> impl IntoView {
    let st = expect_context::<Store>();
    move || {
        st.toast.get().map(|t| {
            view! {
                <div class="toast" class:error=t.error on:click=move |_| st.toast.set(None)>{t.text}</div>
            }
        })
    }
}
