mod add;
mod api;
mod app;
mod details;
mod dialogs;
mod list;
mod media;
mod prompt;
mod queues;
mod settings;
mod state;
mod util;

fn main() {
    console_error_panic_hook::set_once();
    let hash = web_sys::window()
        .and_then(|w| w.location().hash().ok())
        .unwrap_or_default();
    if hash == "#prompt" {
        if let Some(body) = web_sys::window().and_then(|w| w.document()).and_then(|d| d.body()) {
            body.set_class_name("prompt-body");
        }
        leptos::mount::mount_to_body(prompt::Prompt);
    } else {
        leptos::mount::mount_to_body(app::App);
    }
}
