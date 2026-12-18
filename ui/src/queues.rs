//! Queues and scheduler (Q-1..Q-4).

use crate::{
    api::call,
    dialogs::Modal,
    state::{Dialog, Store},
};
use leptos::{prelude::*, task::spawn_local};
use shared::*;

const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[component]
pub fn QueuesDialog(initial: Option<QueueId>) -> impl IntoView {
    let st = expect_context::<Store>();
    let current = RwSignal::new(initial.unwrap_or(MAIN_QUEUE_ID));
    let new_name = RwSignal::new(String::new());

    let create = move || {
        let name = new_name.get_untracked();
        if name.trim().is_empty() {
            return;
        }
        spawn_local(async move {
            match call::<QueueId>("create_queue", serde_json::json!({ "name": name.trim(), "max_concurrent": 3 })).await {
                Ok(id) => {
                    new_name.set(String::new());
                    st.load_queues();
                    current.set(id);
                }
                Err(e) => st.error(e),
            }
        });
    };

    view! {
        <Modal title="Queues".to_string() wide=true>
            <div class="queues">
                <div class="queue-list">
                    {move || st.queues.get().into_iter().map(|q| {
                        let id = q.id;
                        view! {
                            <button class="side-item" class:active=move || current.get() == id on:click=move |_| current.set(id)>
                                <span class="side-label">{q.name.clone()}</span>
                                {q.running.then(|| view! { <span class="dot running"></span> })}
                            </button>
                        }
                    }).collect_view()}
                    <div class="inline new-queue">
                        <input class="field" type="text" placeholder="New queue" prop:value=move || new_name.get()
                            on:input=move |e| new_name.set(event_target_value(&e))
                            on:keydown=move |e: web_sys::KeyboardEvent| if e.key() == "Enter" { create() } />
                        <button class="btn small" on:click=move |_| create()>"Add"</button>
                    </div>
                </div>
                <div class="queue-edit">
                    {move || {
                        let id = current.get();
                        st.queues.get().into_iter().find(|q| q.id == id).map(|q| view! { <QueueEditor queue=q /> })
                    }}
                </div>
            </div>
            <div class="modal-foot">
                <div class="tb-spacer"></div>
                <button class="btn primary" on:click=move |_| st.dialog.set(Dialog::None)>"Done"</button>
            </div>
        </Modal>
    }
}

#[component]
fn QueueEditor(queue: Queue) -> impl IntoView {
    let st = expect_context::<Store>();
    let id = queue.id;
    let name = RwSignal::new(queue.name.clone());
    let max = RwSignal::new(queue.max_concurrent.to_string());
    let scheduled = RwSignal::new(queue.schedule.is_some());
    let sched = queue.schedule.clone().unwrap_or(Schedule {
        start: "01:00".into(),
        stop: Some("07:00".into()),
        days: vec![],
    });
    let start = RwSignal::new(sched.start.clone());
    let has_stop = RwSignal::new(sched.stop.is_some());
    let stop = RwSignal::new(sched.stop.clone().unwrap_or_else(|| "07:00".into()));
    let days = RwSignal::new(sched.days.clone());
    let on_complete = RwSignal::new(queue.on_complete);
    let running = queue.running;

    let save = move || {
        let q = Queue {
            id,
            name: name.get_untracked().trim().to_string(),
            max_concurrent: max.get_untracked().trim().parse().unwrap_or(3).clamp(1, 20),
            schedule: scheduled.get_untracked().then(|| Schedule {
                start: start.get_untracked(),
                stop: has_stop.get_untracked().then(|| stop.get_untracked()),
                days: days.get_untracked(),
            }),
            on_complete: on_complete.get_untracked(),
            running,
        };
        spawn_local(async move {
            match call::<()>("update_queue", serde_json::json!({ "queue": q })).await {
                Ok(()) => st.info("Queue saved."),
                Err(e) => st.error(e),
            }
        });
    };

    let items = move || {
        let mut v: Vec<DownloadSummary> = st
            .downloads
            .with(|v| v.iter().filter(|d| d.queue_id == Some(id)).cloned().collect());
        v.sort_by_key(|d| (d.queue_pos, d.id));
        v
    };
    let reorder = move |from: usize, to: usize| {
        let mut ids: Vec<DownloadId> = items().into_iter().map(|d| d.id).collect();
        if to >= ids.len() {
            return;
        }
        ids.swap(from, to);
        st.run("reorder_queue", serde_json::json!({ "ids": ids }));
    };
    let launch_at_login = move || st.settings.with(|s| s.launch_at_login);

    view! {
        <div class="form-grid">
            <label>"Name"</label>
            <input class="field" type="text" prop:value=move || name.get() on:input=move |e| name.set(event_target_value(&e)) />
            <label>"Downloads at once"</label>
            <input class="field narrow" type="number" min="1" max="20" prop:value=move || max.get() on:input=move |e| max.set(event_target_value(&e)) />
            <label>"When finished"</label>
            <select class="field" on:change=move |e| on_complete.set(match event_target_value(&e).as_str() {
                "notify" => OnComplete::Notify, "quit" => OnComplete::Quit, "sleep" => OnComplete::Sleep,
                "shutdown" => OnComplete::Shutdown, _ => OnComplete::Nothing })>
                {[("nothing", "Do nothing", OnComplete::Nothing), ("notify", "Notify me", OnComplete::Notify), ("quit", "Quit Downloader", OnComplete::Quit),
                  ("sleep", "Put the computer to sleep", OnComplete::Sleep), ("shutdown", "Shut down the computer", OnComplete::Shutdown)]
                    .into_iter().map(|(v, l, oc)| view! { <option value=v selected=move || on_complete.get() == oc>{l}</option> }).collect_view()}
            </select>
        </div>
        <label class="check">
            <input type="checkbox" prop:checked=move || scheduled.get() on:change=move |e| scheduled.set(event_target_checked(&e)) />
            <span>"Start on a schedule"</span>
        </label>
        <Show when=move || scheduled.get()>
            <div class="form-grid">
                <label>"Start at"</label>
                <input class="field narrow" type="time" prop:value=move || start.get() on:input=move |e| start.set(event_target_value(&e)) />
                <label>
                    <input type="checkbox" prop:checked=move || has_stop.get() on:change=move |e| has_stop.set(event_target_checked(&e)) />
                    " Stop at"
                </label>
                <input class="field narrow" type="time" disabled=move || !has_stop.get() prop:value=move || stop.get() on:input=move |e| stop.set(event_target_value(&e)) />
                <label>"Days"</label>
                <div class="days">
                    {DAYS.iter().enumerate().map(|(i, d)| {
                        let i = i as u8;
                        view! {
                            <label class="day" class:on=move || days.with(|v| v.contains(&i))>
                                <input type="checkbox" prop:checked=move || days.with(|v| v.contains(&i))
                                    on:change=move |e| days.update(|v| { if event_target_checked(&e) { if !v.contains(&i) { v.push(i) } } else { v.retain(|x| *x != i) } }) />
                                {*d}
                            </label>
                        }
                    }).collect_view()}
                </div>
            </div>
            <p class="muted small">"No days selected means every day. Schedules run only while Downloader is running."
                {move || (!launch_at_login()).then(|| " Turn on “Launch at login” in Settings so they don't get missed.")}</p>
        </Show>
        <div class="inline">
            <button class="btn small primary" on:click=move |_| save()>"Save"</button>
            {if running {
                view! { <button class="btn small" on:click=move |_| st.run("stop_queue", serde_json::json!({ "id": id }))>"Stop queue"</button> }.into_any()
            } else {
                view! { <button class="btn small" on:click=move |_| st.run("start_queue", serde_json::json!({ "id": id }))>"Start queue now"</button> }.into_any()
            }}
            {(id != MAIN_QUEUE_ID).then(|| view! {
                <button class="btn small danger" on:click=move |_| st.run("delete_queue", serde_json::json!({ "id": id }))>"Delete queue"</button>
            })}
        </div>
        <h3>"In this queue"</h3>
        <div class="queue-items">
            {move || {
                let list = items();
                let n = list.len();
                if n == 0 {
                    return view! { <div class="muted small">"Empty. Add downloads with “Add to queue” or the right-click menu."</div> }.into_any();
                }
                list.into_iter().enumerate().map(|(i, d)| {
                    let did = d.id;
                    view! {
                        <div class="queue-item">
                            <span class="pos">{i + 1}</span>
                            <span class="name truncate">{d.file_name.clone()}</span>
                            <span class=format!("small {}", crate::util::status_class(d.state))>{d.state.label()}</span>
                            <button class="mini" title="Move up" disabled=i == 0 on:click=move |_| reorder(i, i.saturating_sub(1))>"▲"</button>
                            <button class="mini" title="Move down" disabled=i + 1 == n on:click=move |_| reorder(i, i + 1)>"▼"</button>
                            <button class="mini" title="Take out of the queue" on:click=move |_| st.run("move_to_queue", serde_json::json!({ "ids": [did], "queue_id": null }))>"✕"</button>
                        </div>
                    }
                }).collect_view().into_any()
            }}
        </div>
    }
}
