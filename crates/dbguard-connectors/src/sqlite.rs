//! SQLite connector.
//!
//! Changes are measured with temporary triggers. These live in this
//! connection's private temp database, never in the user's file, and they also
//! fire for rows changed by foreign keys.

use std::{
    collections::HashSet,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    time::Duration,
};

use crate::backup::{Contents, Counts, verify};
use async_trait::async_trait;
use dbguard_core::{
    Error, Result,
    check::{Checked, Dialect, Kind, check},
    connector::{ApprovedChange, Capabilities, Connector, RealState, SaveUndo},
    effect::Migrated,
    migration::{Bundle, Migration},
    model::{BackedUp, ChangeSet, Column, Link, Row, RowChange, Rows, Table, TableChange, Value},
};
use rusqlite::{
    Connection as Db, ErrorCode, OpenFlags, backup::Backup, params_from_iter, types::ValueRef,
};

use crate::migrate::{self, Session, Texts};

pub const COPY_PREFIX: &str = "dbguard-copy-";
pub const MAX_CHANGED_ROWS: i64 = 10_000;

#[derive(Clone)]
pub struct Sqlite {
    path: PathBuf,
    copies: PathBuf,
}

struct TableInfo {
    name: String,
    columns: Vec<Column>,
    key: Vec<usize>,
    generated: Vec<bool>,
    /// Columns whose default value comes from the clock.
    clock_defaults: Vec<usize>,
    links: Vec<Link>,
}

struct Open<'a>(&'a mut Db);

impl Open<'_> {
    fn rows_now(&self, sql: &str) -> Result<Texts> {
        let mut query = self.0.prepare(sql).sql()?;
        let count = query.column_count();
        let mut found = query.query([]).sql()?;
        let mut rows = Vec::new();
        while let Some(row) = found.next().sql()? {
            let mut texts = Vec::new();
            for i in 0..count {
                texts.push(match read_value(row.get_ref(i).sql()?)? {
                    Value::Null => None,
                    Value::Int(t) | Value::Real(t) | Value::Text(t) => Some(t),
                    Value::Blob(bytes) => Some(format!("{bytes:?}")),
                });
            }
            rows.push(texts);
        }
        Ok(rows)
    }

    fn run_now(&self, sql: &str) -> Result<u64> {
        let before: i64 = self
            .0
            .query_row("SELECT total_changes()", [], |r| r.get(0))
            .sql()?;
        // `execute` refuses text that holds more than one statement.
        let direct = self.0.execute(sql, []).sql()?;
        let after: i64 = self
            .0
            .query_row("SELECT total_changes()", [], |r| r.get(0))
            .sql()?;
        // Changes of the structure leave the old number behind.
        Ok(if after == before { 0 } else { direct as u64 })
    }
}

impl Session for Open<'_> {
    fn dialect(&self) -> Dialect {
        Dialect::Sqlite
    }
    fn rows(&mut self, sql: &str) -> impl Future<Output = Result<Texts>> + Send {
        std::future::ready(self.rows_now(sql))
    }
    fn run(&mut self, sql: &str) -> impl Future<Output = Result<u64>> + Send {
        std::future::ready(self.run_now(sql))
    }
}

/// Nothing in here really waits, because SQLite calls block.
fn wait<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Handle::current().block_on(work)
}

fn db_error(e: rusqlite::Error) -> Error {
    match e.sqlite_error_code() {
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Error::Database(
            "Another program is using this database right now. Nothing was changed. Try again."
                .into(),
        ),
        _ => Error::Database(e.to_string()),
    }
}

/// Turns SQLite errors into DBGuard errors.
trait Sql<T> {
    fn sql(self) -> Result<T>;
}
impl<T> Sql<T> for rusqlite::Result<T> {
    fn sql(self) -> Result<T> {
        self.map_err(db_error)
    }
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn read_value(value: ValueRef) -> Result<Value> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(n) => n.into(),
        ValueRef::Real(n) => n.into(),
        ValueRef::Text(bytes) => Value::Text(
            std::str::from_utf8(bytes)
                .map_err(|_| Error::Blocked("A text value is not valid UTF-8.".into()))?
                .to_owned(),
        ),
        ValueRef::Blob(bytes) => Value::Blob(bytes.to_vec()),
    })
}

fn to_sql(value: &Value) -> Result<rusqlite::types::Value> {
    use rusqlite::types::Value as Sql;
    let bad = |e: String| Error::Storage(format!("A saved number could not be read: {e}"));
    Ok(match value {
        Value::Null => Sql::Null,
        Value::Int(n) => Sql::Integer(
            n.parse()
                .map_err(|e: std::num::ParseIntError| bad(e.to_string()))?,
        ),
        Value::Real(n) => Sql::Real(
            n.parse()
                .map_err(|e: std::num::ParseFloatError| bad(e.to_string()))?,
        ),
        Value::Text(text) => Sql::Text(text.clone()),
        Value::Blob(bytes) => Sql::Blob(bytes.clone()),
    })
}

fn read_row(row: &rusqlite::Row, from: usize, count: usize) -> Result<Row> {
    (from..from + count)
        .map(|i| read_value(row.get_ref(i).sql()?))
        .collect()
}

/// Copies a whole database into a new file, as it is at one moment, while other
/// programs keep using it.
pub fn copy(real: &Db, file: &Path) -> Result<Db> {
    let mut copy = Db::open(file).sql()?;
    Backup::new(real, &mut copy)
        .and_then(|b| b.run_to_completion(1000, Duration::from_millis(1), None))
        .sql()?;
    Ok(copy)
}

impl Sqlite {
    pub fn new(path: impl Into<PathBuf>, copies: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            copies: copies.into(),
        }
    }

    /// SQLite calls block, so they run on a thread made for waiting.
    async fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(Sqlite) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || work(this))
            .await
            .map_err(|e| Error::Unknown(format!("DBGuard stopped unexpectedly: {e}")))?
    }

    /// Without the "create" flag, a wrong path is an error, not a new file.
    fn open(&self, access: OpenFlags) -> Result<Db> {
        let db = Db::open_with_flags(&self.path, access | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .map_err(|e| Error::Database(format!("Cannot open {}: {e}", self.path.display())))?;
        prepare(&db)?;
        Ok(db)
    }

    fn preview_now(&self, change: &Checked) -> Result<ChangeSet> {
        let mut real = self.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let size: i64 = real
            .query_row(
                "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
                [],
                |r| r.get(0),
            )
            .sql()?;
        if !crate::space::fits(size) {
            return Err(crate::space::too_big("This database is", size));
        }

        crate::space::check(&self.copies, size as u64, 2)?;
        let known = match change.migration() {
            Some(migration) => Some(wait(migrate::prepare(&mut Open(&mut real), migration))?),
            None => None,
        };
        std::fs::create_dir_all(&self.copies)?;
        // Deleted when `folder` goes out of scope, even if `?` returns early.
        let folder = tempfile::TempDir::with_prefix_in(COPY_PREFIX, &self.copies)?;
        let result = (|| {
            let mut copy = copy(&real, &folder.path().join("copy.db"))?;
            prepare(&copy)?;
            if let (Some(migration), Some(known)) = (change.migration(), &known) {
                begin(&copy, migration)?;
                let done = migrate_now(&mut copy, migration, |db| {
                    wait(migrate::measure(db, migration, None))
                })?;
                copy.execute_batch("COMMIT").sql()?;
                return Ok(migrated(wait(migrate::finish_preview(
                    &mut Open(&mut copy),
                    done,
                    known,
                    known,
                ))));
            }
            copy.execute_batch("BEGIN IMMEDIATE").sql()?;
            let measured = measure(&copy, change)?;
            // Committing here also tests the rules SQLite checks only at the end.
            copy.execute_batch("COMMIT").sql()?;
            Ok(measured)
        })();
        folder.close()?;
        result
    }

    fn apply_now(&self, change: &ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        let mut real = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if let (Some(migration), Some(approved)) =
            (change.checked().migration(), &change.preview().migration)
        {
            begin(&real, migration)?;
            let done = migrate_now(&mut real, migration, |db| {
                wait(migrate::apply(db, migration, approved))
            })?;
            save_undo(&migrated(done))?;
            return commit(&real);
        }
        real.execute_batch("BEGIN IMMEDIATE").sql()?;
        // Returning early closes the connection, which rolls everything back.
        let applied = measure(&real, change.checked())?;
        if !applied.same_effect(change.preview()) {
            return Err(Error::Conflict(
                "The data changed after the preview, so nothing was saved. \
                 Ask the agent to send the change again."
                    .into(),
            ));
        }
        save_undo(&applied)?;
        commit(&real)
    }

    fn undo_now(&self, applied: &ChangeSet) -> Result<()> {
        let refuse = |why: String| Err(Error::Conflict(format!("Undo was refused. {why}")));
        let mut real = self.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
        if let Some(done) = &applied.migration {
            real.execute_batch("BEGIN IMMEDIATE").sql()?;
            wait(migrate::undo(&mut Open(&mut real), done))?;
            return commit(&real);
        }
        // With foreign keys on, putting rows back could delete or change others.
        // They are checked by hand before saving instead.
        real.execute_batch("PRAGMA foreign_keys = OFF; BEGIN IMMEDIATE")
            .sql()?;
        let broken_before = broken_links(&real)?;

        for table in &applied.tables {
            let info = table_info(&real, &table.table)?;
            if info.columns.iter().map(|c| &c.name).ne(&table.columns) {
                return refuse(format!("The columns of {} have changed.", table.table));
            }
            if let Some(trigger) = triggers(&real, &table.table)?.first() {
                return refuse(format!("{} now has a trigger, {trigger}.", table.table));
            }
        }
        for table in &applied.tables {
            for (key, row) in table.net() {
                if find_row(&real, table, &key)? != row.last {
                    return refuse(format!("Newer edits were made in {}.", table.table));
                }
            }
        }
        for table in &applied.tables {
            let info = table_info(&real, &table.table)?;
            let net = table.net();
            for (key, _) in net.iter().filter(|(_, row)| row.last.is_some()) {
                let sql = format!(
                    "DELETE FROM main.{} WHERE {}",
                    quote(&table.table),
                    key_filter(table)
                );
                real.execute(&sql, params_from_iter(sql_values(key)?))
                    .sql()?;
            }
            let writable: Vec<usize> = (0..table.columns.len())
                .filter(|&i| !info.generated[i])
                .collect();
            let names: Vec<_> = writable.iter().map(|&i| quote(&table.columns[i])).collect();
            let insert = format!(
                "INSERT INTO main.{} ({}) VALUES ({})",
                quote(&table.table),
                names.join(", "),
                vec!["?"; names.len()].join(", ")
            );
            for (key, row) in &net {
                let Some(initial) = &row.initial else {
                    continue;
                };
                let values: Row = writable.iter().map(|&i| initial[i].clone()).collect();
                if let Err(e) = real.execute(&insert, params_from_iter(sql_values(&values)?)) {
                    return refuse(format!("A row in {} no longer fits: {e}.", table.table));
                }
                if find_row(&real, table, key)?.as_ref() != Some(initial) {
                    return refuse(format!(
                        "A row in {} could not be restored exactly.",
                        table.table
                    ));
                }
            }
        }
        if broken_links(&real)? > broken_before {
            return refuse("Newer rows depend on this data.".into());
        }
        commit(&real)
    }
}

fn migrated(done: Migrated) -> ChangeSet {
    ChangeSet {
        migration: Some(done),
        ..ChangeSet::default()
    }
}

/// SQLite ignores this setting inside a transaction, so it comes first.
fn begin(db: &Db, migration: &Migration) -> Result<()> {
    if migration.links_off {
        db.execute_batch("PRAGMA foreign_keys = OFF").sql()?;
    }
    db.execute_batch("BEGIN IMMEDIATE").sql()
}

/// While links are off, nothing else would notice a broken one.
fn migrate_now(
    db: &mut Db,
    migration: &Migration,
    work: impl FnOnce(&mut Open) -> Result<Migrated>,
) -> Result<Migrated> {
    let before = broken_links(db)?;
    let done = work(&mut Open(db))?;
    if migration.links_off && broken_links(db)? > before {
        return Err(Error::Blocked(
            "This leaves rows that point to rows that no longer exist.".into(),
        ));
    }
    Ok(done)
}

fn prepare(db: &Db) -> Result<()> {
    db.busy_timeout(Duration::from_secs(5)).sql()?;
    // Recursive triggers make SQLite report rows removed by a REPLACE rule.
    db.execute_batch(
        "PRAGMA foreign_keys = ON; PRAGMA recursive_triggers = ON; PRAGMA temp_store = MEMORY;",
    )
    .sql()
}

fn commit(db: &Db) -> Result<()> {
    let Err(e) = db.execute_batch("COMMIT") else {
        return Ok(());
    };
    // If SQLite can still roll back, the change was definitely not saved.
    if !db.is_autocommit() && db.execute_batch("ROLLBACK").is_ok() {
        return Err(db_error(e));
    }
    Err(Error::Unknown(format!("Saving was interrupted: {e}")))
}

fn sql_values(row: &Row) -> Result<Vec<rusqlite::types::Value>> {
    row.iter().map(to_sql).collect()
}

fn key_filter(table: &TableChange) -> String {
    let parts: Vec<_> = table
        .key
        .iter()
        .map(|&i| format!("{} IS ?", quote(&table.columns[i])))
        .collect();
    parts.join(" AND ")
}

fn find_row(db: &Db, table: &TableChange, key: &Row) -> Result<Option<Row>> {
    let names: Vec<_> = table.columns.iter().map(|c| quote(c)).collect();
    let mut query = db
        .prepare_cached(&format!(
            "SELECT {} FROM main.{} WHERE {}",
            names.join(", "),
            quote(&table.table),
            key_filter(table)
        ))
        .sql()?;
    let mut rows = query.query(params_from_iter(sql_values(key)?)).sql()?;
    match rows.next().sql()? {
        Some(row) => Ok(Some(read_row(row, 0, table.columns.len())?)),
        None => Ok(None),
    }
}

fn broken_links(db: &Db) -> Result<i64> {
    db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
        r.get(0)
    })
    .sql()
}

fn strings(db: &Db, sql: &str, param: &[&str]) -> Result<Vec<String>> {
    let mut query = db.prepare(sql).sql()?;
    let rows = query
        .query_map(params_from_iter(param), |r| r.get(0))
        .sql()?;
    rows.collect::<rusqlite::Result<_>>().sql()
}

fn table_names(db: &Db) -> Result<Vec<String>> {
    strings(
        db,
        r"SELECT name FROM pragma_table_list
          WHERE schema = 'main' AND type = 'table' AND name NOT LIKE 'sqlite\_%' ESCAPE '\'
          ORDER BY name",
        &[],
    )
}

fn triggers(db: &Db, table: &str) -> Result<Vec<String>> {
    strings(
        db,
        "SELECT name FROM main.sqlite_schema
         WHERE type = 'trigger' AND tbl_name = ?1 COLLATE NOCASE",
        &[table],
    )
}

fn table_info(db: &Db, name: &str) -> Result<TableInfo> {
    let mut columns = Vec::new();
    let mut key = Vec::new();
    let mut generated = Vec::new();
    let mut clock_defaults = Vec::new();
    let mut query = db
        .prepare("SELECT name, type, \"notnull\", dflt_value, pk, hidden FROM pragma_table_xinfo(?1, 'main')")
        .sql()?;
    let mut rows = query.query([name]).sql()?;
    while let Some(row) = rows.next().sql()? {
        let i = columns.len();
        let position: i64 = row.get(4).sql()?;
        if position > 0 {
            key.push((position, i));
        }
        let default = row.get::<_, Option<String>>(3).sql()?.unwrap_or_default();
        let default = default.to_lowercase();
        if default.contains("current_")
            || default.contains("now")
            || default.contains("unixepoch()")
        {
            clock_defaults.push(i);
        }
        generated.push(row.get::<_, i64>(5).sql()? != 0);
        columns.push(Column {
            name: row.get(0).sql()?,
            data_type: row.get(1).sql()?,
            nullable: !row.get::<_, bool>(2).sql()?,
            primary_key: position > 0,
        });
    }
    key.sort();

    let mut query = db
        .prepare("SELECT id, \"table\", \"from\" FROM pragma_foreign_key_list(?1, 'main') ORDER BY id, seq")
        .sql()?;
    let mut rows = query.query([name]).sql()?;
    let mut links: Vec<(i64, Link)> = Vec::new();
    while let Some(row) = rows.next().sql()? {
        let id: i64 = row.get(0).sql()?;
        let column: String = row.get(2).sql()?;
        match links.last_mut() {
            Some((last, link)) if *last == id => link.columns.push(column),
            _ => links.push((
                id,
                Link {
                    columns: vec![column],
                    references_table: row.get(1).sql()?,
                },
            )),
        }
    }
    Ok(TableInfo {
        name: name.to_owned(),
        columns,
        key: key.into_iter().map(|(_, i)| i).collect(),
        generated,
        clock_defaults,
        links: links.into_iter().map(|(_, link)| link).collect(),
    })
}

/// The target table, then every table that points to it, directly or not.
fn target_and_linked(db: &Db, target: &str) -> Result<Vec<TableInfo>> {
    let target = target.strip_prefix("main.").unwrap_or(target);
    let mut all = Vec::new();
    for name in table_names(db)? {
        all.push(table_info(db, &name)?);
    }
    let Some(start) = all.iter().position(|t| t.name.eq_ignore_ascii_case(target)) else {
        return Err(Error::Blocked(format!(
            "There is no normal table called {target}. Views and virtual tables cannot be changed."
        )));
    };
    let mut found = vec![all.swap_remove(start)];
    let mut seen = HashSet::from([found[0].name.to_lowercase()]);
    let mut next = 0;
    while next < found.len() {
        let parent = found[next].name.clone();
        let (children, rest): (Vec<_>, Vec<_>) = all.into_iter().partition(|t| {
            t.links
                .iter()
                .any(|l| l.references_table.eq_ignore_ascii_case(&parent))
        });
        all = rest;
        for child in children {
            if seen.insert(child.name.to_lowercase()) {
                found.push(child);
            }
        }
        next += 1;
    }
    Ok(found)
}

/// Runs the statement inside the caller's transaction and returns every row it
/// changed. The preview and the real change both use this, so they can be
/// compared exactly.
fn measure(db: &Db, change: &Checked) -> Result<ChangeSet> {
    let target = change
        .table()
        .ok_or_else(|| Error::Blocked("DBGuard could not tell which table this changes.".into()))?;
    let tables = target_and_linked(db, &target)?;
    for table in &tables {
        if let Some(name) = triggers(db, &table.name)?.first() {
            return Err(Error::Blocked(format!(
                "The table {} has a trigger, {name}, which could do hidden work.",
                table.name
            )));
        }
    }
    if tables[0].key.is_empty() {
        return Err(Error::Blocked(format!(
            "The table {} has no primary key, so its rows cannot be tracked safely.",
            tables[0].name
        )));
    }

    for (i, table) in tables.iter().enumerate() {
        install_log(db, i, table)?;
    }
    let mut statement = db.prepare(change.sql()).sql()?;
    if statement.readonly() {
        return Err(Error::Blocked(
            "This statement does not change data.".into(),
        ));
    }
    statement.execute([]).sql()?;
    drop(statement);

    let mut result = ChangeSet::default();
    for (i, table) in tables.iter().enumerate() {
        let mut rows = read_log(db, i, table)?;
        rows.retain(|r| r.before != r.after);
        remove_log(db, i)?;
        if rows.is_empty() {
            continue;
        }
        if table.key.is_empty() {
            return Err(Error::Blocked(format!(
                "This also changes {}, which has no primary key.",
                table.name
            )));
        }
        let mut set_on_apply = Vec::new();
        if i == 0 {
            if change.kind() == Kind::Insert {
                set_on_apply.extend(&table.clock_defaults);
            }
            set_on_apply.extend(table.columns.iter().enumerate().filter_map(|(c, column)| {
                change
                    .clock_columns()
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(&column.name))
                    .then_some(c)
            }));
            set_on_apply.sort_unstable();
            set_on_apply.dedup();
            if set_on_apply.iter().any(|c| table.key.contains(c)) {
                return Err(Error::Blocked(
                    "A primary key cannot come from the clock.".into(),
                ));
            }
        }
        result.tables.push(TableChange {
            exact: None,
            table: table.name.clone(),
            linked: i > 0,
            columns: table.columns.iter().map(|c| c.name.clone()).collect(),
            key: table.key.clone(),
            set_on_apply,
            rows,
        });
    }
    Ok(result)
}

const EVENTS: [(&str, bool, bool); 3] = [
    ("INSERT", false, true),
    ("UPDATE", true, true),
    ("DELETE", true, false),
];

/// Columns without a type, so SQLite stores each value exactly as it was.
fn install_log(db: &Db, i: usize, table: &TableInfo) -> Result<()> {
    let n = table.columns.len();
    let columns: Vec<String> = (0..n)
        .map(|c| format!("o{c}"))
        .chain((0..n).map(|c| format!("n{c}")))
        .collect();
    let mut sql = format!(
        "CREATE TEMP TABLE dbguard_log_{i} (seq INTEGER PRIMARY KEY, op, {});",
        columns.join(", ")
    );
    for (event, old, new) in EVENTS {
        let side = |present: bool, prefix: &str| -> Vec<String> {
            table
                .columns
                .iter()
                .map(|c| {
                    if present {
                        format!("{prefix}.{}", quote(&c.name))
                    } else {
                        "NULL".into()
                    }
                })
                .collect()
        };
        let values = [side(old, "OLD"), side(new, "NEW")].concat().join(", ");
        sql += &format!(
            "CREATE TEMP TRIGGER dbguard_{event}_{i} AFTER {event} ON main.{} BEGIN
               INSERT INTO dbguard_log_{i} (op, {}) VALUES ('{event}', {values});
             END;",
            quote(&table.name),
            columns.join(", ")
        );
    }
    db.execute_batch(&sql).sql()
}

fn read_log(db: &Db, i: usize, table: &TableInfo) -> Result<Vec<RowChange>> {
    let n = table.columns.len();
    let total: i64 = db
        .query_row(
            &format!("SELECT count(*) FROM temp.dbguard_log_{i}"),
            [],
            |r| r.get(0),
        )
        .sql()?;
    if total > MAX_CHANGED_ROWS {
        return Err(Error::Blocked(format!(
            "This changes {total} rows in {}. The limit is {MAX_CHANGED_ROWS}, so split it up.",
            table.name
        )));
    }
    let mut query = db
        .prepare(&format!("SELECT * FROM temp.dbguard_log_{i} ORDER BY seq"))
        .sql()?;
    let mut rows = query.query([]).sql()?;
    let mut changes = Vec::new();
    while let Some(row) = rows.next().sql()? {
        let event: String = row.get(1).sql()?;
        changes.push(RowChange {
            before: (event != "INSERT")
                .then(|| read_row(row, 2, n))
                .transpose()?,
            after: (event != "DELETE")
                .then(|| read_row(row, 2 + n, n))
                .transpose()?,
        });
    }
    Ok(changes)
}

fn remove_log(db: &Db, i: usize) -> Result<()> {
    let drops: String = EVENTS
        .iter()
        .map(|(event, ..)| format!("DROP TRIGGER temp.dbguard_{event}_{i};"))
        .collect();
    db.execute_batch(&format!("{drops} DROP TABLE temp.dbguard_log_{i};"))
        .sql()
}

#[async_trait]
impl Connector for Sqlite {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            undo: true,
            linked_impact: true,
            copy_method: "SQLite backup",
        }
    }

    fn check(&self, statement: &str) -> Result<Checked> {
        check(statement, Dialect::Sqlite)
    }

    async fn test(&self) -> Result<String> {
        self.run(|this| {
            let db = this.open(OpenFlags::SQLITE_OPEN_READ_WRITE)?;
            // Reading the schema fails if the file is not a SQLite database.
            table_names(&db)?;
            Ok(format!("SQLite {}", rusqlite::version()))
        })
        .await
    }

    async fn pending(&self, bundle: Bundle) -> Result<Bundle> {
        self.run(|this| {
            let mut db = this.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            wait(migrate::pending(&mut Open(&mut db), bundle))
        })
        .await
    }

    async fn back_up(&self, file: &Path) -> Result<BackedUp> {
        let file = file.to_owned();
        self.run(move |this| {
            let real = this.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let size: i64 = real
                .query_row(
                    "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
                    [],
                    |r| r.get(0),
                )
                .sql()?;
            // The plain file and the sealed one.
            crate::space::check(&file, size as u64, 2)?;
            let before = count_rows(&real)?;
            let copy = copy(&real, &file)?;
            // One plain file, without a second one for recent changes.
            copy.query_row("PRAGMA journal_mode = DELETE", [], |_| Ok(()))
                .sql()?;
            copy.close().map_err(|(_, e)| db_error(e))?;
            let made = Sqlite::new(&file, "").open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let state: String = made
                .query_row("PRAGMA integrity_check(1)", [], |r| r.get(0))
                .sql()?;
            if state != "ok" {
                return Err(Error::Database(format!("The backup is damaged: {state}")));
            }
            verify(&before, &count_rows(&real)?, &count_rows(&made)?)
        })
        .await
    }

    async fn restore(&self, _: &BackedUp, file: &Path, name: &str) -> Result<String> {
        let part = |p: Option<&std::ffi::OsStr>| p.map(|p| p.to_string_lossy().into_owned());
        let stem = part(self.path.file_stem()).unwrap_or_default();
        let ending = part(self.path.extension()).unwrap_or_else(|| "db".into());
        let to = self.path.with_file_name(format!("{stem}-{name}.{ending}"));
        let file = file.to_owned();
        self.run(move |_| {
            let mut new = std::fs::File::create_new(&to)?; // never over a file
            std::io::copy(&mut std::fs::File::open(&file)?, &mut new)?;
            new.sync_all()?;
            Ok(to.to_string_lossy().into_owned())
        })
        .await
    }

    async fn read_schema(&self) -> Result<Vec<Table>> {
        self.run(|this| {
            let db = this.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            table_names(&db)?
                .iter()
                .map(|name| {
                    let info = table_info(&db, name)?;
                    Ok(Table {
                        name: info.name,
                        columns: info.columns,
                        links: info.links,
                    })
                })
                .collect()
        })
        .await
    }

    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows> {
        let query = query.clone();
        self.run(move |this| {
            if query.kind() != Kind::Select {
                return Err(Error::Blocked("Only SELECT can read rows.".into()));
            }
            let db = this.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let mut statement = db.prepare(query.sql()).sql()?;
            if !statement.readonly() {
                return Err(Error::Blocked("This statement could change data.".into()));
            }
            let columns: Vec<String> = statement.column_names().map(str::to_owned).collect();
            let mut found = statement.query([]).sql()?;
            let mut rows = Vec::new();
            while let Some(row) = found.next().sql()? {
                if rows.len() == limit {
                    return Ok(Rows {
                        columns,
                        rows,
                        truncated: true,
                    });
                }
                rows.push(read_row(row, 0, columns.len())?);
            }
            Ok(Rows {
                columns,
                rows,
                truncated: false,
            })
        })
        .await
    }

    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        let change = change.clone();
        self.run(move |this| this.preview_now(&change)).await
    }

    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        self.run(move |this| this.apply_now(&change, save_undo))
            .await
    }

    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        let applied = applied.clone();
        self.run(move |this| this.undo_now(&applied)).await
    }

    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        let applied = applied.clone();
        self.run(move |this| {
            let mut db = this.open(OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            if let Some(done) = &applied.migration {
                return wait(migrate::real_state(&mut Open(&mut db), done));
            }
            let (mut before, mut after) = (true, true);
            for table in &applied.tables {
                for (key, row) in table.net() {
                    let real = find_row(&db, table, &key)?;
                    before &= real == row.initial;
                    after &= real == row.last;
                }
            }
            Ok(match (before, after) {
                (true, false) => RealState::Before,
                (false, true) => RealState::After,
                _ => RealState::Neither,
            })
        })
        .await
    }

    async fn remove_leftovers(&self) -> Result<()> {
        remove_copies(&self.copies)
    }
}

fn count_rows(db: &Db) -> Result<Counts> {
    table_names(db)?
        .into_iter()
        .map(|table| {
            let mut contents = Contents::default();
            // The order of the rows does not matter, so their hashes are added up.
            let mut sum = 0_u64;
            let mut query = db
                .prepare(&format!("SELECT * FROM {}", quote(&table)))
                .sql()?;
            let columns = query.column_count();
            let mut rows = query.query([]).sql()?;
            while let Some(row) = rows.next().sql()? {
                let mut hash = DefaultHasher::new();
                for i in 0..columns {
                    let value = row.get_ref(i).sql()?;
                    value.data_type().to_string().hash(&mut hash);
                    match value {
                        ValueRef::Null => {}
                        ValueRef::Integer(n) => n.hash(&mut hash),
                        ValueRef::Real(n) => n.to_bits().hash(&mut hash),
                        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => bytes.hash(&mut hash),
                    }
                }
                sum = sum.wrapping_add(hash.finish());
                contents.rows += 1;
            }
            let made: String = db
                .query_row(
                    "SELECT group_concat(coalesce(sql, name), ';')
                     FROM (SELECT * FROM sqlite_master WHERE tbl_name = ?1 ORDER BY type, name)",
                    [&table],
                    |r| r.get(0),
                )
                .sql()?;
            contents.print = format!("{made} {sum:x}");
            Ok((table, contents))
        })
        .collect()
}

/// Deletes only folders DBGuard created, recognised by their name.
pub fn remove_copies(folder: &Path) -> Result<()> {
    crate::postgres::stop_leftover_servers(folder);
    let entries = match std::fs::read_dir(folder) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    };
    for entry in entries {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with(COPY_PREFIX)
            && !crate::server::is_in_use(&entry.path())
        {
            std::fs::remove_dir_all(entry.path())?;
        }
    }
    Ok(())
}
