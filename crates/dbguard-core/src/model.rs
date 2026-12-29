//! Plain data shared by the engine, the connectors and the screens.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    effect::Migrated,
    rules::{Environment, Rules},
};

pub fn plural(n: u64, one: &str) -> String {
    let many = match one.strip_suffix('y') {
        Some(start) => format!("{start}ies"),
        None if one.ends_with('x') => format!("{one}es"),
        None => format!("{one}s"),
    };
    format!("{n} {}", if n == 1 { one } else { &many })
}

/// One database value. Numbers travel as text so that JavaScript, which cannot
/// hold every 64-bit integer, never rounds them.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(tag = "type", content = "value", rename_all = "lowercase")]
pub enum Value {
    Null,
    Int(String),
    Real(String),
    Text(String),
    Blob(Vec<u8>),
}

impl From<i64> for Value {
    fn from(n: i64) -> Self {
        Value::Int(n.to_string())
    }
}

impl From<f64> for Value {
    /// `{:?}` prints the shortest text that reads back as the same number.
    fn from(n: f64) -> Self {
        Value::Real(format!("{n:?}"))
    }
}

pub type Row = Vec<Value>;

/// One changed row. No `before` means inserted, no `after` means deleted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub struct RowChange {
    pub before: Option<Row>,
    pub after: Option<Row>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TableChange {
    pub table: String,
    /// True when the statement did not name this table, but it changed anyway.
    pub linked: bool,
    pub columns: Vec<String>,
    /// Positions of the primary key columns.
    pub key: Vec<usize>,
    /// Positions of columns filled by the clock or a sequence. Their new value
    /// may differ between the preview and the real change.
    pub set_on_apply: Vec<usize>,
    /// Position of a column that holds the whole original document. It is used
    /// to compare and restore, and is not shown.
    #[serde(default)]
    pub exact: Option<usize>,
    pub rows: Vec<RowChange>,
}

/// First and last state of one row, however many times it was touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetRow {
    pub initial: Option<Row>,
    pub last: Option<Row>,
}

impl TableChange {
    pub fn key_of(&self, row: &Row) -> Row {
        self.key.iter().map(|&i| row[i].clone()).collect()
    }

    pub fn net(&self) -> BTreeMap<Row, NetRow> {
        let mut rows: BTreeMap<Row, NetRow> = BTreeMap::new();
        for change in &self.rows {
            if let Some(before) = &change.before {
                rows.entry(self.key_of(before))
                    .or_insert_with(|| NetRow {
                        initial: Some(before.clone()),
                        last: None,
                    })
                    .last = None;
            }
            if let Some(after) = &change.after {
                rows.entry(self.key_of(after))
                    .or_insert(NetRow {
                        initial: None,
                        last: None,
                    })
                    .last = Some(after.clone());
            }
        }
        rows
    }

    /// Rows in a fixed order, without values that are only known when applied.
    fn comparable(&self) -> Vec<RowChange> {
        let mut rows = self.rows.clone();
        for after in rows.iter_mut().filter_map(|r| r.after.as_mut()) {
            for &i in &self.set_on_apply {
                after[i] = Value::Null;
            }
        }
        rows.sort();
        rows
    }

    pub fn counts(&self) -> (usize, usize, usize) {
        let (mut inserted, mut updated, mut deleted) = (0, 0, 0);
        for row in &self.rows {
            match (&row.before, &row.after) {
                (None, _) => inserted += 1,
                (Some(_), Some(_)) => updated += 1,
                (Some(_), None) => deleted += 1,
            }
        }
        (inserted, updated, deleted)
    }
}

/// Everything one statement changed, measured row by row.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChangeSet {
    pub tables: Vec<TableChange>,
    /// Measured effects that change no row, such as links that lead nowhere.
    #[serde(default)]
    pub impacts: Vec<String>,
    /// Something the user should know about how the preview was made.
    #[serde(default)]
    pub note: String,
    /// How many rows each changed table had before, where that is known.
    #[serde(default)]
    pub sizes: BTreeMap<String, u64>,
    /// Only for a change of the structure. Then `tables` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migration: Option<Migrated>,
}

impl ChangeSet {
    /// True when both describe the same effect on the same original rows.
    pub fn same_effect(&self, other: &ChangeSet) -> bool {
        let same_structure = match (&self.migration, &other.migration) {
            (None, None) => true,
            (Some(real), Some(approved)) => real.fits(approved),
            _ => false,
        };
        same_structure
            && self.impacts == other.impacts
            && self.tables.len() == other.tables.len()
            && self.tables.iter().all(|a| {
                other.tables.iter().any(|b| {
                    a.table == b.table
                        && a.columns == b.columns
                        && a.key == b.key
                        && a.set_on_apply == b.set_on_apply
                        && a.exact == b.exact
                        && a.comparable() == b.comparable()
                })
            })
    }

    /// Whether rows or columns with data are gone afterwards.
    pub fn deletes(&self) -> bool {
        self.tables.iter().any(|t| t.counts().2 > 0)
            || self.migration.as_ref().is_some_and(Migrated::is_lossy)
    }

    /// Plain-English description made only from measured counts.
    pub fn summary(&self) -> String {
        if let Some(migration) = &self.migration {
            return migration.summary();
        }
        let mut parts = Vec::new();
        for linked in [false, true] {
            for t in self.tables.iter().filter(|t| t.linked == linked) {
                let (inserted, updated, deleted) = t.counts();
                for (n, verb) in [
                    (inserted, "added to"),
                    (updated, "changed in"),
                    (deleted, "deleted from"),
                ] {
                    if n > 0 {
                        let rows = if n == 1 { "row" } else { "rows" };
                        let also = if linked { "also " } else { "" };
                        parts.push(format!("{n} {rows} will {also}be {verb} {}.", t.table));
                    }
                }
            }
        }
        parts.join(" ")
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "UPPERCASE")]
pub enum Status {
    Received,
    Blocked,
    Previewing,
    Waiting,
    Rejected,
    Expired,
    Conflict,
    Applying,
    Applied,
    Failed,
    Unknown,
    Undone,
    /// Some steps of a migration were saved, and the rest was not.
    Partly,
    /// Every step was saved, but the result is not what the preview showed.
    Unverified,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Received => "RECEIVED",
            Status::Blocked => "BLOCKED",
            Status::Previewing => "PREVIEWING",
            Status::Waiting => "WAITING",
            Status::Rejected => "REJECTED",
            Status::Expired => "EXPIRED",
            Status::Conflict => "CONFLICT",
            Status::Applying => "APPLYING",
            Status::Applied => "APPLIED",
            Status::Failed => "FAILED",
            Status::Unknown => "UNKNOWN",
            Status::Undone => "UNDONE",
            Status::Partly => "PARTLY",
            Status::Unverified => "UNVERIFIED",
        }
    }

    pub fn parse(text: &str) -> Option<Status> {
        serde_json::from_value(serde_json::Value::String(text.to_owned())).ok()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum DatabaseKind {
    Sqlite,
    Postgres,
    Mysql,
    Mariadb,
    Mongodb,
    Sqlserver,
}

/// How to reach a database. Passwords are never part of this.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Target {
    /// SQLite only.
    pub path: String,
    pub host: String,
    pub port: u16,
    pub database: String,
    pub user: String,
    /// Encrypt the connection and verify the server's certificate.
    pub tls: bool,
    /// A file with extra certificates to trust, such as the one from AWS RDS.
    pub ca_file: String,
    /// Reach the database through this SSH server, such as `me@example.com`.
    pub ssh: String,
    /// Reach the database through AWS Session Manager and this EC2 instance.
    pub aws_instance: String,
    /// Reach the database through Google's own proxy. `project:region:name` for
    /// Cloud SQL, or `projects/.../instances/...` for AlloyDB.
    pub google_instance: String,
    /// The Google instance has only a private address.
    pub private_ip: bool,
    /// Where the password comes from.
    pub auth: Auth,
    /// A named profile of the `aws` command. Empty means its default.
    pub aws_profile: String,
    /// The certificate has no usable name, so trust only `ca_file` and skip the
    /// name. Google Cloud SQL's own certificates need this.
    pub ca_only: bool,
    /// A certificate and key that prove who DBGuard is, if the server wants one.
    pub client_cert: String,
    pub client_key: String,
    /// The database's real address while `host` points at a tunnel.
    #[serde(skip)]
    pub tunnel_to: String,
    /// The online service, when its own API makes the preview copy.
    pub service: Service,
    /// The Neon project id, or `organization/branch` for PlanetScale.
    pub project: String,
    /// MongoDB only: `host` is a DNS name that lists the real servers.
    pub srv: bool,
    /// MongoDB only: the database that holds the user. Normally `admin`.
    pub auth_source: String,
    /// MongoDB only: it has no foreign keys, so the user describes the links.
    pub links: Vec<UserLink>,
}

impl Target {
    /// The address that the server's certificate belongs to.
    pub fn real_host(&self) -> &str {
        match self.tunnel_to.as_str() {
            "" => &self.host,
            real => real,
        }
    }
}

/// How DBGuard proves who it is. The last three ask the cloud's own command
/// line program for a password that works for a few minutes.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
    #[default]
    Password,
    Aws,
    Google,
    Azure,
}

/// Something to fix before previews can work.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Problem {
    pub text: String,
    /// What to run in the Terminal, if that fixes it.
    pub command: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckUp {
    pub version: String,
    /// Empty when previews can be made.
    pub problems: Vec<Problem>,
}

impl From<crate::Error> for Problem {
    /// Our own messages end with `... with: brew install x`.
    fn from(e: crate::Error) -> Self {
        let text = e.to_string();
        let parts = [" Install it with: ", " Install them with: "]
            .iter()
            .find_map(|mark| text.split_once(mark));
        match parts {
            Some((why, command)) => Self {
                text: why.to_owned(),
                command: Some(command.to_owned()),
            },
            None => Self {
                text,
                command: None,
            },
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Service {
    #[default]
    None,
    Neon,
    Supabase,
    Planetscale,
}

/// `orders.customerId` points to `customers._id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UserLink {
    pub table: String,
    pub column: String,
    pub parent: String,
    pub parent_column: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Connection {
    pub id: String,
    pub name: String,
    pub kind: DatabaseKind,
    pub target: Target,
    /// Whether agents may read rows with `SELECT`. Off unless the user says so.
    pub allow_reads: bool,
    /// Whether agents may propose changes to the structure. Off unless the user
    /// says so. Each one still needs approval.
    #[serde(default)]
    pub allow_structure: bool,
    /// What the user said this database is for. See [`Connection::environment`].
    #[serde(default)]
    pub environment: Option<Environment>,
    #[serde(default)]
    pub rules: Rules,
}

impl Connection {
    /// Whether DBGuard makes backups here. The other services make their own,
    /// and in MongoDB every change can be undone.
    pub fn can_back_up(&self) -> bool {
        self.kind != DatabaseKind::Mongodb
            && self.target.service != Service::Planetscale
            && !self.target.host.ends_with(".database.windows.net")
    }

    /// Whether DBGuard can also restore them by itself.
    pub fn can_restore(&self) -> bool {
        self.can_back_up() && self.target.service != Service::Supabase
    }

    /// Until the user says otherwise, a database on another computer counts as
    /// production.
    pub fn environment(&self) -> Environment {
        let t = &self.target;
        let through = [&t.ssh, &t.aws_instance, &t.google_instance]
            .iter()
            .any(|way| !way.is_empty());
        let here = self.kind == DatabaseKind::Sqlite
            || (!through
                && !t.srv
                && (t.host.starts_with('/')
                    || ["localhost", "127.0.0.1", "::1"].contains(&t.host.as_str())));
        match (self.environment, here) {
            (Some(said), _) => said,
            (None, true) => Environment::Local,
            (None, false) => Environment::Production,
        }
    }
}

/// A whole database as it was at one moment. DBGuard restored it once, or let
/// the server check it, before it counted as made.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Backup {
    pub id: String,
    pub connection_id: String,
    pub connection_name: String,
    pub created_at: i64,
    /// The change that it was made for.
    pub change_id: Option<String>,
    /// Bytes on the disk. 0 when the file is on the server.
    pub size: u64,
    pub made: BackedUp,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BackedUp {
    pub tables: u64,
    pub rows: u64,
    /// Where the file is, if the server keeps it itself.
    pub server_file: Option<String>,
    /// What the backup leaves out, if anything.
    pub note: String,
    /// Structure and values were compared too. If not, somebody was writing to
    /// the database meanwhile, and only the rows were counted.
    #[serde(default)]
    pub compared: bool,
}

/// What the user chose. A missing value never means less protection.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    /// Ask for Touch ID or the computer's password before the real data changes.
    pub ask_who: bool,
    /// Refuse everything that agents ask for.
    pub paused: bool,
    /// Tell the user when a change is waiting.
    pub notify: bool,
    /// Delete history and undo data after this many days.
    pub keep_days: Option<u32>,
    /// How long a change waits for a decision.
    pub approval_minutes: u32,
    /// How many backups of one database are kept.
    pub keep_backups: u32,
    /// The largest database that is copied, in GB.
    pub largest_copy: u32,
    /// Look for a new version of DBGuard once a day.
    pub check_updates: bool,
    /// The introduction was seen.
    pub welcomed: bool,
    /// Folders that the protection check looks at.
    pub projects: Vec<std::path::PathBuf>,
    /// The id of the database that each of these folders belongs to.
    pub homes: BTreeMap<std::path::PathBuf, String>,
}

impl Settings {
    /// Keeps every number within what is safe.
    pub fn clean(mut self) -> Self {
        self.approval_minutes = self.approval_minutes.clamp(1, 60);
        self.keep_backups = self.keep_backups.clamp(1, 50);
        self.largest_copy = self.largest_copy.clamp(1, 50);
        self.keep_days = self.keep_days.map(|days| days.max(1));
        self.homes
            .retain(|folder, _| self.projects.contains(folder));
        self
    }
}

impl Default for Settings {
    /// Used when saved settings are missing, so this is the careful choice.
    fn default() -> Self {
        Self {
            ask_who: true,
            paused: false,
            notify: true,
            keep_days: None,
            approval_minutes: 5,
            keep_backups: 5,
            largest_copy: 1,
            check_updates: true,
            welcomed: false,
            projects: Vec::new(),
            homes: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Change {
    pub id: String,
    pub connection_id: String,
    pub connection_name: String,
    pub agent: String,
    pub reason: String,
    pub statement: String,
    pub status: Status,
    pub message: String,
    pub created_at: i64,
    pub expires_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub undo_started: bool,
    pub summary: String,
    pub preview: Option<ChangeSet>,
    /// The address that the preview was made for.
    #[serde(skip)]
    pub previewed: Option<Target>,
    /// What was really changed. Undo is built from this.
    #[serde(skip)]
    pub applied: Option<ChangeSet>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub name: String,
    pub data_type: String,
    pub nullable: bool,
    pub primary_key: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Link {
    pub columns: Vec<String>,
    pub references_table: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Table {
    pub name: String,
    pub columns: Vec<Column>,
    pub links: Vec<Link>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Row>,
    /// True when more rows matched than were returned.
    pub truncated: bool,
}
