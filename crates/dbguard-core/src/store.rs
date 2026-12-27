//! DBGuard's own SQLite file: databases, history and settings. It never holds
//! passwords. Rows and database addresses are sealed, see [`crate::vault`].

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

use rusqlite::{Connection as Db, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::{
    Error, Result,
    model::{Backup, Change, ChangeSet, Connection, Settings, Status, Target},
    safety::{Safety, private_folder},
    vault::Vault,
};

const VERSION: i64 = 1;
/// The name of the safety copy with all databases and settings.
const DATABASES: &str = "databases";

pub struct Store {
    db: Mutex<Db>,
    path: PathBuf,
    /// Which file on the disk `db` is, to notice when it was replaced.
    #[cfg(unix)]
    opened: Mutex<Option<(u64, u64)>>,
    safety: Safety,
    vault: OnceLock<Vault>,
    /// What the user should know about, such as a restored file.
    notices: Mutex<Vec<String>>,
}

/// Which changes to list. Empty means all of them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Search {
    pub text: String,
    pub status: Vec<Status>,
    pub database: String,
    pub agent: String,
    pub since: i64,
    pub limit: usize,
}

const MOST_FOUND: usize = 5000;

#[derive(Debug, Serialize)]
pub struct Found {
    /// How many fit, also beyond the limit.
    pub total: u64,
    pub changes: Vec<Change>,
    /// All names in the history, for the filters.
    pub databases: Vec<String>,
    pub agents: Vec<String>,
}

pub type Reads = HashMap<String, Vec<(i64, u64)>>;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Sizes {
    pub history: u64,
    pub safety: u64,
    pub backups: u64,
}

/// What the user saw and approved, sealed together.
#[derive(Serialize, Deserialize)]
struct SealedPreview {
    connection_id: String,
    statement: String,
    expires_at: i64,
    preview: ChangeSet,
    #[serde(default)]
    target: Option<Target>,
}

#[derive(Serialize, Deserialize)]
struct SealedApplied {
    connection_id: String,
    applied: ChangeSet,
}

#[derive(Serialize, Deserialize)]
struct SavedDatabases {
    connections: Vec<Connection>,
    settings: Settings,
}

fn altered<T>(what: &str) -> Result<T> {
    Err(Error::Storage(format!(
        "{what} was edited outside DBGuard, so it is not used."
    )))
}

fn undo_name(id: &str) -> String {
    format!("undo-{id}")
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Self {
        Error::Storage(e.to_string())
    }
}

const CHANGE_COLUMNS: &str = "id, connection_id, connection_name, agent, reason, statement, status,
    message, created_at, expires_at, finished_at, undo_started, summary";

/// Everything except the sealed rows.
fn read_change(row: &Row) -> rusqlite::Result<Change> {
    Ok(Change {
        id: row.get(0)?,
        connection_id: row.get(1)?,
        connection_name: row.get(2)?,
        agent: row.get(3)?,
        reason: row.get(4)?,
        statement: row.get(5)?,
        // An unreadable status must never look like a success.
        status: Status::parse(&row.get::<_, String>(6)?).unwrap_or(Status::Unknown),
        message: row.get(7)?,
        created_at: row.get(8)?,
        expires_at: row.get(9)?,
        finished_at: row.get(10)?,
        undo_started: row.get(11)?,
        summary: row.get(12)?,
        preview: None,
        previewed: None,
        applied: None,
    })
}

fn open_file(path: &Path) -> Result<Db> {
    let db = Db::open(path)?;
    // FULL: undo data must be on disk before the real change is committed.
    db.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA secure_delete = ON;",
    )?;
    let version: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version > VERSION {
        return Err(Error::Storage(
            "This history was made by a newer DBGuard. Update the app to open it.".into(),
        ));
    }
    db.execute_batch(&format!(
        "CREATE TABLE IF NOT EXISTS connections (
           id TEXT PRIMARY KEY,
           name TEXT NOT NULL UNIQUE COLLATE NOCASE,
           sealed BLOB NOT NULL
         );
         CREATE TABLE IF NOT EXISTS settings (id INTEGER PRIMARY KEY CHECK (id = 1), sealed BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS reads (id INTEGER PRIMARY KEY CHECK (id = 1), sealed BLOB NOT NULL);
         CREATE TABLE IF NOT EXISTS changes (
           id TEXT PRIMARY KEY,
           connection_id TEXT NOT NULL,
           connection_name TEXT NOT NULL,
           agent TEXT NOT NULL,
           reason TEXT NOT NULL,
           statement TEXT NOT NULL,
           status TEXT NOT NULL,
           message TEXT NOT NULL DEFAULT '',
           created_at INTEGER NOT NULL,
           expires_at INTEGER,
           finished_at INTEGER,
           undo_started INTEGER NOT NULL DEFAULT 0,
           summary TEXT NOT NULL DEFAULT '',
           preview BLOB,
           applied BLOB
         );
         CREATE INDEX IF NOT EXISTS changes_by_time ON changes (created_at);
         PRAGMA user_version = {VERSION};"
    ))?;
    Ok(db)
}

/// Moves a file that cannot be used out of the way, without deleting it.
fn set_aside(path: &Path) -> Result<()> {
    let mut old = path.as_os_str().to_owned();
    old.push(format!(".unreadable-{}", crate::engine::now()));
    fs::rename(path, old)?;
    remove_side_files(path)
}

#[cfg(unix)]
fn place(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

fn remove_side_files(path: &Path) -> Result<()> {
    for ending in ["-wal", "-shm"] {
        let mut side = path.as_os_str().to_owned();
        side.push(ending);
        match fs::remove_file(side) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
    }
    Ok(())
}

impl Store {
    /// Keeps the safety copies next to the file. The app uses [`Self::open_with`].
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with(path, Safety::new(path.with_file_name("safety"), false))
    }

    pub fn open_with(path: &Path, safety: Safety) -> Result<Self> {
        let mut notices = Vec::new();
        let db = match open_file(path) {
            Ok(db) => db,
            Err(Error::Storage(why))
                if why.starts_with("file is not a database") || why.contains("malformed") =>
            {
                set_aside(path)?;
                notices.push(
                    "DBGuard's history file was damaged, so a new one was started. The old file \
                     was kept next to it."
                        .to_owned(),
                );
                open_file(path)?
            }
            Err(e) => return Err(e),
        };
        Ok(Self {
            db: Mutex::new(db),
            path: path.to_owned(),
            #[cfg(unix)]
            opened: Mutex::new(place(path)),
            safety,
            vault: OnceLock::new(),
            notices: Mutex::new(notices),
        })
    }

    fn db(&self) -> MutexGuard<'_, Db> {
        self.db
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn vault(&self) -> Result<&Vault> {
        self.vault
            .get()
            .ok_or_else(|| Error::Storage("The history is still locked.".into()))
    }

    pub fn tell(&self, notice: impl Into<String>) {
        self.notices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(notice.into());
    }

    /// For what can happen again and again.
    pub fn tell_once(&self, notice: String) {
        if !self.notices().contains(&notice) {
            self.tell(notice);
        }
    }

    pub fn notices(&self) -> Vec<String> {
        self.notices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn clear_notices(&self) {
        self.notices
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    pub fn safety_folder(&self) -> &Path {
        self.safety.folder()
    }

    // ---- Starting, and repairing what another program did ----

    /// Must be called once before anything else. Puts back whatever is missing
    /// or was edited, from the safety copies.
    pub fn unlock(&self, vault: Vault) -> Result<()> {
        let copy: Option<SavedDatabases> = self.safety.load(&vault, DATABASES);
        let saved: Option<Vec<u8>> = self
            .db()
            .query_row("SELECT sealed FROM settings", [], |r| r.get(0))
            .optional()?;
        let settings: Option<Settings> = saved
            .as_ref()
            .and_then(|sealed| vault.open_sealed("settings", sealed));
        if saved.is_some() && settings.is_none() && copy.is_none() {
            // Nothing opens with this key, so the key is a different one.
            let mut db = self.db();
            *db = Db::open_in_memory()?;
            set_aside(&self.path)?;
            *db = open_file(&self.path)?;
            #[cfg(unix)]
            {
                *self.opened.lock().unwrap_or_else(|p| p.into_inner()) = place(&self.path);
            }
            drop(db);
            self.tell(
                "The key in the keychain does not fit DBGuard's saved history, so a new history \
                 was started. The old file was kept next to it.",
            );
        }
        let is_new = self.db().query_row(
            "SELECT NOT EXISTS (SELECT 1 FROM settings) AND NOT EXISTS (SELECT 1 FROM changes)
               AND NOT EXISTS (SELECT 1 FROM connections)",
            [],
            |r| r.get::<_, bool>(0),
        )?;
        let settings = match (settings, &copy) {
            (Some(settings), _) => settings,
            (None, Some(copy)) => copy.settings.clone(),
            // On a first start, the introduction asks about this.
            (None, None) if is_new => Settings {
                ask_who: false,
                ..Settings::default()
            },
            (None, None) => Settings::default(),
        };
        let _ = self.vault.set(vault);
        self.restore_connections(copy.map(|c| c.connections).unwrap_or_default())?;
        self.save_settings(&settings)?;
        self.restore_undo_data()
    }

    fn restore_connections(&self, copies: Vec<Connection>) -> Result<()> {
        let (mut missing, mut edited) = (0, 0);
        for copy in copies {
            let known = self
                .db()
                .query_row(
                    "SELECT 1 FROM connections WHERE id = ?1",
                    [&copy.id],
                    |_| Ok(()),
                )
                .optional()?
                .is_some();
            if !known {
                missing += 1;
            } else if self.connection(&copy.id).is_err() {
                edited += 1;
            } else {
                continue;
            }
            self.put_connection(&copy)?;
        }
        // One without a copy cannot be trusted or repaired.
        let ids: Vec<String> = {
            let db = self.db();
            let mut query = db.prepare("SELECT id FROM connections")?;
            let ids = query.query_map([], |r| r.get(0))?;
            ids.collect::<rusqlite::Result<_>>()?
        };
        for id in ids {
            if self.connection(&id).is_err() {
                self.db()
                    .execute("DELETE FROM connections WHERE id = ?1", [&id])?;
                self.tell(
                    "A saved database was edited outside DBGuard and could not be repaired, so it \
                     was removed from the list. Add it again.",
                );
            }
        }
        if missing > 0 {
            self.tell(format!(
                "{missing} saved database{} had been deleted from DBGuard's files. DBGuard put {} back.",
                if missing == 1 { "" } else { "s" },
                if missing == 1 { "it" } else { "them" },
            ));
        }
        if edited > 0 {
            self.tell(format!(
                "Another program edited {edited} saved database{}. DBGuard put its own version back.",
                if edited == 1 { "" } else { "s" },
            ));
        }
        Ok(())
    }

    fn restore_undo_data(&self) -> Result<()> {
        let mut restored = 0;
        for name in self.safety.names() {
            let Some(id) = name.strip_prefix("undo-") else {
                continue;
            };
            let state: Option<(Status, bool)> = self
                .db()
                .query_row(
                    "SELECT status, applied IS NOT NULL FROM changes WHERE id = ?1",
                    [id],
                    |r| {
                        let status = Status::parse(&r.get::<_, String>(0)?);
                        Ok((status.unwrap_or(Status::Unknown), r.get(1)?))
                    },
                )
                .optional()?;
            match state {
                Some((Status::Undone | Status::Failed | Status::Conflict, _)) => {
                    self.safety.remove(&name)?; // left by a crash
                    continue;
                }
                Some((_, true)) if self.change(id).is_ok() => continue,
                _ => {}
            }
            let Some((change, applied)) = self
                .safety
                .load::<(Change, ChangeSet)>(self.vault()?, &name)
            else {
                self.tell("One safety copy could not be read, so that change cannot be undone.");
                continue;
            };
            let db = self.db();
            db.execute("DELETE FROM changes WHERE id = ?1", [id])?;
            drop(db);
            self.add_change(&change)?;
            let sealed = self.seal_applied(&change, &applied)?;
            self.db().execute(
                "UPDATE changes SET status = 'UNKNOWN', summary = ?2, applied = ?3,
                   message = 'Restored from the safety copy. Check the real rows to see how it ended.'
                 WHERE id = ?1",
                params![id, change.summary, sealed],
            )?;
            restored += 1;
        }
        if restored > 0 {
            self.tell(format!(
                "{restored} change{} had been deleted from DBGuard's history. DBGuard restored {} from the safety copies.",
                if restored == 1 { "" } else { "s" },
                if restored == 1 { "it" } else { "them" },
            ));
        }
        Ok(())
    }

    /// Writes the file again when another program deleted or replaced it while
    /// DBGuard was running. Returns whether it had to.
    #[cfg(unix)]
    pub fn repair(&self) -> Result<bool> {
        let mut db = self.db();
        let mut opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
        if *opened == place(&self.path) {
            return Ok(false);
        }
        // The open file still has everything until it is closed.
        if let Some(folder) = self.path.parent() {
            private_folder(folder)?;
        }
        let new = self.path.with_extension("restoring");
        let _ = fs::remove_file(&new);
        db.execute("VACUUM INTO ?1", [new.to_string_lossy()])?;
        *db = Db::open_in_memory()?;
        remove_side_files(&self.path)?;
        fs::rename(&new, &self.path)?;
        *db = open_file(&self.path)?;
        *opened = place(&self.path);
        drop(db);
        self.tell("Another program deleted DBGuard's history file. DBGuard wrote it again, and nothing was lost.");
        Ok(true)
    }

    #[cfg(not(unix))]
    pub fn repair(&self) -> Result<bool> {
        Ok(false) // the system does not let anyone delete an open file
    }

    // ---- Settings ----

    pub fn settings(&self) -> Result<Settings> {
        let sealed: Option<Vec<u8>> = self
            .db()
            .query_row("SELECT sealed FROM settings", [], |r| r.get(0))
            .optional()?;
        Ok(sealed
            .and_then(|s| self.vault().ok()?.open_sealed("settings", &s))
            .unwrap_or_default())
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<()> {
        let sealed = self.vault()?.seal("settings", settings)?;
        self.db().execute(
            "INSERT INTO settings VALUES (1, ?1) ON CONFLICT (id) DO UPDATE SET sealed = ?1",
            [sealed],
        )?;
        self.copy_databases()
    }

    /// Updates the safety copy of the list of databases and the settings.
    fn copy_databases(&self) -> Result<()> {
        let saved = SavedDatabases {
            connections: self.connections()?,
            settings: self.settings()?,
        };
        if let Err(e) = self.safety.save(self.vault()?, DATABASES, &saved) {
            self.tell(format!("The safety copy could not be saved: {e}"));
        }
        Ok(())
    }

    // ---- Connections ----

    fn open_connection(&self, id: &str, name: &str, sealed: &[u8]) -> Result<Connection> {
        match self
            .vault()?
            .open_sealed::<Connection>(&format!("connection {id}"), sealed)
        {
            Some(c) if c.id == id && c.name == name => Ok(c),
            _ => altered(&format!("The saved address of {name}")),
        }
    }

    pub fn connections(&self) -> Result<Vec<Connection>> {
        let rows: Vec<(String, String, Vec<u8>)> = {
            let db = self.db();
            let mut query = db.prepare("SELECT id, name, sealed FROM connections ORDER BY name")?;
            let rows = query.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            rows.collect::<rusqlite::Result<_>>()?
        };
        // One that was edited must not hide the others.
        Ok(rows
            .iter()
            .filter_map(|(id, name, sealed)| self.open_connection(id, name, sealed).ok())
            .collect())
    }

    pub fn connection(&self, id_or_name: &str) -> Result<Connection> {
        let (id, name, sealed): (String, String, Vec<u8>) = self
            .db()
            .query_row(
                "SELECT id, name, sealed FROM connections WHERE id = ?1 OR name = ?1",
                [id_or_name],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("No database called {id_or_name}.")))?;
        self.open_connection(&id, &name, &sealed)
    }

    fn put_connection(&self, c: &Connection) -> Result<()> {
        let sealed = self.vault()?.seal(&format!("connection {}", c.id), c)?;
        self.db().execute(
            "INSERT INTO connections VALUES (?1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET name = ?2, sealed = ?3",
            params![c.id, c.name, sealed],
        )?;
        Ok(())
    }

    pub fn save_connection(&self, c: &Connection) -> Result<()> {
        self.put_connection(c)?;
        self.copy_databases()
    }

    pub fn remove_connection(&self, id: &str) -> Result<()> {
        self.db()
            .execute("DELETE FROM connections WHERE id = ?1", [id])?;
        self.copy_databases()
    }

    // ---- Changes ----

    pub fn add_change(&self, c: &Change) -> Result<()> {
        self.db().execute(
            "INSERT INTO changes (id, connection_id, connection_name, agent, reason, statement,
               status, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                c.id,
                c.connection_id,
                c.connection_name,
                c.agent,
                c.reason,
                c.statement,
                c.status.as_str(),
                c.created_at
            ],
        )?;
        Ok(())
    }

    /// Refuses a change whose statement, database, rows or time limit are not
    /// the ones that DBGuard saved.
    pub fn change(&self, id: &str) -> Result<Change> {
        type Sealed = Option<Vec<u8>>;
        let (mut change, preview, applied): (Change, Sealed, Sealed) = self
            .db()
            .query_row(
                &format!("SELECT {CHANGE_COLUMNS}, preview, applied FROM changes WHERE id = ?1"),
                [id],
                |r| Ok((read_change(r)?, r.get(13)?, r.get(14)?)),
            )
            .optional()?
            .ok_or_else(|| Error::NotFound(format!("No change with id {id}.")))?;
        if let Some(sealed) = preview {
            match self
                .vault()?
                .open_sealed::<SealedPreview>(&format!("preview {id}"), &sealed)
            {
                Some(p)
                    if p.connection_id == change.connection_id
                        && p.statement == change.statement =>
                {
                    change.summary = p.preview.summary();
                    change.preview = Some(p.preview);
                    change.expires_at = Some(p.expires_at);
                    change.previewed = p.target;
                }
                _ => return altered("This change"),
            }
        }
        if let Some(sealed) = applied {
            match self
                .vault()?
                .open_sealed::<SealedApplied>(&format!("applied {id}"), &sealed)
            {
                Some(a) if a.connection_id == change.connection_id => {
                    change.applied = Some(a.applied);
                }
                _ => return altered("The undo data of this change"),
            }
        }
        Ok(change)
    }

    /// Newest first, without the row data.
    pub fn changes(&self, limit: usize) -> Result<Vec<Change>> {
        let db = self.db();
        let mut query = db.prepare(&format!(
            "SELECT {CHANGE_COLUMNS} FROM changes ORDER BY created_at DESC, rowid DESC LIMIT ?1"
        ))?;
        let rows = query.query_map([limit as i64], read_change)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Looks through the whole history, newest first.
    pub fn search(&self, wanted: &Search) -> Result<Found> {
        let status: Vec<_> = wanted.status.iter().map(|s| s.as_str()).collect();
        let status = serde_json::to_string(&status).map_err(|e| Error::Storage(e.to_string()))?;
        let words = wanted.text.trim().to_lowercase();
        let filter = "WHERE (?1 = '[]' OR status IN (SELECT value FROM json_each(?1)))
              AND (?2 = '' OR connection_name = ?2) AND (?3 = '' OR agent = ?3)
              AND created_at >= ?4
              AND (?5 = '' OR instr(lower(statement || char(10) || summary || char(10) || message
                   || char(10) || agent || char(10) || reason || char(10) || connection_name), ?5) > 0)";
        let given = params![status, wanted.database, wanted.agent, wanted.since, words];
        let db = self.db();
        let total: i64 = db.query_row(
            &format!("SELECT count(*) FROM changes {filter}"),
            given,
            |r| r.get(0),
        )?;
        let mut query = db.prepare(&format!(
            "SELECT {CHANGE_COLUMNS} FROM changes {filter}
             ORDER BY created_at DESC, rowid DESC LIMIT ?6"
        ))?;
        let limit = wanted.limit.min(MOST_FOUND) as i64;
        let given = params![
            status,
            wanted.database,
            wanted.agent,
            wanted.since,
            words,
            limit
        ];
        let changes = query.query_map(given, read_change)?;
        let names = |column: &str| -> Result<Vec<String>> {
            let sql = format!("SELECT DISTINCT {column} FROM changes ORDER BY 1");
            let mut query = db.prepare(&sql)?;
            let names = query.query_map([], |r| r.get(0))?;
            Ok(names.collect::<rusqlite::Result<_>>()?)
        };
        Ok(Found {
            total: total as u64,
            changes: changes.collect::<rusqlite::Result<_>>()?,
            databases: names("connection_name")?,
            agents: names("agent")?,
        })
    }

    /// How many rows agents read from each database, and when.
    pub fn reads(&self) -> Reads {
        let sealed: Option<Vec<u8>> = self
            .db()
            .query_row("SELECT sealed FROM reads", [], |r| r.get(0))
            .ok();
        sealed
            .and_then(|s| self.vault().ok()?.open_sealed("reads", &s))
            .unwrap_or_default()
    }

    pub fn save_reads(&self, reads: &Reads) -> Result<()> {
        let sealed = self.vault()?.seal("reads", reads)?;
        self.db().execute(
            "INSERT INTO reads VALUES (1, ?1) ON CONFLICT (id) DO UPDATE SET sealed = ?1",
            [sealed],
        )?;
        Ok(())
    }

    /// Bytes on the disk: history, undo copies, and backups.
    pub fn sizes(&self) -> Sizes {
        let of = |path: &Path| fs::metadata(path).map_or(0, |m| m.len());
        let in_folder = |path: &Path| -> u64 {
            let files = fs::read_dir(path).into_iter().flatten().flatten();
            files
                .filter_map(|f| f.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        };
        let wal = self.path.with_extension("db-wal");
        Sizes {
            history: of(&self.path) + of(&wal),
            safety: in_folder(self.safety.folder()),
            backups: in_folder(&self.safety.folder().join("backups")),
        }
    }

    /// How many changes are still being previewed or decided.
    pub fn open_changes(&self) -> Result<usize> {
        let count: i64 = self.db().query_row(
            "SELECT count(*) FROM changes WHERE status IN ('RECEIVED', 'PREVIEWING', 'WAITING')",
            [],
            |r| r.get(0),
        )?;
        Ok(count as usize)
    }

    pub fn save_preview(
        &self,
        change: &Change,
        preview: &ChangeSet,
        expires_at: i64,
        target: &Target,
    ) -> Result<()> {
        let summary = preview.summary();
        let sealed = self.vault()?.seal(
            &format!("preview {}", change.id),
            &SealedPreview {
                connection_id: change.connection_id.clone(),
                statement: change.statement.clone(),
                expires_at,
                preview: preview.clone(),
                target: Some(target.clone()),
            },
        )?;
        self.db().execute(
            "UPDATE changes SET preview = ?2, summary = ?3, expires_at = ?4 WHERE id = ?1",
            params![change.id, sealed, summary, expires_at],
        )?;
        Ok(())
    }

    fn seal_applied(&self, change: &Change, applied: &ChangeSet) -> Result<Vec<u8>> {
        self.vault()?.seal(
            &format!("applied {}", change.id),
            &SealedApplied {
                connection_id: change.connection_id.clone(),
                applied: applied.clone(),
            },
        )
    }

    pub fn save_applied(&self, change: &Change, applied: &ChangeSet) -> Result<()> {
        let sealed = self.seal_applied(change, applied)?;
        let updated = self.db().execute(
            "UPDATE changes SET applied = ?2 WHERE id = ?1 AND status = 'APPLYING'",
            params![change.id, sealed],
        )?;
        if updated != 1 {
            return Err(Error::Storage(
                "The change is no longer being applied.".into(),
            ));
        }
        let copy = self
            .safety
            .save(self.vault()?, &undo_name(&change.id), &(change, applied));
        if let Err(e) = copy {
            self.tell(format!(
                "The safety copy of a change could not be saved: {e}"
            ));
        }
        Ok(())
    }

    // ---- Backups ----

    /// Seals the plain file that a connector wrote, deletes it, and remembers it.
    pub fn add_backup(&self, plain: &Path, mut backup: Backup) -> Result<Backup> {
        if backup.made.server_file.is_none() {
            let file = self.safety.backup_file(&backup.id);
            let part = file.with_extension("sealing.part");
            let sealed = (|| {
                let mut to = fs::File::create(&part)?;
                let from = std::io::BufReader::new(fs::File::open(plain)?);
                self.vault()?.seal_file(&backup.id, from, &mut to)?;
                to.sync_all()?;
                fs::rename(&part, &file)?;
                backup.size = fs::metadata(&file)?.len();
                self.safety.keep(&file)
            })();
            fs::remove_file(plain)?;
            if sealed.is_err() {
                let _ = self.safety.delete(&part);
            }
            sealed?;
        }
        self.safety
            .save(self.vault()?, &format!("backup-{}", backup.id), &backup)?;
        Ok(backup)
    }

    /// Where a connector can write a backup before it is sealed.
    pub fn plain_backup(&self, id: &str) -> Result<PathBuf> {
        private_folder(
            self.safety
                .backup_file(id)
                .parent()
                .unwrap_or(Path::new("")),
        )?;
        Ok(self.safety.backup_file(id).with_extension("part"))
    }

    pub fn open_backups(&self) -> Result<()> {
        self.safety.open_backups()
    }

    /// Newest first. One whose file is gone is not listed.
    pub fn backups(&self) -> Result<Vec<Backup>> {
        let vault = self.vault()?;
        let mut all: Vec<Backup> = self
            .safety
            .names()
            .iter()
            .filter(|name| name.starts_with("backup-"))
            .filter_map(|name| self.safety.load::<Backup>(vault, name))
            .filter(|b| b.made.server_file.is_some() || self.safety.backup_file(&b.id).exists())
            .collect();
        all.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(all)
    }

    /// Opens a sealed backup into a plain file for as long as it is needed.
    pub fn unseal_backup(&self, backup: &Backup) -> Result<PathBuf> {
        let plain = self.plain_backup(&format!("{}-open", backup.id))?;
        let from = std::io::BufReader::new(fs::File::open(self.safety.backup_file(&backup.id))?);
        let result = self
            .vault()?
            .open_file(&backup.id, from, fs::File::create(&plain)?);
        if let Err(e) = result {
            let _ = fs::remove_file(&plain);
            return Err(e);
        }
        Ok(plain)
    }

    pub fn remove_backup(&self, id: &str) -> Result<()> {
        self.safety.delete(&self.safety.backup_file(id))?;
        self.safety.remove(&format!("backup-{id}"))
    }

    /// Moves a change from one status to another in a single step. Returns
    /// false if it was not in `from`, which is what stops a double approval.
    pub fn transition(
        &self,
        id: &str,
        from: Status,
        to: Status,
        message: &str,
        finished_at: Option<i64>,
    ) -> Result<bool> {
        let updated = self.db().execute(
            "UPDATE changes SET status = ?3, message = ?4, finished_at = coalesce(?5, finished_at)
             WHERE id = ?1 AND status = ?2",
            params![id, from.as_str(), to.as_str(), message, finished_at],
        )?;
        if updated == 1 && matches!(to, Status::Undone | Status::Failed | Status::Conflict) {
            self.safety.remove(&undo_name(id))?; // nothing left to undo
        }
        Ok(updated == 1)
    }

    pub fn start_undo(&self, id: &str) -> Result<bool> {
        let updated = self.db().execute(
            "UPDATE changes SET status = 'APPLYING', undo_started = 1
             WHERE id = ?1 AND status = 'APPLIED' AND applied IS NOT NULL",
            [id],
        )?;
        Ok(updated == 1)
    }

    pub fn end_undo_refused(&self, id: &str, message: &str) -> Result<()> {
        self.db().execute(
            "UPDATE changes SET status = 'APPLIED', undo_started = 0, message = ?2
             WHERE id = ?1 AND status IN ('APPLYING', 'UNKNOWN')",
            params![id, message],
        )?;
        Ok(())
    }

    /// Ends every change that waits for a database that was edited or removed.
    pub fn cancel_waiting(&self, connection_id: &str, why: &str, now: i64) -> Result<usize> {
        Ok(self.db().execute(
            "UPDATE changes SET status = 'REJECTED', message = ?2, finished_at = ?3
             WHERE connection_id = ?1 AND status = 'WAITING'",
            params![connection_id, why, now],
        )?)
    }

    /// Returns how many changes ran out of time.
    pub fn expire(&self, now: i64) -> Result<usize> {
        Ok(self.db().execute(
            "UPDATE changes SET status = 'EXPIRED', finished_at = ?1,
               message = 'Nobody approved this in time.'
             WHERE status = 'WAITING' AND expires_at <= ?1",
            [now],
        )?)
    }

    /// Settles anything that was in progress when the app last closed.
    pub fn recover(&self, now: i64) -> Result<()> {
        self.db().execute(
            "UPDATE changes SET status = 'FAILED', finished_at = ?1,
               message = 'DBGuard closed before the preview finished. Nothing was changed.'
             WHERE status IN ('RECEIVED', 'PREVIEWING')",
            [now],
        )?;
        self.db().execute(
            "UPDATE changes SET status = 'UNKNOWN',
               message = 'DBGuard closed while saving. Check the real rows.'
             WHERE status = 'APPLYING'",
            [],
        )?;
        self.expire(now)?;
        Ok(())
    }

    /// Deletes finished history, including saved rows, and frees the space.
    /// With a time, only what ended before it.
    pub fn clear_history(&self, before: Option<i64>) -> Result<usize> {
        let removed = {
            let db = self.db();
            let removed = db.execute(
                "DELETE FROM changes WHERE status IN
                   ('BLOCKED', 'REJECTED', 'EXPIRED', 'CONFLICT', 'APPLIED', 'FAILED', 'UNDONE', 'PARTLY', 'UNVERIFIED')
                   AND (?1 IS NULL OR coalesce(finished_at, created_at) < ?1)",
                [before],
            )?;
            if removed > 0 {
                db.execute_batch("VACUUM; PRAGMA wal_checkpoint(TRUNCATE);")?;
            }
            removed
        };
        let left: HashSet<String> = {
            let db = self.db();
            let mut query = db.prepare("SELECT id FROM changes")?;
            let ids = query.query_map([], |r| r.get::<_, String>(0))?;
            ids.collect::<rusqlite::Result<_>>()?
        };
        for name in self.safety.names() {
            if name
                .strip_prefix("undo-")
                .is_some_and(|id| !left.contains(id))
            {
                self.safety.remove(&name)?;
            }
        }
        Ok(removed)
    }
}
