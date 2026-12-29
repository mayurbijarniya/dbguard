//! Everything the screens can ask for. No safety decision is made here, except
//! for asking who is at the computer.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use dbguard_connectors::sample;
use dbguard_core::{
    Error, Result,
    address::{self, Address},
    agents::{Agent, Agents},
    connector::Login,
    engine::Engine,
    model::{Backup, Change, CheckUp, Connection, DatabaseKind, Settings, Table, Target, UserLink},
    project::Report,
    providers::{self, Provider},
    rules::{Environment, Rules},
    store::{Found, Search, Sizes},
};
use serde::Serialize;
use tauri::{AppHandle, State};
use tauri_plugin_autostart::ManagerExt;
#[cfg(not(target_os = "linux"))]
use tauri_plugin_opener::OpenerExt;

use crate::{
    Places,
    updates::{self, Newer},
    view::{ChangeView, ConnectionView, Page, Rows, rows, view},
    who,
};

/// For the first screen, its counts and the command palette.
const NEWEST: usize = 200;

pub type Reply<T> = std::result::Result<T, String>;
type App<'a> = State<'a, Arc<Engine>>;

fn reply<T>(result: Result<T>) -> Reply<T> {
    result.map_err(|e| e.to_string())
}

// ---- Databases ----

#[derive(Serialize)]
pub struct Unsupported {
    name: &'static str,
    why: &'static str,
}

#[tauri::command]
pub fn list_providers() -> (&'static [Provider], Vec<Unsupported>) {
    let others = providers::UNSUPPORTED
        .iter()
        .map(|(name, why)| Unsupported { name, why });
    (providers::PROVIDERS, others.collect())
}

#[tauri::command]
pub fn list_connections(engine: App) -> Reply<Vec<ConnectionView>> {
    let list = reply(engine.connections())?;
    Ok(list.into_iter().map(ConnectionView::from).collect())
}

/// Asks who is there, if the user wants that for this database or for all.
async fn confirm(engine: &Engine, id: Option<&str>, what: String) -> Result<()> {
    let here = match id {
        // A database that is gone has no rules any more.
        Some(id) => engine
            .connections()?
            .iter()
            .any(|c| c.id == id && c.rules.ask_who),
        None => engine.connections()?.iter().any(|c| c.rules.ask_who),
    };
    if who::must_ask(engine.settings()?.ask_who || here, who::available())? {
        who::ask(what).await?;
    }
    Ok(())
}

fn name_of(engine: &Engine, id: &str) -> String {
    let found = engine.connections().unwrap_or_default();
    let found = found.into_iter().find(|c| c.id == id);
    found.map_or_else(|| "a database".into(), |c| c.name)
}

#[tauri::command]
pub async fn add_connection(
    engine: App<'_>,
    name: String,
    kind: DatabaseKind,
    target: Target,
    login: Login,
) -> Reply<ConnectionView> {
    let connection = Connection {
        id: String::new(),
        name,
        kind,
        target,
        allow_reads: false,
        allow_structure: false,
        environment: None,
        rules: Default::default(),
    };
    let added = engine.add_connection(connection, login).await;
    reply(added.map(ConnectionView::from))
}

#[tauri::command]
pub async fn update_connection(
    engine: App<'_>,
    id: String,
    name: String,
    target: Target,
    login: Login,
) -> Reply<ConnectionView> {
    let list = reply(engine.connections())?;
    // The rules would then protect some other database than before.
    if list.iter().any(|c| c.id == id && c.target != target) {
        let what = format!("change the address of {}", name_of(&engine, &id));
        reply(confirm(&engine, Some(&id), what).await)?;
    }
    let updated = engine.update_connection(&id, &name, target, login).await;
    reply(updated.map(ConnectionView::from))
}

#[tauri::command]
pub async fn check_connection(engine: App<'_>, id: String) -> Reply<CheckUp> {
    reply(engine.check_connection(&id).await)
}

#[tauri::command]
pub async fn remove_connection(
    engine: App<'_>,
    places: State<'_, Places>,
    id: String,
) -> Reply<()> {
    let what = format!("remove {}", name_of(&engine, &id));
    reply(confirm(&engine, Some(&id), what).await)?;
    let sample_file = places.sample();
    let is_sample = engine.connections().is_ok_and(|list| {
        list.iter()
            .any(|c| c.id == id && Path::new(&c.target.path) == sample_file)
    });
    reply(engine.remove_connection(&id).await)?;
    if is_sample {
        reply(sample::remove(&sample_file))?;
    }
    Ok(())
}

#[tauri::command]
pub async fn set_allow_reads(engine: App<'_>, id: String, allow: bool) -> Reply<()> {
    if allow {
        let what = format!("let agents read {}", name_of(&engine, &id));
        reply(confirm(&engine, Some(&id), what).await)?;
    }
    reply(engine.set_allow_reads(&id, allow))
}

#[tauri::command]
pub async fn set_allow_structure(engine: App<'_>, id: String, allow: bool) -> Reply<()> {
    if allow {
        let what = format!(
            "let agents propose migrations for {}",
            name_of(&engine, &id)
        );
        reply(confirm(&engine, Some(&id), what).await)?;
    }
    reply(engine.set_allow_structure(&id, allow))
}

#[tauri::command]
pub async fn set_rules(
    engine: App<'_>,
    id: String,
    environment: Option<Environment>,
    rules: Rules,
) -> Reply<()> {
    let list = reply(engine.connections())?;
    let Some(old) = list.into_iter().find(|c| c.id == id) else {
        return Err("This database was removed.".into());
    };
    let rules = rules.clean();
    let was_production = old.environment() == Environment::Production;
    let new = Connection {
        environment,
        ..old.clone()
    };
    let is_production = new.environment() == Environment::Production;
    if rules.loosen(&old.rules) || (was_production && !is_production) {
        let what = format!("loosen the protection of {}", old.name);
        reply(confirm(&engine, Some(&id), what).await)?;
    }
    if rules.ask_who && !old.rules.ask_who && !who::available() {
        reply(who::must_ask(true, false))?;
    }
    reply(engine.set_rules(&id, environment, rules))
}

// ---- Backups ----

#[tauri::command]
pub fn list_backups(engine: App) -> Reply<Vec<Backup>> {
    reply(engine.backups())
}

#[tauri::command]
pub async fn back_up(engine: App<'_>, id: String) -> Reply<Backup> {
    reply(engine.back_up(&id, None).await)
}

/// The database that a backup belongs to, for its rules.
fn owner(engine: &Engine, id: &str) -> Result<Backup> {
    let found = engine.backups()?.into_iter().find(|b| b.id == id);
    found.ok_or_else(|| Error::NotFound("This backup does not exist any more.".into()))
}

#[tauri::command]
pub async fn restore_backup(engine: App<'_>, id: String) -> Reply<String> {
    let backup = reply(owner(&engine, &id))?;
    let what = format!("restore a backup of {}", backup.connection_name);
    reply(confirm(&engine, Some(&backup.connection_id), what).await)?;
    reply(engine.restore_backup(&id).await)
}

#[tauri::command]
pub async fn export_backup(
    engine: App<'_>,
    id: String,
    to: PathBuf,
    passphrase: Option<String>,
) -> Reply<()> {
    let backup = reply(owner(&engine, &id))?;
    let how = match passphrase {
        Some(_) => "with your own passphrase",
        None => "without encryption",
    };
    let what = format!("save all data of {} {how}", backup.connection_name);
    reply(confirm(&engine, Some(&backup.connection_id), what).await)?;
    reply(engine.export_backup(&id, to, passphrase).await)
}

#[tauri::command]
pub async fn remove_backup(engine: App<'_>, id: String) -> Reply<()> {
    let backup = reply(owner(&engine, &id))?;
    let what = format!("delete a backup of {}", backup.connection_name);
    reply(confirm(&engine, Some(&backup.connection_id), what).await)?;
    reply(engine.remove_backup(&id).await)
}

// ---- Protection ----

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Protection {
    projects: Vec<Report>,
    /// Servers in agents' own settings that open a database without DBGuard.
    servers: Vec<(&'static str, String)>,
}

#[tauri::command]
pub async fn check_protection(engine: App<'_>, agents: State<'_, Agents>) -> Reply<Protection> {
    let servers = agents.other_servers();
    let engine = engine.inner().clone();
    let projects = tauri::async_runtime::spawn_blocking(move || engine.check_projects())
        .await
        .map_err(|e| e.to_string())?;
    Ok(Protection {
        projects: reply(projects)?,
        servers,
    })
}

#[tauri::command]
pub fn set_links(engine: App, id: String, links: Vec<UserLink>) -> Reply<()> {
    reply(engine.set_links(&id, links))
}

#[tauri::command]
pub async fn read_schema(engine: App<'_>, id: String) -> Reply<Vec<Table>> {
    reply(engine.schema(&id).await)
}

/// Reads a pasted connection string.
#[tauri::command]
pub fn read_address(text: String) -> Reply<Address> {
    reply(address::parse(&text))
}

/// Adds a made-up shop and sends a first change to it, as an agent would.
#[tauri::command]
pub async fn try_sample(engine: App<'_>, places: State<'_, Places>) -> Reply<()> {
    let path = places.sample();
    let known = reply(engine.connections())?
        .into_iter()
        .find(|c| Path::new(&c.target.path) == path);
    reply(sample::create(&path))?;
    let connection = match known {
        Some(connection) => connection,
        None => {
            let connection = Connection {
                id: String::new(),
                name: "Sample shop".into(),
                kind: DatabaseKind::Sqlite,
                target: Target {
                    path: path.to_string_lossy().into_owned(),
                    ..Target::default()
                },
                allow_reads: true,
                allow_structure: true,
                environment: None,
                rules: Default::default(),
            };
            reply(engine.add_connection(connection, Login::default()).await)?
        }
    };
    let engine = engine.inner().clone();
    // The screen shows the change as it appears, like a real one.
    tauri::async_runtime::spawn(async move {
        let agent = "DBGuard's example";
        let sent = engine.propose(&connection.id, sample::CHANGE, agent, sample::REASON);
        if let Err(e) = sent.await {
            eprintln!("sample: {e}");
        }
    });
    Ok(())
}

// ---- Changes ----

#[tauri::command]
pub fn list_changes(engine: App) -> Reply<Vec<Change>> {
    reply(engine.changes(NEWEST))
}

/// Looks through the whole history, and not only what the screens hold.
#[tauri::command]
pub fn search_changes(engine: App, wanted: Search) -> Reply<Found> {
    reply(engine.search(&wanted))
}

/// One page of a preview's rows.
#[tauri::command]
pub fn get_rows(engine: App, id: String, page: Page) -> Reply<Rows> {
    let change = reply(engine.change(&id))?;
    rows(change, &page).ok_or_else(|| "This change has no such table.".into())
}

#[tauri::command]
pub fn get_change(engine: App, id: String) -> Reply<ChangeView> {
    reply(engine.change(&id).map(|c| view(&engine, c)))
}

/// Only the person at the computer can say yes, if they asked for this check.
async fn confirm_change(engine: &Engine, id: &str, what: &str) -> Result<()> {
    let change = engine.change(id)?;
    let what = format!("{what} {}", change.connection_name);
    confirm(engine, Some(&change.connection_id), what).await
}

#[tauri::command]
pub fn stop_preview(engine: App, id: String) -> Reply<()> {
    reply(engine.stop_preview(&id))
}

#[tauri::command]
pub async fn approve(engine: App<'_>, id: String, back_up: bool) -> Reply<ChangeView> {
    reply(confirm_change(&engine, &id, "save this change to").await)?;
    reply(engine.approve(&id, back_up).await.map(|c| view(&engine, c)))
}

#[tauri::command]
pub fn reject(engine: App, id: String) -> Reply<ChangeView> {
    reply(engine.reject(&id).map(|c| view(&engine, c)))
}

#[tauri::command]
pub async fn undo(engine: App<'_>, id: String) -> Reply<ChangeView> {
    reply(confirm_change(&engine, &id, "undo this change in").await)?;
    reply(engine.undo(&id).await.map(|c| view(&engine, c)))
}

#[tauri::command]
pub async fn resolve_unknown(engine: App<'_>, id: String) -> Reply<ChangeView> {
    reply(engine.resolve_unknown(&id).await.map(|c| view(&engine, c)))
}

#[tauri::command]
pub async fn clear_history(engine: App<'_>) -> Reply<usize> {
    reply(confirm(&engine, None, "delete all history and undo data".into()).await)?;
    reply(engine.clear_history())
}

// ---- Settings ----

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    settings: Settings,
    /// Whether this computer can ask for Touch ID or a password.
    can_ask_who: bool,
    open_at_login: bool,
    data_folder: PathBuf,
    safety_folder: PathBuf,
    /// Bytes on this disk.
    sizes: Sizes,
    version: &'static str,
    /// A newer version that was found.
    newer: Option<String>,
    /// The file of an AppImage. No installer replaces it.
    app_image: Option<PathBuf>,
}

#[tauri::command]
pub fn overview(
    app: AppHandle,
    engine: App,
    places: State<Places>,
    newer: State<Newer>,
) -> Reply<Overview> {
    Ok(Overview {
        settings: reply(engine.settings())?,
        can_ask_who: who::available(),
        open_at_login: app.autolaunch().is_enabled().unwrap_or(false),
        data_folder: places.data.clone(),
        safety_folder: places.safety.clone(),
        sizes: engine.sizes(),
        version: env!("CARGO_PKG_VERSION"),
        newer: newer.get(),
        app_image: updates::app_image(),
    })
}

#[tauri::command]
pub async fn save_settings(engine: App<'_>, settings: Settings) -> Reply<()> {
    let old = reply(engine.settings())?;
    if settings.ask_who != old.ask_who {
        // Turning it off must be at least as hard as getting past it.
        let what = match settings.ask_who {
            true => "ask who you are before each change",
            false => "stop asking who you are before each change",
        };
        reply(who::must_ask(true, who::available()))?;
        reply(who::ask(what.into()).await)?;
    } else if settings.keep_days.unwrap_or(u32::MAX) < old.keep_days.unwrap_or(u32::MAX) {
        let what = "delete older history and undo data".into();
        reply(confirm(&engine, None, what).await)?;
    } else if settings.keep_backups < old.keep_backups {
        let what = "keep fewer backups".into();
        reply(confirm(&engine, None, what).await)?;
    }
    reply(engine.save_settings(&settings))?;
    dbguard_connectors::Connectors::set_largest_copy(reply(engine.settings())?.largest_copy);
    Ok(())
}

#[tauri::command]
pub fn set_open_at_login(app: AppHandle, on: bool) -> Reply<()> {
    let start = app.autolaunch();
    match on {
        true => start.enable(),
        false => start.disable(),
    }
    .map_err(|e| format!("The system did not accept this: {e}"))
}

#[tauri::command]
pub fn notices(engine: App) -> Vec<String> {
    engine.notices()
}

#[tauri::command]
pub fn clear_notices(engine: App) {
    engine.clear_notices();
}

/// The size of everything in the window.
#[tauri::command]
pub fn set_zoom(window: tauri::WebviewWindow, scale: f64) -> Reply<()> {
    window
        .set_zoom(scale.clamp(0.5, 2.0))
        .map_err(|e| e.to_string())
}

/// Opens a folder or a page in the program that the system uses for it.
pub fn open_outside(app: &AppHandle, what: &str) -> Reply<()> {
    #[cfg(target_os = "linux")]
    {
        let _ = app;
        let mut open = std::process::Command::new("xdg-open");
        dbguard_core::outside::clean(open.arg(what));
        let mut open = open.spawn().map_err(|e| e.to_string())?;
        std::thread::spawn(move || open.wait());
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let opened = match what.starts_with("https://") {
            true => app.opener().open_url(what, None::<&str>),
            false => app.opener().open_path(what, None::<&str>),
        };
        opened.map_err(|e| e.to_string())
    }
}

/// Opens one of the two known folders, and nothing else.
#[tauri::command]
pub fn show_folder(app: AppHandle, places: State<Places>, safety: bool) -> Reply<()> {
    let folder = if safety { &places.safety } else { &places.data };
    open_outside(&app, &folder.to_string_lossy())
}

/// Opens a service's documentation. The address comes from DBGuard's own list.
#[tauri::command]
pub fn open_docs(app: AppHandle, id: String) -> Reply<()> {
    let found = providers::PROVIDERS.iter().find(|p| p.id == id);
    let Some(provider) = found.filter(|p| !p.docs.is_empty()) else {
        return Err("There is no page for this.".into());
    };
    open_outside(&app, provider.docs)
}

// ---- Agents ----

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentsView {
    agents: Vec<Agent>,
    program: PathBuf,
    /// Why nothing can be connected right now.
    problem: Option<&'static str>,
}

#[tauri::command]
pub fn list_agents(agents: State<Agents>) -> AgentsView {
    let program = agents.program.clone();
    // macOS runs an app that was never moved from a hidden, temporary place.
    let temporary = program.to_string_lossy().contains("/AppTranslocation/");
    AgentsView {
        agents: agents.list(),
        problem: if temporary {
            Some("Move DBGuard to your Applications folder first, then open it again.")
        } else if !program.exists() {
            Some("The program for agents is missing. Install DBGuard again.")
        } else {
            None
        },
        program,
    }
}

#[tauri::command]
pub fn connect_agent(agents: State<Agents>, id: String, on: bool) -> Reply<()> {
    reply(match on {
        true => agents.connect(&id),
        false => agents.disconnect(&id),
    })
}

#[tauri::command]
pub fn keep_agent_out(agents: State<Agents>, on: bool) -> Reply<()> {
    reply(agents.keep_out(on))
}
