//! Tray / menu bar icon and menu (UI-6).

use crate::{AppState, system};
use engine::shared::{AddRequest, format_speed};
use tauri::{
    AppHandle, Emitter, Manager, Wry,
    image::Image,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem, Submenu},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};

const TRAY_ID: &str = "main";

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let state = app.state::<AppState>();
    let settings = state.engine.settings();
    let limit = settings.global_speed_limit;

    let mut limit_items: Vec<CheckMenuItem<Wry>> = vec![CheckMenuItem::with_id(
        app,
        "limit_off",
        "Off",
        true,
        limit.is_none(),
        None::<&str>,
    )?];
    for p in &settings.speed_presets {
        limit_items.push(CheckMenuItem::with_id(
            app,
            format!("limit_{p}"),
            format_speed(*p),
            true,
            limit == Some(*p),
            None::<&str>,
        )?);
    }
    let custom_label = match limit {
        Some(l) if !settings.speed_presets.contains(&l) => format!("Custom ({})…", format_speed(l)),
        _ => "Custom…".to_string(),
    };
    let custom = CheckMenuItem::with_id(
        app,
        "limit_custom",
        custom_label,
        true,
        limit.is_some_and(|l| !settings.speed_presets.contains(&l)),
        None::<&str>,
    )?;
    let mut refs: Vec<&dyn tauri::menu::IsMenuItem<Wry>> = limit_items
        .iter()
        .map(|i| i as &dyn tauri::menu::IsMenuItem<Wry>)
        .collect();
    refs.push(&custom);
    let speed = Submenu::with_items(app, "Speed limit", true, &refs)?;

    let clipboard = CheckMenuItem::with_id(
        app,
        "clipboard",
        "Clipboard monitoring",
        true,
        settings.clipboard_monitor,
        None::<&str>,
    )?;
    Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "open", "Open Downloader", true, None::<&str>)?,
            &MenuItem::with_id(app, "add_clipboard", "Add URL from clipboard", true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "pause_all", "Pause all", true, None::<&str>)?,
            &MenuItem::with_id(app, "resume_all", "Resume all", true, None::<&str>)?,
            &speed,
            &clipboard,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, "quit", "Quit Downloader", true, None::<&str>)?,
        ],
    )
}

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let menu = build_menu(app)?;
    let icon = Image::from_bytes(include_bytes!("../icons/tray.png"))?;
    TrayIconBuilder::with_id(TRAY_ID)
        .icon_templated(icon)
        .tooltip("Downloader")
        .menu(&menu)
        .show_menu_on_left_click(cfg!(target_os = "macos"))
        .on_menu_event(|app, event| handle_menu(app, event.id().as_ref()))
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                if !cfg!(target_os = "macos") {
                    system::show_main(tray.app_handle());
                }
            }
        })
        .build(app)?;
    Ok(())
}

pub fn refresh_menu(app: &AppHandle) {
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(TRAY_ID), build_menu(app)) {
        let _ = tray.set_menu(Some(menu));
    }
}

/// Total speed next to the menu bar icon (macOS, optional).
pub fn set_speed_title(app: &AppHandle, bytes_per_sec: Option<u64>) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let title = bytes_per_sec.map(format_speed);
        #[cfg(target_os = "macos")]
        let _ = tray.set_title(title.as_deref());
        let tip = match &title {
            Some(t) => format!("Downloader — {t}"),
            None => "Downloader".into(),
        };
        let _ = tray.set_tooltip(Some(tip));
    }
}

fn handle_menu(app: &AppHandle, id: &str) {
    let state = app.state::<AppState>();
    let engine = state.engine.clone();
    match id {
        "open" => system::show_main(app),
        "add_clipboard" => {
            let urls = crate::clipboard::read_text()
                .map(|t| crate::clipboard::extract_urls(&t))
                .unwrap_or_default();
            system::show_main(app);
            if urls.len() == 1 && engine.settings().clipboard_monitor {
                // One link: start it right away, like the clipboard prompt does.
                if let Err(e) = engine.add(AddRequest::now(&urls[0])) {
                    let _ = app.emit("toast", e.to_string());
                }
            } else {
                let _ = app.emit("open-add", urls.join("\n"));
            }
        }
        "pause_all" => {
            tauri::async_runtime::spawn(async move { engine.pause_all().await });
        }
        "resume_all" => {
            let _ = engine.resume_all();
        }
        "limit_off" => {
            let _ = engine.set_global_limit(None);
            refresh_menu(app);
        }
        "limit_custom" => {
            system::show_main(app);
            let _ = app.emit("open-settings", "speed");
            refresh_menu(app);
        }
        "clipboard" => {
            let mut s = engine.settings();
            s.clipboard_monitor = !s.clipboard_monitor;
            let _ = engine.update_settings(s);
            refresh_menu(app);
        }
        "quit" => system::request_quit(app, true),
        other => {
            if let Some(v) = other.strip_prefix("limit_").and_then(|v| v.parse::<u64>().ok()) {
                let _ = engine.set_global_limit(Some(v));
                refresh_menu(app);
            }
        }
    }
}
