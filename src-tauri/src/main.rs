//! Starts the app and connects the screens to the engine.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod keychain;
#[cfg(target_os = "macos")]
mod menu;
mod tray;
mod updates;
mod view;
mod who;

use std::{collections::HashSet, fs::File, path::PathBuf, sync::Arc, time::Duration};

use dbguard_connectors::Connectors;
use dbguard_core::{
    Result,
    agent::{data_dir, serve},
    agents::Agents,
    engine::Engine,
    model::Status,
    safety::{Safety, private_folder},
    store::Store,
};
use tauri::{AppHandle, Emitter, Manager, RunEvent, UserAttentionType, WindowEvent};
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_notification::NotificationExt;

/// Given when the computer starts DBGuard by itself.
const HIDDEN: &str = "--hidden";
const HOUR: Duration = Duration::from_secs(60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);

/// DBGuard's own folders.
#[derive(Clone)]
pub struct Places {
    data: PathBuf,
    /// Next to the data and not inside it, so that deleting one of them leaves
    /// the other.
    safety: PathBuf,
}

impl Places {
    fn find() -> Result<Self> {
        let data = data_dir()?;
        let name = data.file_name().unwrap_or_default().to_string_lossy();
        let safety = data.with_file_name(format!("{name} Safety Copies"));
        private_folder(&data)?;
        private_folder(&safety)?;
        Ok(Self { data, safety })
    }

    fn lock(&self) -> PathBuf {
        self.data.join("app.lock")
    }

    fn sample(&self) -> PathBuf {
        self.data.join("sample").join("shop.db")
    }
}

/// Held until the app closes. It keeps a second copy of the app from deleting
/// this one's temporary files or taking over its socket.
fn lock(places: &Places) -> std::io::Result<File> {
    let file = File::create(places.lock())?;
    file.try_lock().map_err(std::io::Error::other)?;
    Ok(file)
}

/// Upkeep that has to go on while the app is open.
fn keep_up(engine: Arc<Engine>, places: Places, held: File) {
    tauri::async_runtime::spawn(async move {
        let mut held = vec![held];
        let mut last_cleaning = None;
        loop {
            // Each of these is tried again in a moment if it fails.
            let _ = engine.repair();
            // Somebody may have deleted the whole folder.
            if !places.lock().exists()
                && let Ok(new) = lock(&places)
            {
                held.push(new);
            }
            let _ = engine.expire_old();
            let due = last_cleaning.is_none_or(|t: std::time::Instant| t.elapsed() > DAY);
            if due && engine.delete_old().is_ok() {
                last_cleaning = Some(std::time::Instant::now());
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

/// Backups that are due, and copies that an earlier try could not delete.
fn keep_backing_up(engine: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        loop {
            if let Err(e) = engine.back_up_due().await {
                eprintln!("backups: {e}");
            }
            tokio::time::sleep(HOUR).await;
            engine.clean_up().await;
        }
    });
}

/// Tells the screens about every step, and the user about what needs them.
fn watch(app: AppHandle, engine: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        let mut updates = engine.updates();
        let mut told = HashSet::new();
        loop {
            use tokio::sync::broadcast::error::RecvError;
            let id = match updates.recv().await {
                Ok(id) => id,
                Err(RecvError::Lagged(_)) => String::new(),
                Err(RecvError::Closed) => return,
            };
            if let Ok(change) = engine.change(&id)
                && change.status == Status::Waiting
                && told.insert(id.clone())
            {
                call_user(&app, &engine, &change.agent, &change.connection_name);
            }
            tray::update(&app);
            let _ = app.emit("changed", id);
        }
    });
}

fn call_user(app: &AppHandle, engine: &Engine, agent: &str, database: &str) {
    let Some(window) = app.get_webview_window("main") else {
        return;
    };
    let _ = window.request_user_attention(Some(UserAttentionType::Critical));
    if !engine.settings().is_ok_and(|s| s.notify) || window.is_focused().unwrap_or(false) {
        return;
    }
    // A change waits only for a few minutes, so a closed window comes back.
    if !window.is_visible().unwrap_or(true) {
        let _ = window.show();
    }
    // It can appear on a locked screen, so it names no data.
    let _ = app
        .notification()
        .builder()
        .title(format!("{agent} wants to change {database}"))
        .body("Nothing is saved until you approve it.")
        .show();
}

/// The window opens again where it was, as in every Mac app. macOS itself keeps
/// the place, and moves it back if that screen is gone.
#[cfg(target_os = "macos")]
fn remember_place(app: &AppHandle) {
    use objc2::{msg_send, runtime::AnyObject};
    use objc2_foundation::NSString;
    let Some(Ok(window)) = app.get_webview_window("main").map(|w| w.ns_window()) else {
        return;
    };
    let name = NSString::from_str("main");
    // SAFETY: a live NSWindow, used on the main thread, where `setup` runs.
    unsafe {
        let window = &*window.cast::<AnyObject>();
        let _: bool = msg_send![window, setFrameUsingName: &*name];
        let _: bool = msg_send![window, setFrameAutosaveName: &*name];
    }
}

/// The program that agents start. It lies next to this one, except in an
/// AppImage: that is unpacked at another place on every start, so agents get a
/// copy that stays where it is.
fn agent_program(data: &std::path::Path) -> std::io::Result<std::path::PathBuf> {
    let name = format!("dbguard-mcp{}", std::env::consts::EXE_SUFFIX);
    let program = std::env::current_exe()?.with_file_name(&name);
    if std::env::var_os("APPIMAGE").is_none() || !program.exists() {
        return Ok(program);
    }
    let folder = data.join("program");
    dbguard_core::safety::private_folder(&folder)?;
    // Renamed into place, because an agent may be running the old one.
    let fresh = folder.join("new");
    std::fs::copy(&program, &fresh)?;
    let lasting = folder.join(&name);
    std::fs::rename(&fresh, &lasting)?;
    Ok(lasting)
}

fn set_up(app: &AppHandle) -> std::result::Result<(), Box<dyn std::error::Error>> {
    let places = Places::find()?;
    let held = lock(&places).map_err(|_| "DBGuard is already running.")?;

    let connectors = Connectors {
        copies: places.data.join("copies"),
        apis: Default::default(),
    };
    connectors.clean_start();
    let safety = Safety::new(places.safety.clone(), true);
    let engine = Arc::new(Engine::new(
        Store::open_with(&places.data.join("dbguard.db"), safety)?,
        Arc::new(connectors),
        Arc::new(keychain::Keychain),
        None, // as the user set it
    )?);
    Connectors::set_largest_copy(engine.settings()?.largest_copy);

    let program = agent_program(&places.data)?;
    app.manage(Agents {
        home: app.path().home_dir()?,
        program,
        backups: places.data.join("backups"),
        private: vec![places.data.clone(), places.safety.clone()],
    });
    app.manage(places.clone());
    app.manage(engine.clone());
    app.manage(updates::Newer::default());
    #[cfg(target_os = "macos")]
    remember_place(app);
    tray::build(app)?;
    watch(app.clone(), engine.clone());
    updates::keep_looking(app.clone(), engine.clone());
    keep_up(engine.clone(), places, held);
    tauri::async_runtime::spawn(async move {
        // Agents wait for this, so that a new copy is not taken for an old one.
        // Being offline right after login is normal, so nobody is told yet.
        match engine.remove_leftovers().await {
            Ok(problems) => problems.iter().for_each(|p| eprintln!("cleanup: {p}")),
            Err(e) => eprintln!("cleanup: {e}"),
        }
        // After it, because backups use the same folder.
        keep_backing_up(engine.clone());
        loop {
            if let Err(e) = serve(engine.clone()).await {
                eprintln!("agents cannot connect: {e}");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });
    if !std::env::args().any(|a| a == HIDDEN) {
        tray::show(app);
    }
    Ok(())
}

/// Shows why the app cannot start, instead of vanishing without a word.
fn give_up(app: &AppHandle, why: &str) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
    app.dialog()
        .message(why)
        .title("DBGuard could not start")
        .kind(MessageDialogKind::Error)
        .show({
            let app = app.clone();
            move |_| app.exit(1)
        });
}

fn main() {
    let builder = tauri::Builder::default();
    // Elsewhere copy and paste work without a menu, and the window has all the
    // rest. macOS itself never starts an app twice.
    #[cfg(target_os = "macos")]
    let builder = builder
        .menu(menu::build)
        .on_menu_event(|app, event| menu::chosen(app, &event));
    // Not every Linux desktop has a tray, so opening DBGuard again shows it.
    #[cfg(not(target_os = "macos"))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _, _| {
        tray::show(app);
    }));
    let app = builder
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN]),
        ))
        .on_window_event(|window, event| {
            // Closing the window keeps DBGuard in the menu bar or tray.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(|app| {
            if let Err(e) = set_up(app.handle()) {
                give_up(app.handle(), &e.to_string());
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::list_providers,
            commands::list_connections,
            commands::add_connection,
            commands::update_connection,
            commands::check_connection,
            commands::remove_connection,
            commands::set_allow_reads,
            commands::set_allow_structure,
            commands::set_rules,
            commands::list_backups,
            commands::back_up,
            commands::restore_backup,
            commands::export_backup,
            commands::remove_backup,
            commands::check_protection,
            commands::stop_preview,
            commands::set_links,
            commands::read_schema,
            commands::read_address,
            commands::try_sample,
            commands::list_changes,
            commands::search_changes,
            commands::get_rows,
            commands::get_change,
            commands::approve,
            commands::reject,
            commands::undo,
            commands::resolve_unknown,
            commands::clear_history,
            commands::overview,
            commands::save_settings,
            commands::set_open_at_login,
            commands::notices,
            commands::clear_notices,
            commands::show_folder,
            commands::set_zoom,
            commands::open_docs,
            updates::check_updates,
            updates::download_update,
            commands::list_agents,
            commands::connect_agent,
            commands::keep_agent_out,
        ])
        .build(tauri::generate_context!())
        .expect("DBGuard could not start");
    app.run(|app, event| match event {
        // The last step of saving is short. Quitting in the middle of it would
        // leave a result that nobody knows.
        RunEvent::ExitRequested { api, .. } => {
            let engine = app.try_state::<Arc<Engine>>();
            if engine.is_some_and(|e| e.is_writing()) {
                api.prevent_exit();
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    while app.state::<Arc<Engine>>().is_writing() {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    app.exit(0);
                });
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => tray::show(app),
        _ => {}
    });
}
