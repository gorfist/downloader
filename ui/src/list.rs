//! The download list: sortable, filterable, multi-select, virtualized (UI-3).

use crate::{
    state::{Dialog, Filter, SortKey, Store},
    util::{date_label, ext_of, live, percent, status_class, status_text},
};
use leptos::{ev, html, prelude::*};
use shared::*;

const ROW_H: f64 = 36.0;

pub fn matches_filter(d: &DownloadSummary, f: &Filter) -> bool {
    match f {
        Filter::All => true,
        Filter::Status(s) => s.matches(d.state),
        Filter::Category(c) => &d.category == c,
        Filter::Queue(q) => d.queue_id == Some(*q),
    }
}

fn filtered(st: Store) -> Vec<DownloadSummary> {
    let f = st.filter.get();
    let q = st.search.get().to_lowercase();
    let (key, asc) = st.sort.get();
    let mut v: Vec<DownloadSummary> = st.downloads.with(|v| {
        v.iter()
            .filter(|d| matches_filter(d, &f))
            .filter(|d| {
                q.is_empty()
                    || d.file_name.to_lowercase().contains(&q)
                    || d.url.to_lowercase().contains(&q)
            })
            .cloned()
            .collect()
    });
    v.sort_by(|a, b| {
        let o = match key {
            SortKey::Name => a.file_name.to_lowercase().cmp(&b.file_name.to_lowercase()),
            SortKey::Size => a.total.cmp(&b.total),
            SortKey::Progress => {
                let pa = percent(a.downloaded, a.total).unwrap_or(0.0);
                let pb = percent(b.downloaded, b.total).unwrap_or(0.0);
                pa.partial_cmp(&pb).unwrap_or(std::cmp::Ordering::Equal)
            }
            SortKey::Status => a.state.as_str().cmp(b.state.as_str()),
            SortKey::Added => a.id.cmp(&b.id),
        };
        if asc { o } else { o.reverse() }
    });
    if f == Filter::Queue(f_queue(&f)) {
        v.sort_by_key(|d| d.queue_pos);
    }
    v
}

fn f_queue(f: &Filter) -> QueueId {
    match f {
        Filter::Queue(q) => *q,
        _ => -1,
    }
}

pub fn visible_ids(st: Store) -> Vec<DownloadId> {
    filtered(st).into_iter().map(|d| d.id).collect()
}

#[component]
pub fn DownloadList() -> impl IntoView {
    let st = expect_context::<Store>();
    let rows = Memo::new(move |_| filtered(st));
    let scroll = RwSignal::new(0.0);
    let height = RwSignal::new(600.0);
    let body = NodeRef::<html::Div>::new();

    let measure = move || {
        if let Some(el) = body.get_untracked() {
            height.set(el.client_height() as f64);
        }
    };
    Effect::new(move |_| {
        if body.get().is_some() {
            measure();
        }
    });
    let _resize = window_event_listener(ev::resize, move |_| measure());

    let range = Memo::new(move |_| {
        let n = rows.with(|r| r.len());
        let first = ((scroll.get() / ROW_H).floor() as usize).saturating_sub(6);
        let count = (height.get() / ROW_H).ceil() as usize + 12;
        (first.min(n), (first + count).min(n))
    });

    let click_row = move |id: DownloadId, e: &web_sys::MouseEvent| {
        let additive = e.meta_key() || e.ctrl_key();
        if e.shift_key() {
            if let Some(anchor) = st.anchor.get_untracked() {
                let ids: Vec<DownloadId> = rows.with_untracked(|r| r.iter().map(|d| d.id).collect());
                let (a, b) = (
                    ids.iter().position(|&x| x == anchor),
                    ids.iter().position(|&x| x == id),
                );
                if let (Some(a), Some(b)) = (a, b) {
                    let (lo, hi) = (a.min(b), a.max(b));
                    st.selected.set(ids[lo..=hi].iter().copied().collect());
                    return;
                }
            }
        }
        if additive {
            st.selected.update(|s| {
                if !s.remove(&id) {
                    s.insert(id);
                }
            });
        } else {
            st.selected.set([id].into_iter().collect());
        }
        st.anchor.set(Some(id));
    };

    let header = move |label: &'static str, key: SortKey, class: &'static str| {
        view! {
            <div class=format!("hcell {class}") on:click=move |_| {
                st.sort.update(|(k, asc)| {
                    if *k == key { *asc = !*asc } else { *k = key; *asc = key == SortKey::Name }
                })
            }>
                {label}
                {move || {
                    let (k, asc) = st.sort.get();
                    (k == key).then(|| if asc { " ▲" } else { " ▼" })
                }}
            </div>
        }
    };

    // Header checkbox: checked when every visible row is selected,
    // half-checked when some are.
    let sel_state = move || {
        let ids: Vec<DownloadId> = rows.with(|r| r.iter().map(|d| d.id).collect());
        let n = st.selected.with(|s| ids.iter().filter(|id| s.contains(id)).count());
        (n > 0 && n == ids.len(), n > 0 && n < ids.len())
    };
    let toggle_all = move || {
        let ids: Vec<DownloadId> = rows.with_untracked(|r| r.iter().map(|d| d.id).collect());
        let (all, _) = sel_state();
        st.selected.update(|s| {
            for id in &ids {
                if all {
                    s.remove(id);
                } else {
                    s.insert(*id);
                }
            }
        });
    };

    view! {
        <section class="list">
            <SelectionBar visible=rows />
            <div class="list-head">
                <div class="hcell c-check" on:click=move |_| toggle_all()>
                    <input type="checkbox" title="Select all"
                        prop:checked=move || sel_state().0
                        prop:indeterminate=move || sel_state().1
                        on:click=move |e| e.stop_propagation()
                        on:change=move |_| toggle_all() />
                </div>
                {header("Name", SortKey::Name, "c-name")}
                {header("Size", SortKey::Size, "c-size")}
                {header("Progress", SortKey::Progress, "c-progress")}
                <div class="hcell c-speed">"Speed"</div>
                <div class="hcell c-eta">"Time left"</div>
                <div class="hcell c-conns" title="Open connections">"Conn"</div>
                {header("Status", SortKey::Status, "c-status")}
                {header("Added", SortKey::Added, "c-added")}
            </div>
            <div class="list-body" node_ref=body tabindex="0"
                on:scroll=move |_| {
                    if let Some(el) = body.get_untracked() {
                        scroll.set(el.scroll_top() as f64);
                    }
                }
                on:click=move |e: web_sys::MouseEvent| {
                    // Click on empty space clears the selection.
                    if let Some(t) = e.target() {
                        use wasm_bindgen::JsCast;
                        if t.dyn_ref::<web_sys::Element>().is_some_and(|el| el.class_list().contains("list-canvas")) {
                            st.selected.set(Default::default());
                        }
                    }
                }
            >
                <div class="list-canvas" style:height=move || format!("{}px", rows.with(|r| r.len()) as f64 * ROW_H)>
                    {move || {
                        let (a, b) = range.get();
                        rows.with(|r| {
                            r[a..b].iter().enumerate().map(|(i, d)| row(st, d.clone(), a + i, click_row)).collect_view()
                        })
                    }}
                </div>
                <Show when=move || rows.with(|r| r.is_empty())>
                    <div class="empty">
                        <div class="empty-title">{move || if st.downloads.with(|v| v.is_empty()) { "No downloads yet" } else { "Nothing here" }}</div>
                        <div class="empty-sub">"Press ⌘N, paste a link, or drop links here."</div>
                    </div>
                </Show>
            </div>
        </section>
    }
}

fn row(
    st: Store,
    d: DownloadSummary,
    idx: usize,
    click: impl Fn(DownloadId, &web_sys::MouseEvent) + Copy + 'static,
) -> impl IntoView {
    let id = d.id;
    let d2 = d.clone();
    let lv = Memo::new(move |_| live(st, &d2));
    let selected = move || st.selected.with(|s| s.contains(&id));
    let state = d.state;
    let total = d.total;
    let name = d.file_name.clone();
    let display_name = if name.is_empty() { d.url.clone() } else { name.clone() };
    let ext = ext_of(&name);
    let d3 = d.clone();
    let d4 = d.clone();

    view! {
        <div class="row" class:selected=selected
            style:top=format!("{}px", idx as f64 * ROW_H)
            on:click=move |e| click(id, &e)
            on:dblclick=move |_| match state {
                DownloadState::Completed => st.run("open_file", serde_json::json!({ "id": id })),
                DownloadState::Paused | DownloadState::Failed | DownloadState::Queued => st.start(vec![id]),
                _ => {}
            }
            on:contextmenu=move |e: web_sys::MouseEvent| {
                e.prevent_default();
                e.stop_propagation();
                if !st.selected.with_untracked(|s| s.contains(&id)) {
                    st.selected.set([id].into_iter().collect());
                    st.anchor.set(Some(id));
                }
                st.menu.set(Some((e.client_x(), e.client_y())));
            }
        >
            <div class="cell c-check"
                on:click=move |e| e.stop_propagation()
                on:dblclick=move |e| e.stop_propagation()>
                <input type="checkbox" prop:checked=selected
                    on:change=move |_| {
                        st.selected.update(|s| {
                            if !s.remove(&id) {
                                s.insert(id);
                            }
                        });
                        st.anchor.set(Some(id));
                    } />
            </div>
            <div class="cell c-name">
                <span class="ext">{ext}</span>
                <span class="name" title=display_name.clone()>{display_name.clone()}</span>
            </div>
            <div class="cell c-size">{move || {
                match lv.get().total.or(total) {
                    Some(t) => format_bytes(t),
                    None => "—".into(),
                }
            }}</div>
            <div class="cell c-progress">
                <div class="bar" class:done=state == DownloadState::Completed class:failed=state == DownloadState::Failed>
                    <div class="fill" style:width=move || {
                        let l = lv.get();
                        format!("{:.1}%", percent(l.downloaded, l.total).unwrap_or(0.0))
                    }></div>
                </div>
                <span class="pct">{move || {
                    let l = lv.get();
                    match percent(l.downloaded, l.total) {
                        Some(p) => format!("{p:.0}%"),
                        None => format_bytes(l.downloaded),
                    }
                }}</span>
            </div>
            <div class="cell c-speed">{move || {
                let l = lv.get();
                if state.is_active() && l.speed > 0 { format_speed(l.speed) } else { String::new() }
            }}</div>
            <div class="cell c-eta">{move || lv.get().eta.filter(|_| state.is_active()).map(format_duration).unwrap_or_default()}</div>
            <div class="cell c-conns">{move || { let c = lv.get().connections; if c > 0 { c.to_string() } else { String::new() } }}</div>
            <div class=format!("cell c-status {}", status_class(state))>{move || status_text(&d3, &lv.get())}</div>
            <div class="cell c-added">{date_label(d4.created_at)}</div>
        </div>
    }
}

/// Shown above the list while something is selected: what's selected and
/// what can be done with it.
#[component]
fn SelectionBar(visible: Memo<Vec<DownloadSummary>>) -> impl IntoView {
    let st = expect_context::<Store>();
    let count = move || st.selected.with(|s| s.len());
    let any = move || count() > 0;
    let selected_states = move || {
        let ids = st.selected.get();
        st.downloads.with(|v| {
            v.iter()
                .filter(|d| ids.contains(&d.id))
                .map(|d| d.state)
                .collect::<Vec<_>>()
        })
    };
    let can_start = move || {
        selected_states()
            .iter()
            .any(|s| matches!(s, DownloadState::Paused | DownloadState::Failed | DownloadState::Queued))
    };
    let can_pause = move || {
        selected_states()
            .iter()
            .any(|s| s.is_active() || *s == DownloadState::Queued)
    };
    let visible_count = move || visible.with(|v| v.len());
    let all_visible_selected = move || {
        st.selected
            .with(|s| visible.with(|v| v.iter().all(|d| s.contains(&d.id))))
    };

    view! {
        <Show when=any>
            <div class="selbar">
                <span class="selbar-count">{move || match count() {
                    1 => "1 selected".to_string(),
                    n => format!("{n} selected"),
                }}</span>
                <button class="btn small" disabled=move || !can_start()
                    on:click=move |_| st.start(st.selected_ids())>
                    {crate::util::icon("play")} <span>"Start"</span>
                </button>
                <button class="btn small" disabled=move || !can_pause()
                    on:click=move |_| st.pause(st.selected_ids())>
                    {crate::util::icon("pause")} <span>"Pause"</span>
                </button>
                <button class="btn small danger"
                    on:click=move |_| st.dialog.set(Dialog::Delete(st.selected_ids()))>
                    {crate::util::icon("trash")} <span>"Remove"</span>
                </button>
                <div class="tb-spacer"></div>
                <Show when=move || !all_visible_selected()>
                    <button class="btn small ghost" on:click=move |_| {
                        let ids: Vec<DownloadId> = visible.with_untracked(|v| v.iter().map(|d| d.id).collect());
                        st.selected.update(|s| s.extend(ids));
                    }>{move || format!("Select all {}", visible_count())}</button>
                </Show>
                <button class="btn small ghost" on:click=move |_| st.selected.set(Default::default())>
                    "Clear selection"
                </button>
            </div>
        </Show>
    }
}

/// Speed-limit dialog helper used by the context menu.
pub fn open_speed_limit(st: Store) {
    st.dialog.set(Dialog::SpeedLimit(st.selected_ids()));
}
