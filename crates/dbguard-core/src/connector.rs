//! The shape every database connector has.

use std::path::Path;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{
    Error, Result,
    check::Checked,
    migration::Bundle,
    model::{BackedUp, ChangeSet, Connection, Problem, Rows, Table},
};

/// A change the user approved. The fields are private and only the engine's
/// approval code can build one, so the compiler rejects any other path to
/// [`Connector::apply`].
#[derive(Debug)]
pub struct ApprovedChange {
    checked: Checked,
    preview: ChangeSet,
}

impl ApprovedChange {
    pub(crate) fn new(checked: Checked, preview: ChangeSet) -> Self {
        Self { checked, preview }
    }
    pub fn checked(&self) -> &Checked {
        &self.checked
    }
    pub fn preview(&self) -> &ChangeSet {
        &self.preview
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Capabilities {
    pub undo: bool,
    pub linked_impact: bool,
    pub copy_method: &'static str,
}

/// Which side of a change the real rows are on now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RealState {
    Before,
    After,
    Neither,
}

/// Saves the original rows. Connectors must call this before they commit.
pub type SaveUndo = Box<dyn FnOnce(&ChangeSet) -> Result<()> + Send>;

#[async_trait]
pub trait Connector: Send + Sync {
    fn capabilities(&self) -> Capabilities;
    fn check(&self, statement: &str) -> Result<Checked>;
    /// Connects and returns the server version.
    async fn test(&self) -> Result<String>;
    /// What still has to be fixed before previews can work, in plain words.
    async fn problems(&self) -> Result<Vec<Problem>> {
        Ok(Vec::new())
    }
    /// The files of `bundle` that the database does not have yet.
    async fn pending(&self, _bundle: Bundle) -> Result<Bundle> {
        Err(Error::Blocked(
            "This kind of database has no migration files.".into(),
        ))
    }
    /// Writes the whole database to `file`, and proves that it can be read back.
    async fn back_up(&self, _file: &Path) -> Result<BackedUp> {
        Err(Error::Blocked(
            "DBGuard cannot back up this kind of database.".into(),
        ))
    }
    /// Restores a backup next to the real database, never over it. Returns the
    /// name of the new database or file.
    async fn restore(&self, _backup: &BackedUp, _file: &Path, _name: &str) -> Result<String> {
        Err(Error::Blocked(
            "DBGuard cannot restore this kind of database.".into(),
        ))
    }
    /// Erases a backup that the server keeps.
    async fn erase_backup(&self, _backup: &BackedUp) -> Result<()> {
        Ok(())
    }
    async fn read_schema(&self) -> Result<Vec<Table>>;
    /// Runs a checked `SELECT` in read-only mode.
    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows>;
    /// Makes a copy, runs the change there, measures it and removes the copy.
    async fn preview(&self, change: &Checked) -> Result<ChangeSet>;
    /// Runs the change, and commits only if its effect equals the preview.
    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()>;
    /// Restores the original rows, or refuses if any of them changed since.
    async fn undo(&self, applied: &ChangeSet) -> Result<()>;
    /// Used after a lost connection, to find out what really happened.
    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState>;
    /// Removes copies left behind by a crash.
    async fn remove_leftovers(&self) -> Result<()>;
}

/// What the keychain holds for one connection. It has no `Debug`, so it cannot
/// be printed by accident.
#[derive(Clone, Default, Deserialize)]
pub struct Login {
    pub password: Option<String>,
    /// The API key of an online service, used to make and delete copies.
    pub token: Option<String>,
}

pub trait ConnectorFactory: Send + Sync {
    fn open(&self, connection: &Connection, login: Login) -> Result<Box<dyn Connector>>;
}

/// Where passwords live. The app uses the system keychain.
pub trait Secrets: Send + Sync {
    fn get(&self, connection_id: &str) -> Result<Option<String>>;
    fn set(&self, connection_id: &str, password: &str) -> Result<()>;
    fn remove(&self, connection_id: &str) -> Result<()>;
}
