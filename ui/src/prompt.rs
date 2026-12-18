//! The small clipboard prompt window (CLIP-4).

use crate::api::{self, call, call0};
use leptos::{prelude::*, task::spawn_local};

#[component]
pub fn Prompt() -> impl IntoView {
    let url = RwSignal::new(None::<String>);
    let left = RwSignal::new(10i32);
    let load = move || {
        spawn_local(async move {
            if let Ok(u) = call0::<Option<String>>("clipboard_prompt_url").await {
                url.set(u);
                left.set(10);
            }
        });
    };
    load();
    api::listen::<()>("prompt-url", move |_| load());

    let answer = move |action: &'static str| {
        let u = url.get_untracked().unwrap_or_default();
        spawn_local(async move {
            let _ = call::<()>("clipboard_prompt_answer", serde_json::json!({ "url": u, "action": action })).await;
        });
    };
    let handle = set_interval_with_handle(
        move || {
            let n = left.get_untracked() - 1;
            left.set(n);
            if n == 0 {
                answer("ignore");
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

    let name = move || {
        url.get()
            .map(|u| {
                let path = u.split(['?', '#']).next().unwrap_or("").to_string();
                let last = path.trim_end_matches('/').rsplit('/').next().unwrap_or("").to_string();
                if last.is_empty() || !last.contains('.') { crate::util::host_of(&u) } else { last }
            })
            .unwrap_or_default()
    };

    view! {
        <div class="prompt">
            <div class="prompt-title">"Download this?"</div>
            <div class="prompt-name" title=move || url.get().unwrap_or_default()>{name}</div>
            <div class="prompt-actions">
                <button class="btn ghost small" on:click=move |_| answer("ignore")>{move || format!("Ignore ({})", left.get().max(0))}</button>
                <button class="btn small" on:click=move |_| answer("options")>"Options…"</button>
                <button class="btn primary small" on:click=move |_| answer("download")>"Download"</button>
            </div>
        </div>
    }
}
