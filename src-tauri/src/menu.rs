//! The menu at the top of the screen. Without it, copy and paste do not work on
//! a Mac. What only the window can do is sent to it by name.

use tauri::{
    AppHandle, Emitter, Manager, Wry,
    menu::{
        AboutMetadata, CheckMenuItem, HELP_SUBMENU_ID, IsMenuItem, Menu, MenuEvent, MenuItem,
        PredefinedMenuItem as Item, Submenu, WINDOW_SUBMENU_ID,
    },
};

use crate::tray;

/// Marks what is for the window.
const UI: &str = "ui:";

pub struct Pause(pub CheckMenuItem<Wry>);

pub fn build(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let line = || Item::separator(app);
    let ui = |id: &str, text: &str, keys: Option<&str>| {
        MenuItem::with_id(app, format!("{UI}{id}"), text, true, keys)
    };
    let menu = |id: &str, name: &str, items: &[&dyn IsMenuItem<Wry>]| {
        Submenu::with_id_and_items(app, id, name, true, items)
    };
    let about = AboutMetadata {
        version: Some(env!("CARGO_PKG_VERSION").into()),
        // The version is not said twice.
        short_version: Some(String::new()),
        ..Default::default()
    };
    // Other names than in the icon's menu, because both hear about every click.
    let pause = CheckMenuItem::with_id(
        app,
        "pause-agents",
        "Pause Agents",
        true,
        false,
        None::<&str>,
    )?;
    app.manage(Pause(pause.clone()));
    // Our own, so that it can wait for a running change.
    let quit = MenuItem::with_id(app, "quit-app", "Quit DBGuard", true, Some("CmdOrCtrl+Q"))?;
    let appearance = menu(
        "appearance",
        "Appearance",
        &[
            &ui("theme-system", "Same as the Mac", None)?,
            &ui("theme-light", "Light", None)?,
            &ui("theme-dark", "Dark", None)?,
        ],
    )?;
    Menu::with_items(
        app,
        &[
            &menu(
                "app",
                "DBGuard",
                &[
                    &Item::about(app, None, Some(about))?,
                    &ui("updates", "Check for Updates…", None)?,
                    &line()?,
                    &ui("settings", "Settings…", Some("CmdOrCtrl+,"))?,
                    &line()?,
                    &Item::services(app, None)?,
                    &line()?,
                    &Item::hide(app, None)?,
                    &Item::hide_others(app, None)?,
                    &Item::show_all(app, None)?,
                    &line()?,
                    &quit,
                ],
            )?,
            &menu(
                "file",
                "File",
                &[
                    &ui("add", "Add Database…", Some("CmdOrCtrl+N"))?,
                    &line()?,
                    &MenuItem::with_id(app, "data-folder", "Show Data Folder", true, None::<&str>)?,
                    &line()?,
                    &Item::close_window(app, None)?,
                ],
            )?,
            &menu(
                "edit",
                "Edit",
                &[
                    &Item::undo(app, None)?,
                    &Item::redo(app, None)?,
                    &line()?,
                    &Item::cut(app, None)?,
                    &Item::copy(app, None)?,
                    &Item::paste(app, None)?,
                    &Item::select_all(app, None)?,
                    &line()?,
                    &ui("find", "Search History", Some("CmdOrCtrl+F"))?,
                    &ui("palette", "Find Anything…", Some("CmdOrCtrl+K"))?,
                ],
            )?,
            &menu(
                "view",
                "View",
                &[
                    &ui("approvals", "Approvals", Some("CmdOrCtrl+1"))?,
                    &ui("history", "History", Some("CmdOrCtrl+2"))?,
                    &ui("databases", "Databases", Some("CmdOrCtrl+3"))?,
                    &ui("agents", "Agents", Some("CmdOrCtrl+4"))?,
                    &ui("protection", "Protection", Some("CmdOrCtrl+5"))?,
                    &line()?,
                    &ui("sidebar", "Show or Hide Sidebar", Some("Ctrl+Cmd+S"))?,
                    &appearance,
                    &line()?,
                    &ui("zoom-reset", "Actual Size", Some("CmdOrCtrl+0"))?,
                    &ui("zoom-in", "Zoom In", Some("CmdOrCtrl+="))?,
                    &ui("zoom-out", "Zoom Out", Some("CmdOrCtrl+-"))?,
                    &line()?,
                    &Item::fullscreen(app, None)?,
                ],
            )?,
            &menu(
                "agents-menu",
                "Agents",
                &[
                    &pause,
                    &line()?,
                    &ui("agents", "Connect an Agent…", None)?,
                    &ui("protection", "Look for Ways Around DBGuard…", None)?,
                ],
            )?,
            // macOS adds its own entries to these two, such as window tiling
            // and the search field.
            &menu(
                WINDOW_SUBMENU_ID,
                "Window",
                &[
                    &Item::minimize(app, None)?,
                    &Item::maximize(app, None)?,
                    &line()?,
                    &Item::bring_all_to_front(app, None)?,
                ],
            )?,
            &menu(
                HELP_SUBMENU_ID,
                "Help",
                &[
                    &ui("intro", "How DBGuard Works", None)?,
                    &ui("shortcuts", "Keyboard Shortcuts", Some("CmdOrCtrl+/"))?,
                ],
            )?,
        ],
    )
}

pub fn chosen(app: &AppHandle, event: &MenuEvent) {
    match event.id().as_ref() {
        "quit-app" => tray::quit(app),
        "pause-agents" => tray::switch_pause(app),
        "data-folder" => {
            if let Err(e) = crate::commands::show_folder(app.clone(), app.state(), false) {
                eprintln!("data folder: {e}");
            }
        }
        id => {
            if let Some(what) = id.strip_prefix(UI) {
                tray::show(app);
                let _ = app.emit("menu", what);
            }
        }
    }
}
