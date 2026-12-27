//! The small icon in the menu bar. DBGuard keeps working there when its window
//! is closed, because agents can ask for something at any time.

use std::sync::Arc;

use dbguard_core::{engine::Engine, model::Status};
use tauri::{
    AppHandle, Manager, Wry,
    image::Image,
    menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem},
    tray::{TrayIcon, TrayIconBuilder},
};

pub struct Tray {
    icon: TrayIcon,
    waiting: MenuItem<Wry>,
    pause: CheckMenuItem<Wry>,
}

pub fn show(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

pub fn switch_pause(app: &AppHandle) {
    let engine = app.state::<Arc<Engine>>();
    if let Ok(mut settings) = engine.settings() {
        settings.paused = !settings.paused;
        let _ = engine.save_settings(&settings); // `update` shows what is true
    }
    update(app);
}

/// Quits, unless a change is being written at this moment.
pub fn quit(app: &AppHandle) {
    app.exit(0);
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    let waiting = MenuItem::with_id(app, "open", "Open DBGuard", true, None::<&str>)?;
    let pause = CheckMenuItem::with_id(app, "pause", "Pause agents", true, false, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "quit", "Quit DBGuard", true, None::<&str>)?;
    let line = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&waiting, &pause, &line, &quit_item])?;
    let icon = TrayIconBuilder::with_id("main");
    // A template takes on the menu bar's own colour, light or dark. Other
    // systems have no such thing, so they get the coloured icon.
    #[cfg(target_os = "macos")]
    let icon = icon.icon_templated(Image::from_bytes(include_bytes!("../icons/tray.png"))?);
    #[cfg(not(target_os = "macos"))]
    let icon = icon.icon(Image::from_bytes(include_bytes!("../icons/32x32.png"))?);
    let icon = icon
        .tooltip("DBGuard")
        .menu(&menu)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show(app),
            "pause" => switch_pause(app),
            "quit" => quit(app),
            _ => {}
        })
        .build(app)?;
    app.manage(Tray {
        icon,
        waiting,
        pause,
    });
    update(app);
    Ok(())
}

/// Shows how many changes wait, and whether agents are paused.
pub fn update(app: &AppHandle) {
    let (Some(tray), engine) = (app.try_state::<Tray>(), app.state::<Arc<Engine>>()) else {
        return;
    };
    let changes = engine.changes(100).unwrap_or_default();
    let count = changes
        .iter()
        .filter(|c| c.status == Status::Waiting)
        .count();
    let _ = tray.icon.set_title((count > 0).then(|| count.to_string()));
    let _ = tray.waiting.set_text(match count {
        0 => "Open DBGuard".to_owned(),
        1 => "Open DBGuard (1 change is waiting)".to_owned(),
        n => format!("Open DBGuard ({n} changes are waiting)"),
    });
    let paused = engine.settings().is_ok_and(|s| s.paused);
    let _ = tray.pause.set_checked(paused);
    #[cfg(target_os = "macos")]
    if let Some(item) = app.try_state::<crate::menu::Pause>() {
        let _ = item.0.set_checked(paused);
    }
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.set_badge_count((count > 0).then_some(count as i64)); // on the Dock
    }
}
