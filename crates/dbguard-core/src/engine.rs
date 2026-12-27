//! Moves each change through check, preview, approval, apply and undo.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use tokio::sync::{Mutex, Notify, broadcast};
use uuid::Uuid;

use crate::{
    Error, Result,
    check::{Checked, Dialect, Kind},
    connector::{ApprovedChange, Connector, ConnectorFactory, Login, RealState, Secrets},
    migration,
    model::{
        Backup, Change, ChangeSet, CheckUp, Connection, DatabaseKind, Rows, Service, Settings,
        Status, Table, Target, UserLink, Value,
    },
    portable,
    project::{self, Report},
    rules::{Environment, Rules},
    store::{Found, Reads, Search, Sizes, Store},
    vault::Vault,
};

/// A copy that takes longer than this is given up, so that others can go on.
pub const PREVIEW_TIME: Duration = Duration::from_secs(2 * 60 * 60);
const START_TIME: Duration = Duration::from_secs(20);
const CLEANUP_TIME: Duration = Duration::from_secs(2 * 60);
pub const READ_LIMIT: usize = 100;
/// More open changes than this means that an agent is stuck in a loop.
const MAX_OPEN: usize = 20;
const HOUR: i64 = 60 * 60 * 1000;
const DAY: i64 = 24 * HOUR;
/// A backup that failed is not tried again at once.
const BACKUP_PAUSE: i64 = 6 * HOUR;
/// Counting a large table is not worth a long wait.
const COUNT_TIME: Duration = Duration::from_secs(5);

pub enum Proposal {
    Change(Box<Change>),
    Rows(Rows),
}

pub struct Engine {
    store: Arc<Store>,
    factory: Arc<dyn ConnectorFactory>,
    secrets: Arc<dyn Secrets>,
    /// Only for tests. Otherwise the user's own setting counts.
    approval_time: Option<Duration>,
    preview_time: Duration,
    /// One preview at a time keeps disk and memory use low.
    previews: Mutex<()>,
    /// One write at a time.
    writes: Mutex<()>,
    /// One backup at a time.
    backups: Mutex<()>,
    /// Previews that are running, so that the user can stop them.
    running: std::sync::Mutex<HashMap<String, Arc<Notify>>>,
    /// How many rows agents read from each database, and when.
    reads: std::sync::Mutex<Reads>,
    /// When a backup that was due did not work.
    failed_backups: std::sync::Mutex<HashMap<String, i64>>,
    /// Problems that the user already knows.
    told: std::sync::Mutex<HashSet<String>>,
    updates: broadcast::Sender<String>,
}

/// Where the keychain keeps the API key of an online service.
fn token_id(connection: &str) -> String {
    format!("{connection}:token")
}

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as i64)
}

impl Engine {
    pub fn new(
        store: Store,
        factory: Arc<dyn ConnectorFactory>,
        secrets: Arc<dyn Secrets>,
        approval_time: Option<Duration>,
    ) -> Result<Self> {
        store.unlock(Vault::open(&*secrets)?)?;
        store.recover(now())?;
        store.open_backups()?;
        let reads = store.reads();
        Ok(Self {
            store: Arc::new(store),
            factory,
            secrets,
            approval_time,
            preview_time: PREVIEW_TIME,
            previews: Mutex::new(()),
            writes: Mutex::new(()),
            backups: Mutex::new(()),
            running: Default::default(),
            reads: std::sync::Mutex::new(reads),
            failed_backups: Default::default(),
            told: Default::default(),
            updates: broadcast::channel(64).0,
        })
    }

    /// Another limit than [`PREVIEW_TIME`], for tests.
    pub fn with_preview_time(mut self, limit: Duration) -> Self {
        self.preview_time = limit;
        self
    }

    /// Sends the id of each change whose status moves.
    pub fn updates(&self) -> broadcast::Receiver<String> {
        self.updates.subscribe()
    }

    fn notify(&self, id: &str) {
        let _ = self.updates.send(id.to_owned()); // fine if nobody is listening
    }

    fn open(&self, connection: &Connection) -> Result<Box<dyn Connector>> {
        // SQLite files have no password, so the keychain is not asked.
        let login = match connection.kind {
            DatabaseKind::Sqlite => Login::default(),
            _ => Login {
                password: self.secrets.get(&connection.id)?,
                token: match connection.target.service {
                    Service::Neon | Service::Planetscale => {
                        self.secrets.get(&token_id(&connection.id))?
                    }
                    Service::None | Service::Supabase => None,
                },
            },
        };
        self.factory.open(connection, login)
    }

    // ---- Connections ----

    pub fn connections(&self) -> Result<Vec<Connection>> {
        self.store.connections()
    }

    pub async fn test_connection(&self, connection: &Connection, login: Login) -> Result<String> {
        self.factory.open(connection, login)?.test().await
    }

    pub async fn add_connection(
        &self,
        mut connection: Connection,
        login: Login,
    ) -> Result<Connection> {
        connection.name = connection.name.trim().to_owned();
        if connection.name.is_empty() {
            return Err(Error::Blocked("Give the database a name.".into()));
        }
        if self.store.connection(&connection.name).is_ok() {
            return Err(Error::Blocked(format!(
                "There is already a database called {}.",
                connection.name
            )));
        }
        connection.id = Uuid::new_v4().to_string();
        let given = |text: Option<String>| text.filter(|t| !t.is_empty());
        let login = Login {
            password: given(login.password),
            token: given(login.token),
        };
        self.test_connection(&connection, login.clone()).await?;
        let saved = (|| {
            if let Some(password) = &login.password {
                self.secrets.set(&connection.id, password)?;
            }
            if let Some(token) = &login.token {
                self.secrets.set(&token_id(&connection.id), token)?;
            }
            self.store.save_connection(&connection)
        })();
        if let Err(e) = saved {
            let _ = self.secrets.remove(&connection.id);
            let _ = self.secrets.remove(&token_id(&connection.id));
            return Err(e);
        }
        Ok(connection)
    }

    /// Changes how a saved database is reached. A login that is left out stays
    /// as it was. Nothing is saved unless the new details work.
    pub async fn update_connection(
        &self,
        id: &str,
        name: &str,
        target: Target,
        login: Login,
    ) -> Result<Connection> {
        let old = self.store.connection(id)?;
        let name = name.trim().to_owned();
        if name.is_empty() {
            return Err(Error::Blocked("Give the database a name.".into()));
        }
        if self.store.connection(&name).is_ok_and(|c| c.id != old.id) {
            return Err(Error::Blocked(format!(
                "There is already a database called {name}."
            )));
        }
        let new = Connection {
            name,
            target,
            ..old.clone()
        };
        let given = |text: Option<String>| text.filter(|t| !t.is_empty());
        let (password, token) = (given(login.password), given(login.token));
        let used = Login {
            password: match &password {
                Some(password) => Some(password.clone()),
                None => self.secrets.get(id)?,
            },
            token: match &token {
                Some(token) => Some(token.clone()),
                None => self.secrets.get(&token_id(id))?,
            },
        };
        self.test_connection(&new, used).await?;
        let _no_write_is_running = self.writes.lock().await;
        if let Some(password) = &password {
            self.secrets.set(id, password)?;
        }
        if let Some(token) = &token {
            self.secrets.set(&token_id(id), token)?;
        }
        self.store.save_connection(&new)?;
        if new.target != old.target {
            self.cancel_waiting(
                id,
                "The database's address was edited, so this needs a new preview.",
            )?;
        }
        Ok(new)
    }

    fn cancel_waiting(&self, id: &str, why: &str) -> Result<()> {
        if self.store.cancel_waiting(id, why, now())? > 0 {
            self.notify("");
        }
        Ok(())
    }

    pub async fn connection_works(&self, id_or_name: &str) -> Result<String> {
        self.open(&self.store.connection(id_or_name)?)?.test().await
    }

    /// Connects with the saved login and checks that previews can be made.
    pub async fn check_connection(&self, id: &str) -> Result<CheckUp> {
        let connector = self.open(&self.store.connection(id)?)?;
        Ok(CheckUp {
            version: connector.test().await?,
            problems: connector.problems().await?,
        })
    }

    pub fn set_allow_reads(&self, id: &str, allow: bool) -> Result<()> {
        let mut connection = self.store.connection(id)?;
        connection.allow_reads = allow;
        self.store.save_connection(&connection)
    }

    pub fn set_allow_structure(&self, id: &str, allow: bool) -> Result<()> {
        let mut connection = self.store.connection(id)?;
        if allow && connection.kind == DatabaseKind::Mongodb {
            return Err(Error::Blocked(
                "MongoDB collections have no fixed structure to change.".into(),
            ));
        }
        connection.allow_structure = allow;
        self.store.save_connection(&connection)?;
        if !allow {
            self.cancel_structure_changes(id)?;
        }
        Ok(())
    }

    /// What the database is for, and what agents may do with it.
    pub fn set_rules(
        &self,
        id: &str,
        environment: Option<Environment>,
        rules: Rules,
    ) -> Result<()> {
        let mut connection = self.store.connection(id)?;
        connection.environment = environment;
        connection.rules = rules.clean();
        self.store.save_connection(&connection)?;
        self.notify("");
        Ok(())
    }

    /// Whether a change uses columns whose values agents must not learn.
    pub fn names_private(&self, change: &Change) -> bool {
        match self.store.connection(&change.connection_id) {
            Ok(connection) => connection.rules.names_hidden(&change.statement),
            Err(_) => Rules::default().names_hidden(&change.statement),
        }
    }

    fn cancel_structure_changes(&self, id: &str) -> Result<()> {
        for change in self.store.changes(MAX_OPEN * 2)? {
            if change.connection_id == id
                && change.status == Status::Waiting
                && self
                    .store
                    .change(&change.id)?
                    .preview
                    .is_some_and(|p| p.migration.is_some())
            {
                self.store.transition(
                    &change.id,
                    Status::Waiting,
                    Status::Rejected,
                    "Changes to the structure were turned off.",
                    Some(now()),
                )?;
                self.notify(&change.id);
            }
        }
        Ok(())
    }

    /// MongoDB only: which fields point to other collections.
    pub fn set_links(&self, id: &str, links: Vec<UserLink>) -> Result<()> {
        let mut connection = self.store.connection(id)?;
        if connection.kind != DatabaseKind::Mongodb {
            return Err(Error::Blocked(
                "This database already knows its own links.".into(),
            ));
        }
        connection.target.links = links;
        self.store.save_connection(&connection)
    }

    pub async fn remove_connection(&self, id: &str) -> Result<()> {
        let _no_write_is_running = self.writes.lock().await;
        self.cancel_waiting(id, "The database was removed from DBGuard.")?;
        self.secrets.remove(id)?;
        self.secrets.remove(&token_id(id))?;
        self.store.remove_connection(id)
    }

    pub fn has_password(&self, id: &str) -> Result<bool> {
        Ok(self.secrets.get(id)?.is_some())
    }

    /// The schema, for agents. They get nothing while they are paused.
    pub async fn schema_for_agent(&self, connection: &str) -> Result<Vec<Table>> {
        if self.store.settings()?.paused {
            return Err(Error::Blocked("The user paused agents in DBGuard.".into()));
        }
        let rules = self.store.connection(connection)?.rules;
        let mut tables = self.schema(connection).await?;
        tables.retain(|t| rules.open_table(&t.name).is_ok());
        Ok(tables)
    }

    pub async fn schema(&self, connection: &str) -> Result<Vec<Table>> {
        self.open(&self.store.connection(connection)?)?
            .read_schema()
            .await
    }

    /// Removes copies left by a crash. A database that cannot be reached now
    /// is reported, and tried again at the next start. All are asked at once,
    /// because agents have to wait for this.
    pub async fn remove_leftovers(&self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        let mut work = tokio::task::JoinSet::new();
        for connection in self.store.connections()? {
            match self.open(&connection) {
                Ok(connector) => {
                    work.spawn(async move {
                        let limit = tokio::time::timeout(START_TIME, connector.remove_leftovers());
                        let result = limit
                            .await
                            .unwrap_or_else(|_| Err(Error::Database("It did not answer.".into())));
                        result.err().map(|e| format!("{}: {e}", connection.name))
                    });
                }
                Err(e) => problems.push(format!("{}: {e}", connection.name)),
            }
        }
        problems.extend(work.join_all().await.into_iter().flatten());
        Ok(problems)
    }

    /// Removes what a stopped preview left. A backup uses the same folder, so it
    /// has to be finished first. [`Engine::clean_up`] removes the rest later.
    async fn remove_stopped(&self, connector: &dyn Connector) {
        let _ = tokio::time::timeout(CLEANUP_TIME, async {
            let _no_backup_is_running = self.backups.lock().await;
            connector.remove_leftovers().await
        })
        .await;
    }

    /// Tries again to remove copies, and tells the user about those that may
    /// have stayed, because they hold real data and can cost money. It waits
    /// until nothing is running that still needs its copy.
    pub async fn clean_up(&self) {
        let _no_write_is_running = self.writes.lock().await;
        let _no_backup_is_running = self.backups.lock().await;
        let _no_preview_is_running = self.previews.lock().await;
        let problems = self
            .remove_leftovers()
            .await
            .unwrap_or_else(|e| vec![e.to_string()]);
        let mut told = self.told.lock().unwrap_or_else(|p| p.into_inner());
        for problem in problems {
            // Once is enough for a database that is only away for a while.
            if told.insert(problem.clone()) {
                self.store.tell(format!(
                    "DBGuard could not check for leftover copies, and keeps trying. {problem}"
                ));
                self.notify("");
            }
        }
    }

    // ---- Changes ----

    pub fn search(&self, wanted: &Search) -> Result<Found> {
        self.expire_old()?;
        self.store.search(wanted)
    }

    pub fn sizes(&self) -> Sizes {
        self.store.sizes()
    }

    pub fn changes(&self, limit: usize) -> Result<Vec<Change>> {
        self.expire_old()?;
        self.store.changes(limit)
    }

    pub fn change(&self, id: &str) -> Result<Change> {
        self.expire_old()?;
        self.store.change(id)
    }

    pub fn expire_old(&self) -> Result<()> {
        if self.store.expire(now())? > 0 {
            self.notify("");
        }
        Ok(())
    }

    pub fn clear_history(&self) -> Result<usize> {
        let removed = self.store.clear_history(None)?;
        self.notify("");
        Ok(removed)
    }

    /// True while the real database is being written to.
    pub fn is_writing(&self) -> bool {
        self.writes.try_lock().is_err()
    }

    // ---- Settings and upkeep ----

    pub fn settings(&self) -> Result<Settings> {
        self.store.settings()
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        self.store.save_settings(&settings.clone().clean())?;
        self.delete_old()?;
        self.notify("");
        Ok(())
    }

    /// Deletes history that is older than the user wants to keep.
    pub fn delete_old(&self) -> Result<usize> {
        match self.store.settings()?.keep_days {
            Some(days) => self
                .store
                .clear_history(Some(now() - i64::from(days) * DAY)),
            None => Ok(0),
        }
    }

    /// Puts back DBGuard's own file if another program deleted it.
    pub fn repair(&self) -> Result<()> {
        if self.store.repair()? {
            self.notify("");
        }
        Ok(())
    }

    /// Things that the user should know about.
    pub fn notices(&self) -> Vec<String> {
        self.store.notices()
    }

    pub fn clear_notices(&self) {
        self.store.clear_notices();
    }

    pub fn safety_folder(&self) -> std::path::PathBuf {
        self.store.safety_folder().to_owned()
    }

    /// Whether the change's database is still known, which undo needs.
    pub fn can_undo(&self, change: &Change) -> bool {
        change.status == Status::Applied
            && change.applied.as_ref().is_some_and(|applied| {
                let migration = applied.migration.as_ref();
                migration.is_none_or(|m| m.reverse.is_some())
            })
            && self.store.connection(&change.connection_id).is_ok()
    }

    /// What an agent calls. It can end in waiting or blocked, never in applied.
    pub async fn propose(
        &self,
        connection: &str,
        statement: &str,
        agent: &str,
        reason: &str,
    ) -> Result<Proposal> {
        let id = Uuid::new_v4().to_string();
        self.propose_as(id, connection, statement, agent, reason)
            .await
    }

    /// The migration files of a project that the database does not have yet, as
    /// text for [`Engine::propose`].
    pub async fn pending_migrations(&self, connection: &str, folder: &Path) -> Result<String> {
        if self.store.settings()?.paused {
            return Err(Error::Blocked(
                "The user paused agents in DBGuard. Nothing was changed.".into(),
            ));
        }
        let connection = self.store.connection(connection)?;
        let bundle = migration::read_folder(folder)?;
        if bundle.migrations.is_empty() {
            return Err(Error::Blocked(
                "There are no migration files in that folder.".into(),
            ));
        }
        let mut pending = self.open(&connection)?.pending(bundle).await?;
        if pending.migrations.is_empty() {
            return Err(Error::Blocked(format!(
                "{} already has all of these migrations. There is nothing to do.",
                connection.name
            )));
        }
        if let Some(branch) = project::branch(folder)
            && connection.environment() == Environment::Production
            && !connection.rules.is_home_of(&branch)
        {
            pending.warnings.push(format!(
                "These files come from the branch {branch}, and {} is a production database.",
                connection.name
            ));
        }
        pending.to_text()
    }

    /// Reads rows for an agent, within what the user allows.
    async fn read(
        &self,
        connection: &Connection,
        connector: &dyn Connector,
        query: &Checked,
    ) -> Result<Rows> {
        if !connection.allow_reads {
            return Err(Error::Blocked(format!(
                "Reading rows is turned off for {}. The user can turn it on in DBGuard.",
                connection.name
            )));
        }
        connection.rules.allow(query)?;
        let most = connection.rules.rows_per_hour;
        // The rows are counted before they are read, so that several questions
        // at once cannot get past the limit together.
        let (time, mut wanted) = (now(), READ_LIMIT as u64);
        self.count_reads(&connection.id, |reads| {
            reads.retain(|(at, _)| *at > time - HOUR);
            let used: u64 = reads.iter().map(|(_, rows)| rows).sum();
            wanted = wanted.min(most.saturating_sub(used));
            reads.push((time, wanted));
        });
        if wanted == 0 {
            return Err(Error::Blocked(format!(
                "Agents have read {most} rows of {} in the last hour, which is the limit that the \
                 user set.",
                connection.name
            )));
        }
        let result = connector.read_rows(query, wanted as usize).await;
        let got = result.as_ref().map_or(0, |r| r.rows.len().max(1) as u64);
        self.count_reads(&connection.id, |reads| {
            if let Some(read) = reads.iter_mut().find(|r| **r == (time, wanted)) {
                read.1 = got;
            }
        });
        let mut rows = result?;
        connection.rules.hide(&mut rows);
        Ok(rows)
    }

    fn count_reads(&self, id: &str, change: impl FnOnce(&mut Vec<(i64, u64)>)) {
        let mut reads = self.reads.lock().unwrap_or_else(|p| p.into_inner());
        change(reads.entry(id.to_owned()).or_default());
        // Kept on the disk, so that a restart does not start the hour again.
        if let Err(e) = self.store.save_reads(&reads) {
            self.store.tell_once(e.to_string());
        }
    }

    /// How large the changed tables are, to show how much of them is touched.
    async fn count_tables(
        connector: &dyn Connector,
        dialect: Option<Dialect>,
        effect: &mut ChangeSet,
    ) {
        let Some(dialect) = dialect else {
            return;
        };
        let (open, close) = match dialect {
            Dialect::Mysql => ('`', '`'),
            Dialect::Mssql => ('[', ']'),
            Dialect::Postgres | Dialect::Sqlite => ('"', '"'),
        };
        for table in &effect.tables {
            if table.table.contains([open, close]) {
                continue;
            }
            let parts: Vec<_> = table
                .table
                .split('.')
                .map(|part| format!("{open}{part}{close}"))
                .collect();
            let sql = format!("SELECT count(*) FROM {}", parts.join("."));
            let Ok(query) = connector.check(&sql) else {
                continue;
            };
            let rows = tokio::time::timeout(COUNT_TIME, connector.read_rows(&query, 1)).await;
            if let Ok(Ok(rows)) = rows
                && let Some(Value::Int(count) | Value::Text(count)) =
                    rows.rows.first().and_then(|r| r.first())
                && let Ok(count) = count.parse()
            {
                effect.sizes.insert(table.table.clone(), count);
            }
        }
    }

    /// Stops a preview that is waiting or running.
    pub fn stop_preview(&self, id: &str) -> Result<()> {
        let running = self.running.lock().unwrap_or_else(|p| p.into_inner());
        match running.get(id) {
            Some(stop) => {
                stop.notify_one();
                Ok(())
            }
            None => Err(Error::Conflict("This preview is finished already.".into())),
        }
    }

    // ---- Backups ----

    pub fn backups(&self) -> Result<Vec<Backup>> {
        self.store.backups()
    }

    pub async fn back_up(&self, id: &str, change: Option<&str>) -> Result<Backup> {
        let _one_at_a_time = self.backups.lock().await;
        let connection = self.store.connection(id)?;
        let connector = self.open(&connection)?;
        let backup_id = Uuid::new_v4().to_string();
        let plain = self.store.plain_backup(&backup_id)?;
        let made = match connector.back_up(&plain).await {
            Ok(made) => made,
            Err(e) => {
                let _ = std::fs::remove_file(&plain);
                return Err(e);
            }
        };
        let backup = Backup {
            id: backup_id,
            connection_id: connection.id.clone(),
            connection_name: connection.name.clone(),
            created_at: now(),
            change_id: change.map(str::to_owned),
            size: 0,
            made,
        };
        let store = self.store.clone();
        let backup = blocking(move || store.add_backup(&plain, backup)).await?;
        let keep = self.store.settings()?.keep_backups as usize;
        // Counted apart, so that daily ones do not push out the only backup
        // from before a change that cannot be undone.
        for for_a_change in [true, false] {
            let all = self.store.backups()?.into_iter();
            let old =
                all.filter(|b| b.connection_id == id && b.change_id.is_some() == for_a_change);
            for old in old.skip(keep) {
                // The new backup is what counts. This one is tried again next time.
                if let Err(e) = self.delete_backup(&old).await {
                    self.store
                        .tell_once(format!("An old backup could not be deleted. {e}"));
                }
            }
        }
        self.notify("");
        Ok(backup)
    }

    /// Makes the backups that the user wants every few days.
    pub async fn back_up_due(&self) -> Result<()> {
        let made = self.store.backups()?;
        for connection in self.store.connections()? {
            let Some(days) = connection.rules.back_up_days else {
                continue;
            };
            let id = &connection.id;
            let last = made.iter().filter(|b| b.connection_id == *id);
            let last = last.map(|b| b.created_at).max().unwrap_or(0);
            let failed = {
                let list = self
                    .failed_backups
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                list.get(id).copied().unwrap_or(0)
            };
            if !connection.can_back_up()
                || now() - last < i64::from(days) * DAY
                || now() - failed < BACKUP_PAUSE
            {
                continue;
            }
            if let Err(e) = self.back_up(id, None).await {
                let mut list = self
                    .failed_backups
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                list.insert(id.clone(), now());
                drop(list);
                self.store.tell_once(format!(
                    "The planned backup of {} did not work. DBGuard tries again later. {e}",
                    connection.name
                ));
                self.notify("");
            }
        }
        Ok(())
    }

    fn backup(&self, id: &str) -> Result<Backup> {
        self.store
            .backups()?
            .into_iter()
            .find(|b| b.id == id)
            .ok_or_else(|| Error::NotFound("This backup does not exist any more.".into()))
    }

    /// The database that a backup came from. It may have been added again.
    fn home_of(&self, backup: &Backup) -> Result<Connection> {
        self.store
            .connection(&backup.connection_id)
            .or_else(|_| self.store.connection(&backup.connection_name))
            .map_err(|_| {
                Error::NotFound(format!(
                    "{} was removed from DBGuard. Add it again with the same name first.",
                    backup.connection_name
                ))
            })
    }

    /// Restores into a new database next to the real one, which is not touched.
    pub async fn restore_backup(&self, id: &str) -> Result<String> {
        let _one_at_a_time = self.backups.lock().await;
        let backup = self.backup(id)?;
        let connector = self.open(&self.home_of(&backup)?)?;
        let name = format!("restored_{}", now() / 1000);
        if backup.made.server_file.is_some() {
            return connector.restore(&backup.made, Path::new(""), &name).await;
        }
        let (store, sealed) = (self.store.clone(), backup.clone());
        let plain = blocking(move || store.unseal_backup(&sealed)).await?;
        let result = connector.restore(&backup.made, &plain, &name).await;
        std::fs::remove_file(&plain)?;
        result
    }

    /// Saves a backup as a file for use without DBGuard. With a passphrase it is
    /// encrypted, see [`portable`]. Without one, anybody can read it.
    pub async fn export_backup(
        &self,
        id: &str,
        to: PathBuf,
        passphrase: Option<String>,
    ) -> Result<()> {
        if passphrase.as_ref().is_some_and(|p| p.chars().count() < 12) {
            return Err(Error::Blocked("Use at least 12 characters.".into()));
        }
        let _one_at_a_time = self.backups.lock().await;
        let backup = self.backup(id)?;
        if let Some(file) = &backup.made.server_file {
            return Err(Error::Blocked(format!(
                "This backup is on the database server, at {file}."
            )));
        }
        let store = self.store.clone();
        blocking(move || {
            let plain = store.unseal_backup(&backup)?;
            let copied = (|| {
                let from = std::io::BufReader::new(std::fs::File::open(&plain)?);
                let to = private_file(&to)?;
                match &passphrase {
                    Some(passphrase) => portable::lock(passphrase, from, &to)?,
                    None => _ = std::io::copy(&mut { from }, &mut &to)?,
                }
                Ok(to.sync_all()?)
            })();
            std::fs::remove_file(&plain)?;
            if copied.is_err() {
                let _ = std::fs::remove_file(&to); // half a backup helps nobody
            }
            copied
        })
        .await
    }

    pub async fn remove_backup(&self, id: &str) -> Result<()> {
        let _one_at_a_time = self.backups.lock().await;
        self.delete_backup(&self.backup(id)?).await?;
        self.notify("");
        Ok(())
    }

    async fn delete_backup(&self, backup: &Backup) -> Result<()> {
        if backup.made.server_file.is_some() {
            let connector = self.open(&self.home_of(backup)?)?;
            connector.erase_backup(&backup.made).await?;
        }
        self.store.remove_backup(&backup.id)
    }

    // ---- Projects ----

    /// Looks at each saved project folder.
    pub fn check_projects(&self) -> Result<Vec<Report>> {
        let connections = self.store.connections()?;
        let settings = self.store.settings()?;
        Ok(settings
            .projects
            .iter()
            .map(|folder| {
                let home = settings.homes.get(folder);
                let home = connections.iter().find(|c| Some(&c.id) == home);
                Report {
                    away: home.is_some_and(|c| {
                        c.environment() == Environment::Production
                            && project::branch(folder).is_some_and(|b| !c.rules.is_home_of(&b))
                    }),
                    home: home.map(|c| c.id.clone()),
                    ..project::check(folder, &connections)
                }
            })
            .collect())
    }

    /// The same, with an id chosen by the caller, who can then look the change
    /// up while its preview is still running.
    pub async fn propose_as(
        &self,
        id: String,
        connection: &str,
        statement: &str,
        agent: &str,
        reason: &str,
    ) -> Result<Proposal> {
        if self.store.settings()?.paused {
            return Err(Error::Blocked(
                "The user paused agents in DBGuard. Nothing was changed.".into(),
            ));
        }
        let connection = self.store.connection(connection)?;
        let change = Change {
            id,
            connection_id: connection.id.clone(),
            connection_name: connection.name.clone(),
            agent: agent.chars().take(80).collect(),
            reason: reason.chars().take(500).collect(),
            statement: statement.to_owned(),
            status: Status::Received,
            message: String::new(),
            created_at: now(),
            expires_at: None,
            finished_at: None,
            undo_started: false,
            summary: String::new(),
            preview: None,
            previewed: None,
            applied: None,
        };

        let connector = self.open(&connection)?;
        let checked = connector.check(statement);
        if let Ok(query) = &checked
            && query.kind() == Kind::Select
        {
            let rows = self.read(&connection, &*connector, query).await?;
            return Ok(Proposal::Rows(rows));
        }

        if self.store.open_changes()? >= MAX_OPEN {
            return Err(Error::Blocked(format!(
                "{MAX_OPEN} changes are already waiting for the user. Wait until they are decided."
            )));
        }
        self.store.add_change(&change)?;
        self.notify(&change.id);
        let checked = match checked {
            Ok(checked) => checked,
            Err(e) => return self.finish(&change.id, Status::Received, Status::Blocked, &e),
        };

        if checked.migration().is_some() && !connection.allow_structure {
            let off = Error::Blocked(format!(
                "Changes to the structure are turned off for {}. The user can turn them on in \
                 DBGuard, under Databases.",
                connection.name
            ));
            return self.finish(&change.id, Status::Received, Status::Blocked, &off);
        }

        if let Err(e) = connection.rules.allow(&checked) {
            return self.finish(&change.id, Status::Received, Status::Blocked, &e);
        }

        let stop = Arc::new(Notify::new());
        let _listed = Listed::add(&self.running, &change.id, stop.clone());
        let stopped = Error::Blocked("You stopped the preview. Nothing was changed.".into());
        let _one_at_a_time = tokio::select! {
            turn = self.previews.lock() => turn,
            () = stop.notified() => {
                return self.finish(&change.id, Status::Received, Status::Rejected, &stopped);
            }
        };
        self.store
            .transition(&change.id, Status::Received, Status::Previewing, "", None)?;
        self.notify(&change.id);

        let limit = tokio::time::timeout(self.preview_time, connector.preview(&checked));
        let finished = tokio::select! {
            done = limit => done.ok(),
            () = stop.notified() => {
                self.remove_stopped(&*connector).await;
                return self.finish(&change.id, Status::Previewing, Status::Rejected, &stopped);
            }
        };
        let preview = match finished {
            Some(done) => done,
            None => {
                // What was on this computer is gone already. This removes the
                // rest, such as a branch or a copy on the server.
                self.remove_stopped(&*connector).await;
                Err(Error::Database(
                    "The preview took too long, so DBGuard stopped it. Nothing was changed.".into(),
                ))
            }
        };
        let preview = match preview {
            Ok(preview) if preview.tables.is_empty() && preview.summary().is_empty() => {
                let nothing = Error::Blocked("This would not change anything.".into());
                return self.finish(&change.id, Status::Previewing, Status::Blocked, &nothing);
            }
            Ok(preview) => preview,
            Err(e) => return self.finish(&change.id, Status::Previewing, Status::Blocked, &e),
        };
        if let Err(e) = connection.rules.allow_effect(&preview) {
            return self.finish(&change.id, Status::Previewing, Status::Blocked, &e);
        }
        let mut preview = preview;
        for warning in checked.migration().iter().flat_map(|m| &m.warnings) {
            preview.note = format!("{} {warning}", preview.note).trim().to_owned();
        }
        Self::count_tables(&*connector, checked.dialect(), &mut preview).await;
        let minutes = u64::from(self.store.settings()?.clean().approval_minutes);
        let time = self
            .approval_time
            .unwrap_or(Duration::from_secs(minutes * 60));
        let expires_at = now() + time.as_millis() as i64;
        self.store
            .save_preview(&change, &preview, expires_at, &connection.target)?;
        self.store
            .transition(&change.id, Status::Previewing, Status::Waiting, "", None)?;
        self.notify(&change.id);
        Ok(Proposal::Change(Box::new(self.store.change(&change.id)?)))
    }

    fn finish(&self, id: &str, from: Status, to: Status, why: &Error) -> Result<Proposal> {
        self.store
            .transition(id, from, to, &why.to_string(), Some(now()))?;
        self.notify(id);
        Ok(Proposal::Change(Box::new(self.store.change(id)?)))
    }

    pub fn reject(&self, id: &str) -> Result<Change> {
        self.expire_old()?;
        let done = self
            .store
            .transition(id, Status::Waiting, Status::Rejected, "", Some(now()))?;
        self.not_waiting_unless(done, id)?;
        self.notify(id);
        self.store.change(id)
    }

    fn not_waiting_unless(&self, done: bool, id: &str) -> Result<()> {
        if done {
            return Ok(());
        }
        let status = self.store.change(id)?.status.as_str().to_lowercase();
        Err(Error::Conflict(format!(
            "This change is no longer waiting. It is {status}."
        )))
    }

    /// Only the desktop app calls this. Agents have no route to it.
    /// With `back_up`, nothing is changed unless a backup was made first.
    pub async fn approve(&self, id: &str, back_up: bool) -> Result<Change> {
        let _one_at_a_time = self.writes.lock().await;
        self.expire_old()?;
        // Fails if anything about the change was edited since the preview.
        let change = self.store.change(id)?;
        if change.status == Status::Waiting && change.expires_at.is_none_or(|time| time <= now()) {
            self.store.transition(
                id,
                Status::Waiting,
                Status::Expired,
                "Nobody approved this in time.",
                Some(now()),
            )?;
        }
        let connection = self.store.connection(&change.connection_id);
        let must = connection.is_ok_and(|c| c.rules.must_back_up)
            && change.preview.as_ref().is_some_and(ChangeSet::deletes);
        if must && !back_up && change.status == Status::Waiting {
            return Err(Error::Blocked(
                "This database needs a backup by DBGuard before data is deleted.".into(),
            ));
        }
        let doing = if back_up {
            "Making a backup first."
        } else {
            ""
        };
        let started = self
            .store
            .transition(id, Status::Waiting, Status::Applying, doing, None)?;
        self.not_waiting_unless(started, id)?;
        self.notify(id);

        let mut result = Ok(());
        if back_up {
            result = self
                .back_up(&change.connection_id, Some(id))
                .await
                .map(|_| ())
                .map_err(|e| {
                    Error::Storage(format!(
                        "The backup did not work, so nothing was changed. {e}"
                    ))
                });
            if result.is_ok() {
                self.store
                    .transition(id, Status::Applying, Status::Applying, "", None)?;
                self.notify(id);
            }
        }
        if result.is_ok() {
            result = self.apply(id).await;
        }
        let (status, message) = match result {
            Ok(()) => (Status::Applied, String::new()),
            Err(e @ Error::Conflict(_)) => (Status::Conflict, e.to_string()),
            Err(e @ Error::Unknown(_)) => (Status::Unknown, e.to_string()),
            Err(e @ Error::Partly(_)) => (Status::Partly, e.to_string()),
            Err(e @ Error::Unverified(_)) => (Status::Unverified, e.to_string()),
            Err(e) => (Status::Failed, e.to_string()),
        };
        self.store
            .transition(id, Status::Applying, status, &message, Some(now()))?;
        self.notify(id);
        self.store.change(id)
    }

    async fn apply(&self, id: &str) -> Result<()> {
        let change = self.store.change(id)?;
        let preview = change
            .preview
            .ok_or_else(|| Error::Storage("The preview is missing.".into()))?;
        let connection = self.store.connection(&change.connection_id)?;
        if change.previewed.is_some_and(|t| t != connection.target) {
            return Err(Error::Conflict(
                "The database's address was edited after the preview. Nothing was changed.".into(),
            ));
        }
        let connector = self.open(&connection)?;
        let checked = connector.check(&change.statement)?;
        if checked.migration().is_some() && !connection.allow_structure {
            return Err(Error::Conflict(
                "Changes to the structure are turned off for this database.".into(),
            ));
        }
        // The rules may be stricter now than when the preview was made.
        connection
            .rules
            .allow(&checked)
            .and_then(|()| connection.rules.allow_effect(&preview))
            .map_err(|e| Error::Conflict(e.to_string()))?;
        let store = self.store.clone();
        let saved = Change {
            preview: None,
            ..self.store.change(id)?
        };
        connector
            .apply(
                ApprovedChange::new(checked, preview),
                Box::new(move |applied| store.save_applied(&saved, applied)),
            )
            .await
    }

    pub async fn undo(&self, id: &str) -> Result<Change> {
        let _one_at_a_time = self.writes.lock().await;
        let change = self.store.change(id)?;
        let connection = self.store.connection(&change.connection_id).map_err(|_| {
            Error::NotFound(format!(
                "{} was removed from DBGuard, so its changes cannot be undone here.",
                change.connection_name
            ))
        })?;
        let connector = self.open(&connection)?;
        let applied = change
            .applied
            .ok_or_else(|| Error::Conflict("There is nothing to undo.".into()))?;
        if let Some(migration) = &applied.migration
            && migration.reverse.is_none()
        {
            return Err(Error::Conflict(migration.no_undo.clone()));
        }
        if !connector.capabilities().undo || !self.store.start_undo(id)? {
            return Err(Error::Conflict("This change cannot be undone.".into()));
        }
        self.notify(id);

        let result = connector.undo(&applied).await;
        match &result {
            Ok(()) => {
                self.store
                    .transition(id, Status::Applying, Status::Undone, "", Some(now()))?;
            }
            Err(e @ Error::Unknown(_)) => {
                self.store.transition(
                    id,
                    Status::Applying,
                    Status::Unknown,
                    &e.to_string(),
                    None,
                )?;
            }
            Err(e @ Error::Partly(_)) => {
                self.store.transition(
                    id,
                    Status::Applying,
                    Status::Partly,
                    &e.to_string(),
                    Some(now()),
                )?;
            }
            Err(e) => self.store.end_undo_refused(id, &e.to_string())?,
        }
        self.notify(id);
        match result {
            Ok(()) | Err(Error::Unknown(_) | Error::Partly(_)) => self.store.change(id),
            Err(e) => Err(e),
        }
    }

    /// Looks at the real rows to settle a change whose result is not known.
    pub async fn resolve_unknown(&self, id: &str) -> Result<Change> {
        let _one_at_a_time = self.writes.lock().await;
        let change = self.store.change(id)?;
        if change.status != Status::Unknown {
            return Ok(change);
        }
        let not_applied = "The change was not saved. Nothing was changed.";
        // Undo data is written before the commit, so without it there was none.
        let state = match &change.applied {
            None => RealState::Before,
            Some(applied) => {
                self.open(&self.store.connection(&change.connection_id)?)?
                    .real_state(applied)
                    .await?
            }
        };
        match (state, change.undo_started) {
            (RealState::Before, true) => {
                self.store
                    .transition(id, Status::Unknown, Status::Undone, "", Some(now()))?;
            }
            (RealState::Before, false) => {
                self.store.transition(
                    id,
                    Status::Unknown,
                    Status::Failed,
                    not_applied,
                    Some(now()),
                )?;
            }
            (RealState::After, true) => {
                self.store.end_undo_refused(id, "The undo was not saved.")?;
            }
            (RealState::After, false) => {
                self.store
                    .transition(id, Status::Unknown, Status::Applied, "", Some(now()))?;
            }
            (RealState::Neither, _) => {
                let message = "The rows match neither the old nor the new data. \
                               Something else changed them, so check them yourself.";
                self.store
                    .transition(id, Status::Unknown, Status::Unknown, message, None)?;
            }
        }
        self.notify(id);
        self.store.change(id)
    }
}

/// Keeps a preview in the list of running ones for as long as it lives.
struct Listed<'a> {
    list: &'a std::sync::Mutex<HashMap<String, Arc<Notify>>>,
    id: String,
}

impl<'a> Listed<'a> {
    fn add(
        list: &'a std::sync::Mutex<HashMap<String, Arc<Notify>>>,
        id: &str,
        stop: Arc<Notify>,
    ) -> Self {
        let mut open = list.lock().unwrap_or_else(|p| p.into_inner());
        open.insert(id.to_owned(), stop);
        drop(open);
        Self {
            list,
            id: id.to_owned(),
        }
    }
}

impl Drop for Listed<'_> {
    fn drop(&mut self) {
        let mut open = self.list.lock().unwrap_or_else(|p| p.into_inner());
        open.remove(&self.id);
    }
}

/// A new file that only this user can read, from its first byte on.
fn private_file(path: &Path) -> Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = options.mode(0o600).open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    Ok(options.open(path)?)
}

/// Large files are sealed away from the threads that answer the screens.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| Error::Storage(e.to_string()))?
}
