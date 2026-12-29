//! SQL Server and Azure SQL.
//!
//! There is no SQL Server for the Mac, so the copy is a second database on the
//! same server: a copy-only backup that is restored under a new name, or
//! `CREATE DATABASE ... AS COPY OF` on Azure. The copy is dropped afterwards
//! and the backup file is erased.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    time::Duration,
};

use crate::backup::{Contents, Counts, verify};
use async_trait::async_trait;
use dbguard_core::{
    Error, Result,
    check::{Checked, Dialect, Kind, check},
    connector::{ApprovedChange, Capabilities, Connector, RealState, SaveUndo},
    migration::Bundle,
    model::{
        Auth, BackedUp, ChangeSet, Column, Link, Problem, Row, RowChange, Rows, Table, TableChange,
        Target, Value,
    },
};
use std::path::Path;
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, Query};
use tokio::net::TcpStream;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};
use uuid::Uuid;

use crate::migrate::{self, Session, Texts};
use crate::{
    branches::report_removal,
    postgres::is_local,
    space::{fits, too_big},
    sqlite::MAX_CHANGED_ROWS,
};

type Db = Client<Compat<TcpStream>>;
type Found = BTreeMap<Row, Row>;

/// SQL Server accepts at most 2100 parameters in one statement.
const PARAMS: usize = 2000;
/// And at most 1000 rows in one `VALUES` list.
const VALUES: usize = 1000;

/// The same settings for the preview and the real change.
const SESSION: &str = "SET ANSI_NULLS, QUOTED_IDENTIFIER, ANSI_PADDING, ANSI_WARNINGS, ARITHABORT,
      CONCAT_NULL_YIELDS_NULL, XACT_ABORT ON;
    SET NUMERIC_ROUNDABORT, IMPLICIT_TRANSACTIONS, NOCOUNT OFF;
    SET LANGUAGE us_english; SET DATEFORMAT ymd; SET LOCK_TIMEOUT 5000;
    SET TRANSACTION ISOLATION LEVEL SERIALIZABLE;";

pub struct SqlServer {
    target: Target,
    password: Option<String>,
    /// Copies are named after the connection, so that another computer's
    /// copies are never dropped.
    prefix: String,
}

struct MsColumn {
    name: String,
    /// Such as `int`.
    kind: String,
    /// Such as `decimal(10, 2)`.
    full_type: String,
    nullable: bool,
    identity: bool,
    computed: bool,
    default: Option<String>,
}

struct MsLink {
    columns: Vec<usize>,
    parent: i32,
    parent_columns: Vec<usize>,
    /// 0 refuse, 1 cascade, 2 set null, 3 set default.
    on_delete: u8,
}

struct MsTable {
    id: i32,
    /// `customers`, or `sales.customers` outside the `dbo` schema.
    name: String,
    /// Quoted, for use in SQL.
    sql: String,
    columns: Vec<MsColumn>,
    key: Vec<usize>,
    links: Vec<MsLink>,
    /// Why this table cannot be changed safely, if there is a reason.
    problem: Option<String>,
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

fn db_error(e: tiberius::error::Error) -> Error {
    Error::Database(match &e {
        tiberius::error::Error::Server(token) => token.message().to_owned(),
        other => other.to_string(),
    })
}

trait Reply<T> {
    fn reply(self) -> Result<T>;
}
impl<T> Reply<T> for tiberius::Result<T> {
    fn reply(self) -> Result<T> {
        self.map_err(db_error)
    }
}

fn quote(name: &str) -> String {
    format!("[{}]", name.replace(']', "]]"))
}

fn literal(text: &str) -> String {
    format!("N'{}'", text.replace('\'', "''"))
}

impl MsColumn {
    fn is_binary(&self) -> bool {
        matches!(self.kind.as_str(), "binary" | "varbinary")
    }

    fn is_text(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "char" | "varchar" | "nchar" | "nvarchar"
        )
    }

    /// How `CONVERT` writes this type as text without losing anything.
    fn style(&self) -> Option<u8> {
        match self.kind.as_str() {
            "float" | "real" => Some(3),
            "money" | "smallmoney" | "binary" | "varbinary" => Some(2),
            "time" => Some(121),
            "date" => Some(23),
            "datetime" | "smalldatetime" | "datetime2" | "datetimeoffset" => Some(126),
            _ => None,
        }
    }

    /// The column as text.
    fn read(&self, prefix: &str) -> String {
        let name = format!("{prefix}{}", quote(&self.name));
        match self.style() {
            // SQL Server cannot turn a negative float into nvarchar(max).
            Some(style) if matches!(self.kind.as_str(), "float" | "real") => {
                format!("CONVERT(nvarchar(100), {name}, {style})")
            }
            Some(style) => format!("CONVERT(nvarchar(max), {name}, {style})"),
            None => format!("CONVERT(nvarchar(max), {name})"),
        }
    }

    /// The opposite of [`Self::read`], for parameter number `n`.
    fn write(&self, n: usize) -> String {
        if self.is_text() {
            return format!("@P{n}"); // keeps the column's own alphabet
        }
        let kind = if self.is_binary() {
            "varbinary(max)"
        } else {
            &self.full_type
        };
        match self.style() {
            Some(style) => format!("CONVERT({kind}, @P{n}, {style})"),
            None => format!("CONVERT({kind}, @P{n})"),
        }
    }

    fn value(&self, text: Option<&str>) -> Result<Value> {
        let Some(text) = text else {
            return Ok(Value::Null);
        };
        Ok(match self.kind.as_str() {
            "tinyint" | "smallint" | "int" | "bigint" => Value::Int(text.into()),
            "decimal" | "numeric" | "money" | "smallmoney" | "float" | "real" => {
                Value::Real(text.trim().into())
            }
            "binary" | "varbinary" => Value::Blob(
                (0..text.len() / 2)
                    .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16))
                    .collect::<std::result::Result<_, _>>()
                    .map_err(|e| Error::Database(format!("A value could not be read: {e}")))?,
            ),
            _ => Value::Text(text.into()),
        })
    }
}

fn param(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Int(t) | Value::Real(t) | Value::Text(t) => Some(t.clone()),
        Value::Blob(bytes) => Some(bytes.iter().map(|b| format!("{b:02X}")).collect()),
    }
}

async fn run(db: &mut Db, sql: &str) -> Result<()> {
    db.simple_query(sql)
        .await
        .reply()?
        .into_results()
        .await
        .reply()?;
    Ok(())
}

async fn query(db: &mut Db, sql: &str, params: &[Option<String>]) -> Result<Vec<tiberius::Row>> {
    let mut query = Query::new(sql);
    for param in params {
        query.bind(param.clone());
    }
    query
        .query(db)
        .await
        .reply()?
        .into_first_result()
        .await
        .reply()
}

async fn execute(db: &mut Db, sql: &str, params: &[Option<String>]) -> Result<u64> {
    let mut query = Query::new(sql);
    for param in params {
        query.bind(param.clone());
    }
    Ok(query.execute(db).await.reply()?.total())
}

fn get<'a, T: tiberius::FromSql<'a>>(row: &'a tiberius::Row, i: usize) -> Result<Option<T>> {
    row.try_get(i).reply()
}

fn need<'a, T: tiberius::FromSql<'a>>(row: &'a tiberius::Row, i: usize) -> Result<T> {
    get(row, i)?.ok_or_else(|| Error::Database("The server left out an expected value.".into()))
}

fn read_list(table: &MsTable, columns: impl Iterator<Item = usize>, prefix: &str) -> String {
    columns
        .map(|c| table.columns[c].read(prefix))
        .collect::<Vec<_>>()
        .join(", ")
}

fn all(table: &MsTable) -> std::ops::Range<usize> {
    0..table.columns.len()
}

fn read_table_rows(table: &MsTable, columns: &[usize], rows: &[tiberius::Row]) -> Result<Vec<Row>> {
    rows.iter()
        .map(|row| {
            columns
                .iter()
                .enumerate()
                .map(|(i, &c)| table.columns[c].value(get::<&str>(row, i)?))
                .collect()
        })
        .collect()
}

fn by_key(table: &MsTable, rows: Vec<Row>) -> Found {
    rows.into_iter()
        .map(|row| (table.key.iter().map(|&i| row[i].clone()).collect(), row))
        .collect()
}

/// `(id = @P1 AND ...) OR (...)` with the values that fill it.
fn matching(table: &MsTable, columns: &[usize], values: &[Row]) -> (String, Vec<Option<String>>) {
    let mut params = Vec::new();
    let mut parts = Vec::new();
    for value in values {
        let one: Vec<String> = columns
            .iter()
            .zip(value)
            .map(|(&c, value)| {
                params.push(param(value));
                let column = &table.columns[c];
                format!("{} = {}", quote(&column.name), column.write(params.len()))
            })
            .collect();
        parts.push(format!("({})", one.join(" AND ")));
    }
    (parts.join(" OR "), params)
}

/// Reads and locks the rows whose `columns` equal one of `values`.
async fn rows_where(
    db: &mut Db,
    table: &MsTable,
    columns: &[usize],
    values: &[Row],
) -> Result<Vec<Row>> {
    let everything: Vec<usize> = all(table).collect();
    let mut found = Vec::new();
    for batch in values.chunks((PARAMS / columns.len().max(1)).min(500)) {
        let (filter, params) = matching(table, columns, batch);
        let sql = format!(
            "SELECT {} FROM {} WITH (UPDLOCK) WHERE {filter}",
            read_list(table, all(table), ""),
            table.sql
        );
        let rows = query(db, &sql, &params).await?;
        found.extend(read_table_rows(table, &everything, &rows)?);
    }
    Ok(found)
}

const KNOWN_TYPES: &[&str] = &[
    "bit",
    "tinyint",
    "smallint",
    "int",
    "bigint",
    "decimal",
    "numeric",
    "money",
    "smallmoney",
    "float",
    "real",
    "date",
    "time",
    "datetime",
    "datetime2",
    "smalldatetime",
    "datetimeoffset",
    "char",
    "varchar",
    "nchar",
    "nvarchar",
    "binary",
    "varbinary",
    "uniqueidentifier",
];

fn full_type(kind: &str, length: i16, precision: u8, scale: u8) -> String {
    match kind {
        "decimal" | "numeric" => format!("{kind}({precision}, {scale})"),
        "time" | "datetime2" | "datetimeoffset" => format!("{kind}({scale})"),
        "char" | "varchar" | "nchar" | "nvarchar" | "binary" | "varbinary" => match length {
            -1 => format!("{kind}(max)"),
            n if kind.starts_with('n') => format!("{kind}({})", n / 2),
            n => format!("{kind}({n})"),
        },
        _ => kind.to_owned(),
    }
}

async fn load_tables(db: &mut Db) -> Result<Vec<MsTable>> {
    // Without VIEW DEFINITION the server hides triggers instead of refusing,
    // so "no triggers found" would mean nothing.
    let rows = query(
        db,
        "SELECT t.object_id, s.name, t.name,
           CASE
             WHEN HAS_PERMS_BY_NAME(QUOTENAME(s.name) + '.' + QUOTENAME(t.name), 'OBJECT',
                                    'VIEW DEFINITION') <> 1
               THEN N'may have triggers that this user cannot see. Give the user the VIEW DEFINITION permission'
             WHEN EXISTS (SELECT 1 FROM sys.triggers g WHERE g.parent_id = t.object_id AND g.is_disabled = 0)
               THEN N'has a trigger, which could do hidden work'
             WHEN t.temporal_type <> 0 THEN N'keeps its own history, which cannot be undone'
             WHEN t.is_memory_optimized = 1 OR t.is_external = 1 OR t.is_filetable = 1
               THEN N'is a special kind of table'
             WHEN EXISTS (SELECT 1 FROM sys.security_predicates p WHERE p.target_object_id = t.object_id)
               THEN N'has row security that can hide rows'
           END
         FROM sys.tables t JOIN sys.schemas s ON s.schema_id = t.schema_id
         WHERE t.is_ms_shipped = 0 ORDER BY s.name, t.name",
        &[],
    )
    .await?;
    let mut tables = Vec::new();
    for row in &rows {
        let (schema, name): (&str, &str) = (need(row, 1)?, need(row, 2)?);
        tables.push(MsTable {
            id: need(row, 0)?,
            name: if schema == "dbo" {
                name.to_owned()
            } else {
                format!("{schema}.{name}")
            },
            sql: format!("{}.{}", quote(schema), quote(name)),
            columns: Vec::new(),
            key: Vec::new(),
            links: Vec::new(),
            problem: get::<&str>(row, 3)?.map(str::to_owned),
        });
    }
    let place: HashMap<i32, usize> = tables.iter().enumerate().map(|(i, t)| (t.id, i)).collect();

    let rows = query(
        db,
        "SELECT c.object_id, c.column_id, c.name, TYPE_NAME(c.system_type_id), c.max_length,
           c.precision, c.scale, c.is_nullable, c.is_identity, c.is_computed, d.definition,
           CAST(CASE WHEN c.is_masked = 1 OR c.encryption_type IS NOT NULL OR c.is_column_set = 1
                       OR c.is_filestream = 1 OR c.generated_always_type <> 0
                     THEN 1 ELSE 0 END AS bit)
         FROM sys.columns c JOIN sys.tables t ON t.object_id = c.object_id
         LEFT JOIN sys.default_constraints d ON d.object_id = c.default_object_id
         WHERE t.is_ms_shipped = 0 ORDER BY c.object_id, c.column_id",
        &[],
    )
    .await?;
    let mut numbers: HashMap<i32, Vec<i32>> = HashMap::new();
    for row in &rows {
        let id: i32 = need(row, 0)?;
        let Some(&i) = place.get(&id) else { continue };
        numbers.entry(id).or_default().push(need(row, 1)?);
        let name: &str = need(row, 2)?;
        let kind = get::<&str>(row, 3)?.unwrap_or("unknown").to_lowercase();
        let special: bool = need(row, 11)?;
        if tables[i].problem.is_none() && (special || !KNOWN_TYPES.contains(&kind.as_str())) {
            tables[i].problem = Some(format!(
                "has the column {name} ({kind}), which DBGuard cannot restore exactly"
            ));
        }
        tables[i].columns.push(MsColumn {
            name: name.to_owned(),
            full_type: full_type(&kind, need(row, 4)?, need(row, 5)?, need(row, 6)?),
            kind,
            nullable: get(row, 7)?.unwrap_or(true),
            identity: need(row, 8)?,
            computed: need(row, 9)?,
            default: get::<&str>(row, 10)?.map(str::to_owned),
        });
    }
    let position = |table: i32, column: i32| {
        numbers
            .get(&table)
            .and_then(|n| n.iter().position(|&c| c == column))
    };

    let rows = query(
        db,
        "SELECT i.object_id, k.column_id FROM sys.indexes i
         JOIN sys.index_columns k ON k.object_id = i.object_id AND k.index_id = i.index_id
         WHERE i.is_primary_key = 1 ORDER BY i.object_id, k.key_ordinal",
        &[],
    )
    .await?;
    for row in &rows {
        let id: i32 = need(row, 0)?;
        if let (Some(&i), Some(c)) = (place.get(&id), position(id, need(row, 1)?)) {
            tables[i].key.push(c);
        }
    }

    let rows = query(
        db,
        "SELECT f.object_id, f.parent_object_id, f.referenced_object_id,
           f.delete_referential_action, k.parent_column_id, k.referenced_column_id
         FROM sys.foreign_keys f
         JOIN sys.foreign_key_columns k ON k.constraint_object_id = f.object_id
         ORDER BY f.object_id, k.constraint_column_id",
        &[],
    )
    .await?;
    let mut last = 0;
    for row in &rows {
        let (id, child, parent): (i32, i32, i32) = (need(row, 0)?, need(row, 1)?, need(row, 2)?);
        let (Some(&i), Some(column), Some(parent_column)) = (
            place.get(&child),
            position(child, need(row, 4)?),
            position(parent, need(row, 5)?),
        ) else {
            continue;
        };
        if last != id {
            tables[i].links.push(MsLink {
                columns: Vec::new(),
                parent,
                parent_columns: Vec::new(),
                on_delete: need(row, 3)?,
            });
            last = id;
        }
        if let Some(link) = tables[i].links.last_mut() {
            link.columns.push(column);
            link.parent_columns.push(parent_column);
        }
    }
    Ok(tables)
}

fn usable(table: &MsTable) -> Result<()> {
    if let Some(problem) = &table.problem {
        return blocked(format!("The table {} {problem}.", table.name));
    }
    if table.key.is_empty() {
        return blocked(format!(
            "The table {} has no primary key, so its rows cannot be tracked safely.",
            table.name
        ));
    }
    Ok(())
}

fn too_many(count: usize, table: &MsTable) -> Result<()> {
    if count as i64 > MAX_CHANGED_ROWS {
        return blocked(format!(
            "This changes more than {MAX_CHANGED_ROWS} rows in {}, so split it up.",
            table.name
        ));
    }
    Ok(())
}

async fn find_target(db: &mut Db, tables: &[MsTable], change: &Checked) -> Result<usize> {
    let path: Vec<_> = change.table_path().iter().map(|p| quote(p)).collect();
    if path.len() > 2 {
        return blocked("Only tables in this database can be changed.");
    }
    let rows = query(db, "SELECT OBJECT_ID(@P1, 'U')", &[Some(path.join("."))]).await?;
    let id: Option<i32> = match rows.first() {
        Some(row) => get(row, 0)?,
        None => None,
    };
    let Some(i) = tables.iter().position(|t| Some(t.id) == id) else {
        return blocked(format!(
            "There is no normal table called {}. Views cannot be changed.",
            change.table().unwrap_or_default()
        ));
    };
    usable(&tables[i])?;
    if change.kind() == Kind::Update {
        let referenced = tables
            .iter()
            .flat_map(|t| &t.links)
            .filter(|l| l.parent == tables[i].id)
            .flat_map(|l| &l.parent_columns);
        for &c in tables[i].key.iter().chain(referenced) {
            let name = &tables[i].columns[c].name;
            if change
                .assigned()
                .iter()
                .any(|a| a.eq_ignore_ascii_case(name))
            {
                return blocked(format!(
                    "Changing {name} is not supported, because it identifies the row."
                ));
            }
        }
    }
    Ok(i)
}

/// How many rows, and two sums made from all their contents.
type Fingerprint = [i64; 3];

async fn fingerprint(db: &mut Db, table: &MsTable, keys: Option<&[Row]>) -> Result<Fingerprint> {
    let parts: Vec<_> = table
        .columns
        .iter()
        .map(|c| {
            let text = c.read("");
            format!("CASE WHEN {text} IS NULL THEN N'-' ELSE CONCAT(DATALENGTH({text}), N':', {text}) END")
        })
        .collect();
    let select = format!(
        "SELECT COUNT_BIG(*), ISNULL(SUM(CONVERT(bigint, SUBSTRING(h, 1, 4))), 0),
           ISNULL(SUM(CONVERT(bigint, SUBSTRING(h, 5, 4))), 0)
         FROM (SELECT HASHBYTES('SHA2_256', CONCAT(N'', {})) AS h FROM {}",
        parts.join(", "),
        table.sql
    );
    let mut total = [0; 3];
    let mut add = |rows: Vec<tiberius::Row>| -> Result<()> {
        for row in &rows {
            for (i, sum) in total.iter_mut().enumerate() {
                *sum += need::<i64>(row, i)?;
            }
        }
        Ok(())
    };
    match keys {
        None => add(query(db, &format!("{select}) AS q"), &[]).await?)?,
        Some(keys) => {
            for batch in keys.chunks((PARAMS / table.key.len().max(1)).min(500)) {
                let (filter, params) = matching(table, &table.key, batch);
                let sql = format!("{select} WHERE {filter}) AS q");
                add(query(db, &sql, &params).await?)?;
            }
        }
    }
    Ok(total)
}

/// Fingerprints of every table, without the rows that are being measured.
async fn everything_else(
    db: &mut Db,
    tables: &[MsTable],
    measured: &BTreeMap<usize, Vec<Row>>,
) -> Result<Vec<Fingerprint>> {
    let mut found = Vec::new();
    for (i, table) in tables.iter().enumerate() {
        if table
            .columns
            .iter()
            .any(|c| !KNOWN_TYPES.contains(&c.kind.as_str()))
        {
            // Unusual types cannot be read as text, so only count these rows.
            let sql = format!("SELECT COUNT_BIG(*) FROM {}", table.sql);
            let rows = query(db, &sql, &[]).await?;
            found.push([rows.first().map_or(Ok(0), |r| need(r, 0))?, 0, 0]);
            continue;
        }
        let whole = fingerprint(db, table, None).await?;
        let part = match measured.get(&i) {
            Some(keys) => fingerprint(db, table, Some(keys)).await?,
            None => [0; 3],
        };
        found.push(std::array::from_fn(|n| whole[n] - part[n]));
    }
    Ok(found)
}

fn parent_values(parent: &MsTable, link: &MsLink, rows: &[Row]) -> Vec<Row> {
    debug_assert_eq!(parent.id, link.parent);
    rows.iter()
        .map(|r| link.parent_columns.iter().map(|&c| r[c].clone()).collect())
        .filter(|r: &Row| !r.contains(&Value::Null))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Every row the statement can touch, found by following the links.
async fn rows_before(
    db: &mut Db,
    tables: &[MsTable],
    target: usize,
    change: &Checked,
) -> Result<BTreeMap<usize, Found>> {
    let table = &tables[target];
    let filter = change.filter().map(|f| format!(" WHERE {f}"));
    let sql = format!(
        "SELECT TOP ({}) {} FROM {} WITH (UPDLOCK){}",
        MAX_CHANGED_ROWS + 1,
        read_list(table, all(table), ""),
        change.source(),
        filter.unwrap_or_default(),
    );
    let columns: Vec<usize> = all(table).collect();
    let rows = read_table_rows(table, &columns, &query(db, &sql, &[]).await?)?;
    too_many(rows.len(), table)?;
    let mut found: BTreeMap<usize, Found> = BTreeMap::new();
    found.insert(target, by_key(table, rows.clone()));
    if change.kind() != Kind::Delete {
        return Ok(found);
    }

    let mut followed: BTreeSet<(usize, Row)> = found[&target]
        .keys()
        .map(|key| (target, key.clone()))
        .collect();
    let mut deleted = vec![(target, rows)];
    while let Some((parent, rows)) = deleted.pop() {
        for (i, child) in tables.iter().enumerate() {
            let parent = &tables[parent];
            for link in child
                .links
                .iter()
                .filter(|l| l.parent == parent.id && l.on_delete != 0)
            {
                let values = parent_values(parent, link, &rows);
                let linked = rows_where(db, child, &link.columns, &values).await?;
                if linked.is_empty() {
                    continue;
                }
                usable(child)?;
                let linked = by_key(child, linked);
                if link.on_delete == 1 {
                    let next: Vec<Row> = linked
                        .iter()
                        .filter(|(key, _)| followed.insert((i, (*key).clone())))
                        .map(|(_, row)| row.clone())
                        .collect();
                    if !next.is_empty() {
                        deleted.push((i, next));
                    }
                }
                let seen = found.entry(i).or_default();
                seen.extend(linked);
                too_many(seen.len(), child)?;
            }
        }
    }
    Ok(found)
}

/// Runs an INSERT that also returns the keys of the new rows.
async fn insert(db: &mut Db, table: &MsTable, change: &Checked) -> Result<Vec<Row>> {
    let Some(rows) = change.insert_rows() else {
        return blocked("INSERT ... SELECT is not supported here. List the rows with VALUES.");
    };
    too_many(rows.len(), table)?;
    let given = change.insert_columns();
    for column in &table.columns {
        let left_out =
            !given.is_empty() && !given.iter().any(|n| n.eq_ignore_ascii_case(&column.name));
        if left_out && let Some(default) = &column.default {
            let text = default.to_lowercase();
            // Names of functions that a default may call.
            let known = [
                "getdate",
                "getutcdate",
                "sysdatetime",
                "sysutcdatetime",
                "sysdatetimeoffset",
                "newid",
                "newsequentialid",
                "convert",
                "cast",
            ];
            let calls = text
                .match_indices('(')
                .map(|(i, _)| {
                    text[..i]
                        .rsplit(|c: char| !(c.is_alphanumeric() || "_.[]".contains(c)))
                        .next()
                        .unwrap_or_default()
                        .to_owned()
                })
                .find(|name| !name.is_empty() && !known.contains(&name.as_str()));
            if let Some(name) = calls {
                return blocked(format!(
                    "The default for {}.{} calls {name}, which could do hidden work.",
                    table.name, column.name
                ));
            }
        }
    }
    let names: Vec<_> = given.iter().map(|n| quote(n)).collect();
    let columns = if names.is_empty() {
        String::new()
    } else {
        format!(" ({})", names.join(", "))
    };
    let values: Vec<_> = rows.iter().map(|r| format!("({})", r.join(", "))).collect();
    let sql = format!(
        "INSERT INTO {}{columns} OUTPUT {} VALUES {}",
        table.sql,
        read_list(table, table.key.iter().copied(), "inserted."),
        values.join(", ")
    );
    let new = query(db, &sql, &[]).await?;
    if new.len() != rows.len() {
        return blocked("DBGuard could not find every row this adds, so it was cancelled.");
    }
    read_table_rows(table, &table.key, &new)
}

/// Runs the statement inside the caller's transaction and returns every row it
/// changed. On the copy it also proves that nothing else changed.
async fn measure(db: &mut Db, change: &Checked, on_copy: bool) -> Result<ChangeSet> {
    let tables = load_tables(db).await?;
    let target = find_target(db, &tables, change).await?;
    let table = &tables[target];
    let is_insert = change.kind() == Kind::Insert;
    let before = if is_insert {
        BTreeMap::new()
    } else {
        rows_before(db, &tables, target, change).await?
    };
    let mut keys: BTreeMap<usize, Vec<Row>> = before
        .iter()
        .map(|(&i, rows)| (i, rows.keys().cloned().collect()))
        .collect();
    let others = if on_copy {
        everything_else(db, &tables, &keys).await?
    } else {
        Vec::new()
    };

    let mut found: BTreeMap<usize, Vec<RowChange>> = BTreeMap::new();
    if is_insert {
        let new = insert(db, table, change).await?;
        let rows = rows_where(db, table, &table.key, &new).await?;
        if rows.len() != new.len() {
            return blocked("DBGuard could not find every row this adds, so it was cancelled.");
        }
        keys.insert(target, new);
        let added = |row| RowChange {
            before: None,
            after: Some(row),
        };
        found.insert(target, rows.into_iter().map(added).collect());
    } else {
        // This count has only the rows of the table that was named.
        let affected = execute(db, change.sql(), &[]).await?;
        if affected != before[&target].len() as u64 {
            return blocked("This changed rows that DBGuard did not expect, so it was cancelled.");
        }
        for (i, rows) in before {
            let table = &tables[i];
            let mut after = by_key(table, rows_where(db, table, &table.key, &keys[&i]).await?);
            let changes = rows
                .into_iter()
                .map(|(key, row)| RowChange {
                    before: Some(row),
                    after: after.remove(&key),
                })
                .filter(|r| r.before != r.after)
                .collect();
            found.insert(i, changes);
        }
    }
    if on_copy && everything_else(db, &tables, &keys).await? != others {
        return blocked("This changed more than DBGuard could measure, so it was cancelled.");
    }

    let mut result = ChangeSet::default();
    let order: Vec<usize> = std::iter::once(target)
        .chain(found.keys().copied().filter(|&i| i != target))
        .collect();
    for i in order {
        let table = &tables[i];
        let rows = found.remove(&i).unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let set_later = |c: &MsColumn| {
            let named = |list: &[String]| list.iter().any(|n| n.eq_ignore_ascii_case(&c.name));
            named(change.clock_columns())
                || (is_insert
                    && !named(change.insert_columns())
                    && (c.identity || c.default.as_ref().is_some_and(|d| changes_by_itself(d))))
        };
        result.tables.push(TableChange {
            exact: None,
            table: table.name.clone(),
            linked: i != target,
            columns: table.columns.iter().map(|c| c.name.clone()).collect(),
            key: table.key.clone(),
            set_on_apply: if i == target {
                all(table)
                    .filter(|&c| set_later(&table.columns[c]))
                    .collect()
            } else {
                Vec::new()
            },
            rows,
        });
    }
    Ok(result)
}

/// Whether a default gives a new value each time, such as `(getdate())`.
fn changes_by_itself(default: &str) -> bool {
    let default = default.to_lowercase();
    ["date", "newid", "newsequentialid"]
        .iter()
        .any(|part| default.contains(part) && default.contains("()"))
}

async fn undo_now(db: &mut Db, applied: &ChangeSet) -> Result<()> {
    let refuse = |why: String| Err(Error::Conflict(format!("Undo was refused. {why}")));
    let tables = load_tables(db).await?;
    let mut work = Vec::new();
    for change in &applied.tables {
        let Some(table) = tables.iter().find(|t| t.name == change.table) else {
            return refuse(format!("The table {} is gone.", change.table));
        };
        if table.columns.iter().map(|c| &c.name).ne(&change.columns) || table.key != change.key {
            return refuse(format!("The columns of {} have changed.", change.table));
        }
        if let Some(problem) = &table.problem {
            return refuse(format!("{} now {problem}.", change.table));
        }
        let net = change.net();
        let keys: Vec<Row> = net.keys().cloned().collect();
        let real = by_key(table, rows_where(db, table, &table.key, &keys).await?);
        if net
            .iter()
            .any(|(key, row)| real.get(key) != row.last.as_ref())
        {
            return refuse(format!("Newer edits were made in {}.", change.table));
        }
        work.push((table, net, keys));
    }
    // Parents before children, so that restored rows have something to point to.
    let mut order: Vec<usize> = Vec::new();
    while order.len() < work.len() {
        let waiting: Vec<usize> = (0..work.len()).filter(|i| !order.contains(i)).collect();
        let next = waiting.iter().copied().find(|&i| {
            work[i].0.links.iter().all(|l| {
                l.parent == work[i].0.id || !waiting.iter().any(|&w| work[w].0.id == l.parent)
            })
        });
        order.push(next.unwrap_or(waiting[0]));
    }
    let fits = |e: Error| Error::Conflict(format!("Undo was refused. A row no longer fits: {e}."));

    for &i in &order {
        let (table, net, _) = &work[i];
        let restore: Vec<&Row> = net
            .values()
            .filter(|r| r.last.is_none())
            .filter_map(|r| r.initial.as_ref())
            .collect();
        if restore.is_empty() {
            continue;
        }
        let writable: Vec<usize> = all(table).filter(|&c| !table.columns[c].computed).collect();
        let names: Vec<_> = writable
            .iter()
            .map(|&c| quote(&table.columns[c].name))
            .collect();
        let identity = table.columns.iter().any(|c| c.identity);
        if identity {
            run(db, &format!("SET IDENTITY_INSERT {} ON", table.sql)).await?;
        }
        // One statement for many rows, because links are checked at its end.
        for batch in restore.chunks((PARAMS / writable.len().max(1)).clamp(1, VALUES)) {
            let mut params = Vec::new();
            let mut lines = Vec::new();
            for row in batch {
                let mut line = Vec::new();
                for &c in &writable {
                    params.push(param(&row[c]));
                    line.push(table.columns[c].write(params.len()));
                }
                lines.push(format!("({})", line.join(", ")));
            }
            let sql = format!(
                "INSERT INTO {} ({}) VALUES {}",
                table.sql,
                names.join(", "),
                lines.join(", ")
            );
            execute(db, &sql, &params).await.map_err(fits)?;
        }
        if identity {
            run(db, &format!("SET IDENTITY_INSERT {} OFF", table.sql)).await?;
        }
    }
    for &i in &order {
        let (table, net, _) = &work[i];
        for (key, row) in net {
            let (Some(initial), Some(last)) = (&row.initial, &row.last) else {
                continue;
            };
            let mut params = Vec::new();
            let mut sets = Vec::new();
            for c in all(table) {
                if initial[c] != last[c] && !table.columns[c].computed {
                    params.push(param(&initial[c]));
                    let column = &table.columns[c];
                    sets.push(format!(
                        "{} = {}",
                        quote(&column.name),
                        column.write(params.len())
                    ));
                }
            }
            let mut filter = Vec::new();
            for (&c, value) in table.key.iter().zip(key) {
                params.push(param(value));
                let column = &table.columns[c];
                filter.push(format!(
                    "{} = {}",
                    quote(&column.name),
                    column.write(params.len())
                ));
            }
            let sql = format!(
                "UPDATE {} SET {} WHERE {}",
                table.sql,
                sets.join(", "),
                filter.join(" AND ")
            );
            execute(db, &sql, &params).await.map_err(fits)?;
        }
    }
    for &i in order.iter().rev() {
        let (table, net, _) = &work[i];
        let added: Vec<Row> = net
            .values()
            .filter(|r| r.initial.is_none())
            .filter_map(|r| r.last.clone())
            .collect();
        if added.is_empty() {
            continue;
        }
        // Deleting these would also delete or change rows that link to them.
        for child in &tables {
            for link in child.links.iter().filter(|l| l.parent == table.id) {
                let values = parent_values(table, link, &added);
                if !rows_where(db, child, &link.columns, &values)
                    .await?
                    .is_empty()
                {
                    return refuse("Newer rows depend on this data.".into());
                }
            }
        }
        let keys: Vec<Row> = by_key(table, added).into_keys().collect();
        for batch in keys.chunks((PARAMS / table.key.len()).min(500)) {
            let (filter, params) = matching(table, &table.key, batch);
            let sql = format!("DELETE FROM {} WHERE {filter}", table.sql);
            execute(db, &sql, &params).await.map_err(fits)?;
        }
    }
    for (table, net, keys) in &work {
        let real = by_key(table, rows_where(db, table, &table.key, keys).await?);
        if net
            .iter()
            .any(|(key, row)| real.get(key) != row.initial.as_ref())
        {
            return refuse(format!(
                "A row in {} could not be restored exactly.",
                table.name
            ));
        }
    }
    Ok(())
}

/// Commits, and tells a refused commit apart from a lost connection.
async fn count_rows(db: &mut Db) -> Result<Counts> {
    let sql = "SELECT SCHEMA_NAME(schema_id), name FROM sys.tables WHERE is_ms_shipped = 0";
    let mut counts = Counts::new();
    for row in &query(db, sql, &[]).await? {
        let table = format!("{}.{}", quote(need(row, 0)?), quote(need(row, 1)?));
        let sums = format!("SELECT count_big(*), checksum_agg(binary_checksum(*)) FROM {table}");
        let contents = match query(db, &sums, &[]).await {
            Ok(rows) => {
                let row = rows.first();
                let sum = row.map_or(Ok(None), |r| get::<i32>(r, 1))?;
                Contents {
                    rows: row.map_or(Ok(0), |r| need::<i64>(r, 0))? as u64,
                    print: format!("{sum:?}"),
                }
            }
            // A table with only texts of an old kind has no such sum.
            Err(_) => {
                let rows = query(db, &format!("SELECT count_big(*) FROM {table}"), &[]).await?;
                Contents {
                    rows: rows.first().map_or(Ok(0), |r| need::<i64>(r, 0))? as u64,
                    print: String::new(),
                }
            }
        };
        counts.insert(table, contents);
    }
    Ok(counts)
}

async fn finish(db: &mut Db, work: Result<()>) -> Result<()> {
    if let Err(e) = work {
        // If this fails the connection is gone, which also rolls back.
        let _ = run(db, "IF @@TRANCOUNT > 0 ROLLBACK").await;
        return Err(e);
    }
    let answer = match db.simple_query("COMMIT").await {
        Ok(stream) => stream.into_results().await.map(|_| ()),
        Err(e) => Err(e),
    };
    match answer {
        Ok(()) => Ok(()),
        Err(e @ tiberius::error::Error::Server(_)) => Err(db_error(e)),
        Err(e) => Err(Error::Unknown(format!(
            "The connection was lost while saving: {e}. Check the real rows."
        ))),
    }
}

struct Open<'a>(&'a mut Db);

impl Session for Open<'_> {
    fn dialect(&self) -> Dialect {
        Dialect::Mssql
    }
    async fn rows(&mut self, sql: &str) -> Result<Texts> {
        let found = query(self.0, sql, &[]).await?;
        Ok(found
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|data| match plain_value(&data) {
                        Value::Null => None,
                        Value::Int(t) | Value::Real(t) | Value::Text(t) => Some(t),
                        Value::Blob(bytes) => Some(format!("{bytes:?}")),
                    })
                    .collect()
            })
            .collect())
    }
    async fn run(&mut self, sql: &str) -> Result<u64> {
        execute(self.0, sql, &[]).await
    }
}

impl SqlServer {
    pub fn new(target: Target, password: Option<String>, connection: &str) -> Self {
        let id: String = connection
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(12)
            .collect();
        Self {
            target,
            password,
            prefix: format!("dbguard_preview_{id}_"),
        }
    }

    fn is_azure(&self) -> bool {
        self.target.host.ends_with(".database.windows.net")
    }

    async fn connect(&self) -> Result<Db> {
        self.connect_to(&self.target.database).await
    }

    async fn connect_to(&self, database: &str) -> Result<Db> {
        let t = &self.target;
        if !t.tls && !is_local(&t.host) {
            return blocked("Turn on encryption to connect to a database on another computer.");
        }
        let (mut host, mut port) = (t.host.clone(), t.port);
        // Azure can send the connection on to another address, once.
        for _ in 0..2 {
            let mut config = Config::new();
            // The certificate must match the real name, not a tunnel's.
            let name = if t.tunnel_to.is_empty() {
                &host
            } else {
                &t.tunnel_to
            };
            config.host(name);
            config.port(port);
            config.database(database);
            config.application_name("DBGuard");
            // Copying and comparing a large database takes longer than the 30
            // seconds that the driver allows for one answer. A preview has its own
            // limit, and `alive` notices a server that is gone.
            config.command_timeout(None);
            let password = self.password.as_deref().unwrap_or_default();
            config.authentication(match t.auth {
                Auth::Azure => AuthMethod::aad_token(password),
                _ => AuthMethod::sql_server(&t.user, password),
            });
            if t.tls {
                config.encryption(EncryptionLevel::Required);
                if !t.ca_file.is_empty() {
                    config.trust_cert_ca(&t.ca_file);
                }
            } else {
                config.encryption(EncryptionLevel::NotSupported);
            }
            let slow = |_| Error::Database("The database did not answer in 15 seconds.".into());
            let time = Duration::from_secs(15);
            let stream = tokio::time::timeout(time, TcpStream::connect((host.as_str(), port)))
                .await
                .map_err(slow)??;
            crate::alive::watch(&stream)?;
            let client = tokio::time::timeout(time, Client::connect(config, stream.compat_write()))
                .await
                .map_err(slow)?;
            match client {
                Ok(mut db) => {
                    run(&mut db, SESSION).await?;
                    return Ok(db);
                }
                Err(tiberius::error::Error::Routing { host: h, port: p })
                    if t.tunnel_to.is_empty() =>
                {
                    (host, port) = (h, p);
                }
                Err(e) => return Err(db_error(e)),
            }
        }
        blocked("The server kept sending the connection to another address.")
    }

    /// Whether this server can make a private copy, and the edition's number.
    async fn can_copy(&self, db: &mut Db) -> Result<i32> {
        let rows = query(
            db,
            "SELECT CAST(SERVERPROPERTY('EngineEdition') AS int),
               (SELECT SUM(CAST(FILEPROPERTY(name, 'SpaceUsed') AS bigint)) * 8192
                FROM sys.database_files WHERE type = 0),
               CAST(CASE WHEN DB_ID('rdsadmin') IS NULL THEN 0 ELSE 1 END AS int),
               CAST(CASE WHEN SUSER_ID('CustomerDbRootRole') IS NULL THEN 0 ELSE 1 END AS int)",
            &[],
        )
        .await?;
        let row = rows
            .first()
            .ok_or_else(|| Error::Database("The server did not say what it is.".into()))?;
        let edition: i32 = need(row, 0)?;
        let size = get::<i64>(row, 1)?.unwrap_or_default();
        if !fits(size) {
            return Err(too_big("This database is", size));
        }
        let place = match (need::<i32>(row, 2)?, need::<i32>(row, 3)?, edition) {
            (1, ..) => "Amazon RDS lets SQL Server make backups only to S3",
            (_, 1, _) => "Google Cloud SQL lets SQL Server make backups only to Cloud Storage",
            (_, _, 8) => "Azure SQL Managed Instance makes backups only to Azure storage",
            (_, _, 2..=5 | 9) => return Ok(edition),
            _ => "This kind of SQL Server cannot make a private copy",
        };
        blocked(format!(
            "{place}, so DBGuard cannot make a preview there. Every change is blocked."
        ))
    }

    async fn preview_now(&self, change: &Checked) -> Result<ChangeSet> {
        let mut real = self.connect().await?;
        let known = match change.migration() {
            Some(migration) => Some(migrate::prepare(&mut Open(&mut real), migration).await?),
            None => {
                let tables = load_tables(&mut real).await?;
                find_target(&mut real, &tables, change).await?;
                None
            }
        };
        let edition = self.can_copy(&mut real).await?;
        drop(real);

        let random = Uuid::new_v4().simple().to_string();
        let name = format!("{}{}", self.prefix, &random[..8]);
        let mut admin = self.connect_to("master").await?;
        let result = async {
            match edition {
                5 => self.copy_on_azure(&mut admin, &name).await?,
                _ => self.copy_by_backup(&mut admin, &name).await?,
            }
            let mut copy = self.connect_to(&name).await?;
            if let (Some(migration), Some(known)) = (change.migration(), &known) {
                run(&mut copy, "SET XACT_ABORT ON").await?;
                run(&mut copy, "BEGIN TRANSACTION").await?;
                let done = migrate::measure(&mut Open(&mut copy), migration, Some(known)).await?;
                run(&mut copy, "COMMIT").await?;
                let done = migrate::finish_preview(&mut Open(&mut copy), done, known, known).await;
                return Ok(ChangeSet {
                    migration: Some(done),
                    ..ChangeSet::default()
                });
            }
            run(&mut copy, "BEGIN TRANSACTION").await?;
            let measured = measure(&mut copy, change, true).await?;
            run(&mut copy, "COMMIT").await?;
            Ok(measured)
        }
        .await;
        report_removal(result, self.remove_copy(&mut admin, &name).await, &name)
    }

    /// The server's own folder for backups or for data, with a file in it.
    async fn place(admin: &mut Db, folder: &str, file: &str) -> Result<String> {
        let sql =
            format!("SELECT CAST(SERVERPROPERTY('InstanceDefault{folder}Path') AS nvarchar(4000))");
        let rows = query(admin, &sql, &[]).await?;
        let folder = match rows.first() {
            Some(row) => get::<&str>(row, 0)?,
            None => None,
        };
        let Some(folder) = folder else {
            return blocked("The server did not say where backups go.");
        };
        let slash = if folder.contains('\\') { '\\' } else { '/' };
        Ok(format!(
            "{}{slash}{file}",
            folder.trim_end_matches(['\\', '/'])
        ))
    }

    async fn copy_by_backup(&self, admin: &mut Db, name: &str) -> Result<()> {
        let file = Self::place(admin, "Backup", &format!("{name}.bak")).await?;
        self.save_to(admin, &file).await?;
        Self::restore_from(admin, &file, name).await
    }

    async fn save_to(&self, admin: &mut Db, file: &str) -> Result<()> {
        run(
            admin,
            &format!(
                "BACKUP DATABASE {} TO DISK = {} WITH COPY_ONLY, INIT, FORMAT, CHECKSUM",
                quote(&self.target.database),
                literal(file)
            ),
        )
        .await
    }

    /// Makes a new database from a backup file on the server.
    async fn restore_from(admin: &mut Db, file: &str, name: &str) -> Result<()> {
        let file = literal(file);
        let files = query(
            admin,
            &format!("RESTORE FILELISTONLY FROM DISK = {file}"),
            &[],
        )
        .await?;
        let mut moves = Vec::new();
        for (i, part) in files.iter().enumerate() {
            let logical: &str = need(part, 0)?;
            let ending = match need::<&str>(part, 2)? {
                "D" => "mdf",
                "L" => "ldf",
                _ => return blocked("Databases with file streams cannot be copied."),
            };
            let place = Self::place(admin, "Data", &format!("{name}_{i}.{ending}")).await?;
            moves.push(format!("MOVE {} TO {}", literal(logical), literal(&place)));
        }
        run(
            admin,
            &format!(
                "RESTORE DATABASE {} FROM DISK = {file} WITH CHECKSUM, {}",
                quote(name),
                moves.join(", ")
            ),
        )
        .await
    }

    async fn copy_on_azure(&self, admin: &mut Db, name: &str) -> Result<()> {
        run(
            admin,
            &format!(
                "CREATE DATABASE {} AS COPY OF {}",
                quote(name),
                quote(&self.target.database)
            ),
        )
        .await?;
        for _ in 0..180 {
            let rows = query(
                admin,
                "SELECT state_desc FROM sys.databases WHERE name = @P1",
                &[Some(name.to_owned())],
            )
            .await?;
            match rows
                .first()
                .map(|r| get::<&str>(r, 0))
                .transpose()?
                .flatten()
            {
                Some("ONLINE") => return Ok(()),
                Some("COPYING") => tokio::time::sleep(Duration::from_secs(5)).await,
                _ => return blocked("Azure could not copy the database."),
            }
        }
        blocked("Azure took too long to copy the database.")
    }

    /// Drops one copy and erases its backup file. Fine if neither exists.
    async fn remove_copy(&self, admin: &mut Db, name: &str) -> Result<()> {
        let quoted = quote(name);
        let id = literal(name);
        // Closes connections that are still open first. Azure does this itself.
        run(
            admin,
            &format!(
                "IF DB_ID({id}) IS NOT NULL AND SERVERPROPERTY('EngineEdition') <> 5
                   EXEC (N'ALTER DATABASE {quoted} SET SINGLE_USER WITH ROLLBACK IMMEDIATE');"
            ),
        )
        .await?;
        run(admin, &format!("DROP DATABASE IF EXISTS {quoted}")).await?;
        self.erase_backups(admin, name).await
    }

    /// The server keeps the backup file on its own disk. There is no official
    /// way to delete it from SQL, so its contents are replaced with a backup of
    /// the empty `model` database.
    async fn erase_backups(&self, admin: &mut Db, name: &str) -> Result<()> {
        let rows = query(
            admin,
            "SELECT CAST(SERVERPROPERTY('EngineEdition') AS int)",
            &[],
        )
        .await?;
        if rows.first().map_or(Ok(0), |r| need::<i32>(r, 0))? == 5 {
            return Ok(()); // Azure copies without a file
        }
        let files = query(
            admin,
            "SELECT f.physical_device_name FROM msdb.dbo.backupmediafamily f
             JOIN msdb.dbo.backupset s ON s.media_set_id = f.media_set_id
             WHERE CHARINDEX(@P1, f.physical_device_name) > 0
             GROUP BY f.physical_device_name
             HAVING MAX(CASE WHEN s.database_name = 'model' THEN s.backup_set_id ELSE 0 END)
                  < MAX(s.backup_set_id)",
            &[Some(name.to_owned())],
        )
        .await?;
        for file in &files {
            let file = literal(need(file, 0)?);
            run(
                admin,
                &format!("BACKUP DATABASE model TO DISK = {file} WITH COPY_ONLY, INIT, FORMAT"),
            )
            .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Connector for SqlServer {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            undo: true,
            linked_impact: true,
            copy_method: "a second database on the same server",
        }
    }

    fn check(&self, statement: &str) -> Result<Checked> {
        check(statement, Dialect::Mssql)
    }

    async fn test(&self) -> Result<String> {
        let mut db = self.connect().await?;
        let sql = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(100))";
        let rows = query(&mut db, sql, &[]).await?;
        let version = rows.first().map_or(Ok(""), |r| need::<&str>(r, 0))?;
        Ok(format!("SQL Server {version}"))
    }

    async fn problems(&self) -> Result<Vec<Problem>> {
        let edition = match self.can_copy(&mut self.connect().await?).await {
            Ok(edition) => edition,
            Err(e @ Error::Blocked(_)) => return Ok(vec![e.into()]),
            Err(e) => return Err(e),
        };
        let mut admin = self.connect_to("master").await?;
        let sql = match edition {
            5 => {
                "SELECT CASE WHEN IS_MEMBER('dbmanager') = 1 OR EXISTS (SELECT 1 FROM
                   sys.sql_logins WHERE sid = SUSER_SID() AND principal_id = 1)
                   OR HAS_PERMS_BY_NAME(NULL, NULL, 'CREATE ANY DATABASE') = 1 THEN 1 ELSE 0 END"
            }
            _ => {
                "SELECT CASE WHEN IS_SRVROLEMEMBER('sysadmin') = 1
                   OR (HAS_PERMS_BY_NAME(NULL, NULL, 'CREATE ANY DATABASE') = 1
                       AND HAS_PERMS_BY_NAME(@P1, 'DATABASE', 'BACKUP DATABASE') = 1)
                   THEN 1 ELSE 0 END"
            }
        };
        let params = match edition {
            5 => Vec::new(),
            _ => vec![Some(self.target.database.clone())],
        };
        let rows = query(&mut admin, sql, &params).await?;
        let allowed = rows.first().map_or(Ok(0), |r| need::<i32>(r, 0))? == 1;
        Ok(match allowed {
            true => Vec::new(),
            false => vec![Problem {
                text: format!(
                    "The user {} may not be allowed to back up this database and create a copy of \
                     it on the server. Every preview needs that.",
                    self.target.user
                ),
                command: None,
            }],
        })
    }

    async fn pending(&self, bundle: Bundle) -> Result<Bundle> {
        migrate::pending(&mut Open(&mut self.connect().await?), bundle).await
    }

    async fn back_up(&self, _: &Path) -> Result<BackedUp> {
        if self.is_azure() {
            return blocked(
                "Azure SQL makes backups by itself. Restore one in the Azure portal: open the \
                 database and choose Restore.",
            );
        }
        let mut real = self.connect().await?;
        self.can_copy(&mut real).await?;
        let before = count_rows(&mut real).await?;
        let mut admin = self.connect_to("master").await?;
        let random = Uuid::new_v4().simple().to_string();
        let file = Self::place(
            &mut admin,
            "Backup",
            &format!("dbguard_backup_{random}.bak"),
        )
        .await?;
        self.save_to(&mut admin, &file).await?;
        let after = count_rows(&mut real).await?;
        let name = format!("{}{}", self.prefix, &random[..8]);
        let result = async {
            Self::restore_from(&mut admin, &file, &name).await?;
            verify(
                &before,
                &after,
                &count_rows(&mut self.connect_to(&name).await?).await?,
            )
        }
        .await;
        let mut made = BackedUp {
            server_file: Some(file),
            ..BackedUp::default()
        };
        self.remove_copy(&mut admin, &name).await?;
        match result {
            Ok(counted) => {
                (made.tables, made.rows) = (counted.tables, counted.rows);
                made.compared = counted.compared;
                made.note = "SQL Server keeps this file on its own disk. It is not encrypted by \
                             DBGuard."
                    .into();
                Ok(made)
            }
            Err(e) => {
                self.erase_backup(&made).await?;
                Err(e)
            }
        }
    }

    async fn restore(&self, backup: &BackedUp, _: &Path, name: &str) -> Result<String> {
        let Some(file) = &backup.server_file else {
            return blocked("This backup does not say where its file is.");
        };
        let name = format!("{}_{name}", self.target.database);
        Self::restore_from(&mut self.connect_to("master").await?, file, &name).await?;
        Ok(name)
    }

    async fn erase_backup(&self, backup: &BackedUp) -> Result<()> {
        let Some(file) = &backup.server_file else {
            return Ok(());
        };
        let sql = format!(
            "BACKUP DATABASE model TO DISK = {} WITH COPY_ONLY, INIT, FORMAT",
            literal(file)
        );
        run(&mut self.connect_to("master").await?, &sql).await
    }

    async fn read_schema(&self) -> Result<Vec<Table>> {
        let tables = load_tables(&mut self.connect().await?).await?;
        let names: HashMap<i32, String> = tables.iter().map(|t| (t.id, t.name.clone())).collect();
        Ok(tables
            .into_iter()
            .map(|t| Table {
                links: t
                    .links
                    .iter()
                    .map(|l| Link {
                        columns: l
                            .columns
                            .iter()
                            .map(|&c| t.columns[c].name.clone())
                            .collect(),
                        references_table: names.get(&l.parent).cloned().unwrap_or_default(),
                    })
                    .collect(),
                columns: t
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Column {
                        name: c.name.clone(),
                        data_type: c.full_type.clone(),
                        nullable: c.nullable,
                        primary_key: t.key.contains(&i),
                    })
                    .collect(),
                name: t.name,
            })
            .collect())
    }

    async fn read_rows(&self, select: &Checked, limit: usize) -> Result<Rows> {
        if select.kind() != Kind::Select {
            return blocked("Only SELECT can read rows.");
        }
        if select.table_path().len() > 2 {
            return blocked("Only tables in this database can be read.");
        }
        let mut db = self.connect().await?;
        run(&mut db, "BEGIN TRANSACTION").await?;
        // The server stops by itself after this many rows.
        run(&mut db, &format!("SET ROWCOUNT {}", limit + 1)).await?;
        let mut stream = db.query(select.sql(), &[]).await.reply()?;
        let columns = stream
            .columns()
            .await
            .reply()?
            .unwrap_or_default()
            .iter()
            .map(|c| c.name().to_owned())
            .collect();
        let found = stream.into_first_result().await.reply()?;
        run(&mut db, "ROLLBACK").await?;
        Ok(Rows {
            columns,
            truncated: found.len() > limit,
            rows: found
                .iter()
                .take(limit)
                .map(|row| row.cells().map(|(_, data)| plain_value(data)).collect())
                .collect(),
        })
    }

    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        self.preview_now(change).await
    }

    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        let mut real = self.connect().await?;
        run(&mut real, "BEGIN TRANSACTION").await?;
        if let (Some(migration), Some(approved)) =
            (change.checked().migration(), &change.preview().migration)
        {
            let done = migrate::apply(&mut Open(&mut real), migration, approved).await;
            let work = done.and_then(|done| {
                save_undo(&ChangeSet {
                    migration: Some(done),
                    ..ChangeSet::default()
                })
            });
            return finish(&mut real, work).await;
        }
        let work = measure(&mut real, change.checked(), false).await;
        let work = work.and_then(|applied| {
            if applied.same_effect(change.preview()) {
                return save_undo(&applied);
            }
            Err(Error::Conflict(
                "The data changed after the preview, so nothing was saved. \
                 Ask the agent to send the change again."
                    .into(),
            ))
        });
        finish(&mut real, work).await
    }

    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        let mut real = self.connect().await?;
        run(&mut real, "BEGIN TRANSACTION").await?;
        let work = match &applied.migration {
            Some(done) => migrate::undo(&mut Open(&mut real), done).await,
            None => undo_now(&mut real, applied).await,
        };
        finish(&mut real, work).await
    }

    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        let mut db = self.connect().await?;
        if let Some(done) = &applied.migration {
            return migrate::real_state(&mut Open(&mut db), done).await;
        }
        let tables = load_tables(&mut db).await?;
        let (mut before, mut after) = (true, true);
        for change in &applied.tables {
            let Some(table) = tables.iter().find(|t| t.name == change.table) else {
                return Ok(RealState::Neither);
            };
            let net = change.net();
            let keys: Vec<Row> = net.keys().cloned().collect();
            let real = by_key(table, rows_where(&mut db, table, &table.key, &keys).await?);
            before &= net
                .iter()
                .all(|(key, row)| real.get(key) == row.initial.as_ref());
            after &= net
                .iter()
                .all(|(key, row)| real.get(key) == row.last.as_ref());
        }
        Ok(match (before, after) {
            (true, false) => RealState::Before,
            (false, true) => RealState::After,
            _ => RealState::Neither,
        })
    }

    async fn remove_leftovers(&self) -> Result<()> {
        let mut admin = self.connect_to("master").await?;
        let rows = query(
            &mut admin,
            "SELECT name FROM sys.databases WHERE LEFT(name, LEN(@P1)) = @P1",
            &[Some(self.prefix.clone())],
        )
        .await?;
        for row in &rows {
            self.remove_copy(&mut admin, need(row, 0)?).await?;
        }
        self.erase_backups(&mut admin, &self.prefix).await
    }
}

fn plain_value(data: &ColumnData<'static>) -> Value {
    fn show<T: ToString>(value: &Option<T>, make: fn(String) -> Value) -> Value {
        value.as_ref().map_or(Value::Null, |v| make(v.to_string()))
    }
    match data {
        ColumnData::U8(n) => show(n, Value::Int),
        ColumnData::I16(n) => show(n, Value::Int),
        ColumnData::I32(n) => show(n, Value::Int),
        ColumnData::I64(n) => show(n, Value::Int),
        ColumnData::F32(n) => show(n, Value::Real),
        ColumnData::F64(n) => n.map_or(Value::Null, Value::from),
        ColumnData::Bit(b) => show(b, Value::Text),
        ColumnData::String(t) => show(t, Value::Text),
        ColumnData::Guid(g) => show(g, Value::Text),
        ColumnData::Numeric(n) => show(n, Value::Real),
        ColumnData::Binary(b) => b.as_ref().map_or(Value::Null, |b| Value::Blob(b.to_vec())),
        other => Value::Text(match other {
            ColumnData::Xml(Some(x)) => x.as_ref().as_ref().to_owned(),
            ColumnData::Xml(None) => return Value::Null,
            time => return time_value(time),
        }),
    }
}

fn time_value(data: &ColumnData<'static>) -> Value {
    use tiberius::{FromSql, time::chrono};
    let text = match data {
        ColumnData::Date(_) => chrono::NaiveDate::from_sql(data).map(|t| t.map(|t| t.to_string())),
        ColumnData::Time(_) => chrono::NaiveTime::from_sql(data).map(|t| t.map(|t| t.to_string())),
        ColumnData::DateTimeOffset(_) => chrono::DateTime::<chrono::FixedOffset>::from_sql(data)
            .map(|t| t.map(|t| t.to_string())),
        _ => chrono::NaiveDateTime::from_sql(data).map(|t| t.map(|t| t.to_string())),
    };
    match text {
        Ok(Some(text)) => Value::Text(text),
        Ok(None) => Value::Null,
        Err(e) => Value::Text(format!("({e})")),
    }
}
