//! Details panel for the selected download, with the segment map (UI-4).

use crate::{
    state::{Dialog, Store},
    util::{live, percent},
};
use leptos::prelude::*;
use shared::*;

#[component]
pub fn Details() -> impl IntoView {
    let st = expect_context::<Store>();
    let selected = Memo::new(move |_| st.single_selected());
    let multi = move || st.selected.with(|s| s.len());

    view! {
        <aside class="details">
            {move || match selected.get() {
                Some(d) => details_for(st, d).into_any(),
                None => {
                    let n = multi();
                    view! {
                        <div class="details-empty">
                            {if n > 1 { format!("{n} downloads selected") } else { "Select a download to see its details.".to_string() }}
                        </div>
                    }.into_any()
                }
            }}
        </aside>
    }
}

fn details_for(st: Store, d: DownloadSummary) -> impl IntoView {
    let id = d.id;
    let d_live = d.clone();
    let lv = Memo::new(move |_| live(st, &d_live));
    let segs = Memo::new(move |_| {
        st.progress
            .with(|p| p.get(&id).map(|p| (p.segments.clone(), p.total, p.host_limit)))
    });
    let error = d.error.clone();
    let state = d.state;
    let path = d.path();
    let url = d.url.clone();
    let url_title = d.url.clone();
    let url2 = d.url.clone();
    let queue = d.queue_id.map(|q| st.queue_name(q));
    let resumable = match d.resumable {
        Some(true) => "Yes",
        Some(false) => "No (server doesn't support it)",
        None => "Not known yet",
    };
    let limit = d
        .speed_limit
        .map(format_speed)
        .unwrap_or_else(|| "None".into());

    let error_actions = error.clone().map(|e| {
        let fix = match e.code {
            ErrorCode::Forbidden | ErrorCode::NotFound => Some(view! {
                <button class="btn small" on:click=move |_| st.dialog.set(Dialog::Refresh(id))>"Refresh address…"</button>
            }.into_any()),
            ErrorCode::FileChanged | ErrorCode::ChecksumMismatch => Some(view! {
                <button class="btn small" on:click=move |_| st.run("restart", serde_json::json!({ "id": id }))>"Restart from the beginning"</button>
            }.into_any()),
            ErrorCode::AuthRequired => Some(view! {
                <button class="btn small" on:click=move |_| st.dialog.set(Dialog::Settings("sites".into()))>"Add a site login…"</button>
            }.into_any()),
            _ => None,
        };
        view! {
            <div class="error-box">
                <div>{e.message.clone()}</div>
                <div class="error-actions">
                    {fix}
                    <button class="btn small ghost" on:click=move |_| st.start(vec![id])>"Retry"</button>
                </div>
            </div>
        }
    });

    view! {
        <div class="details-inner">
            <div class="details-head">
                <div class="details-title" title=d.file_name.clone()>{if d.file_name.is_empty() { d.url.clone() } else { d.file_name.clone() }}</div>
                <div class="details-actions">
                    {(state == DownloadState::Completed).then(|| view! {
                        <button class="btn small" on:click=move |_| st.run("open_file", serde_json::json!({ "id": id }))>"Open"</button>
                    })}
                    <button class="btn small ghost" on:click=move |_| st.run("show_in_folder", serde_json::json!({ "id": id }))>"Show in folder"</button>
                </div>
            </div>
            {error_actions}
            <div class="segmap-wrap">
                <div class="segmap">
                    {move || {
                        let l = lv.get();
                        match segs.get() {
                            Some((list, Some(total), _)) if total > 0 && !list.is_empty() => list.into_iter().map(|s| {
                                let left = s.start as f64 / total as f64 * 100.0;
                                let width = (s.end.saturating_sub(s.start)) as f64 / total as f64 * 100.0;
                                let fill = if s.end > s.start { s.done as f64 / (s.end - s.start) as f64 * 100.0 } else { 100.0 };
                                view! {
                                    <div class="seg" class:active=s.active style:left=format!("{left:.3}%") style:width=format!("{width:.3}%")>
                                        <div class="seg-fill" style:width=format!("{:.1}%", fill.min(100.0))></div>
                                    </div>
                                }
                            }).collect_view().into_any(),
                            _ => {
                                let p = percent(l.downloaded, l.total).unwrap_or(0.0);
                                view! { <div class="seg"  style:left="0%" style:width="100%"><div class="seg-fill" style:width=format!("{p:.1}%")></div></div> }.into_any()
                            }
                        }
                    }}
                </div>
                <div class="segmap-caption">
                    {move || {
                        let l = lv.get();
                        let mut s = match l.total {
                            Some(t) => format!("{} of {}", format_bytes(l.downloaded), format_bytes(t)),
                            None => format_bytes(l.downloaded),
                        };
                        if state.is_active() {
                            s.push_str(&format!(" · {} · {} connection{}", format_speed(l.speed), l.connections, if l.connections == 1 { "" } else { "s" }));
                            if let Some(e) = l.eta { s.push_str(&format!(" · {} left", format_duration(e))); }
                        }
                        s
                    }}
                    {move || segs.get().and_then(|(_, _, limit)| limit).map(|n| view! {
                        <span class="warn">{format!(" · Server limited connections to {n}")}</span>
                    })}
                </div>
            </div>
            <dl class="props">
                <dt>"Address"</dt>
                <dd class="mono">
                    <span class="truncate" title=url_title>{url}</span>
                    <button class="mini" title="Copy address" on:click=move |_| st.run("copy_text", serde_json::json!({ "text": url2.clone() }))>"Copy"</button>
                </dd>
                <dt>"Saved to"</dt><dd class="mono truncate" title=path.clone()>{path.clone()}</dd>
                <dt>"Category"</dt><dd>{d.category.clone()}</dd>
                <dt>"Queue"</dt><dd>{queue.unwrap_or_else(|| "—".into())}</dd>
                <dt>"Resumable"</dt><dd>{resumable}</dd>
                <dt>"Connections"</dt><dd>{format!("up to {}", d.max_connections)}</dd>
                <dt>"Speed limit"</dt><dd>{limit}</dd>
                {d.checksum.clone().map(|c| view! { <dt>"Checksum"</dt><dd class="mono truncate">{c}</dd> })}
            </dl>
        </div>
    }
}
