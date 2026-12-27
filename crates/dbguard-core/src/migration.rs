//! Changes to the structure of a database, such as the ones in migration files.
//!
//! A migration is a list of steps. Each step was recognised by [`check`], and
//! everything that is not recognised is blocked, just like single statements.

use std::{
    ops::ControlFlow,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use sqlparser::{
    ast::{
        AlterColumnOperation, AlterTableOperation, Expr, FromTable, ObjectName, ObjectType, Query,
        RenameTableNameKind, Select, Statement, TableFactor, TableObject,
        UserDefinedTypeRepresentation, Visit, Visitor,
    },
    dialect::Dialect as SqlDialect,
    tokenizer::{Token, Tokenizer},
};

use crate::{
    Error, Result,
    check::{CLOCK, Dialect, PURE, parse, parser_for, plain},
};

const MAX_TEXT: usize = 700_000;
const MAX_STEPS: usize = 500;
const BREAKPOINT: &str = "--> statement-breakpoint";

/// A program that keeps a list of the migrations a database already has.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Tool {
    Prisma,
    Drizzle,
    Supabase,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::Prisma => "Prisma",
            Tool::Drizzle => "Drizzle",
            Tool::Supabase => "Supabase",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub name: String,
    /// SHA-256 of the file, which the tools use to notice edited files.
    pub checksum: String,
    /// Drizzle orders its files by this time.
    pub when: i64,
    pub sql: String,
}

/// The files that are sent as one change. DBGuard itself makes this from a
/// project folder, and it is what the history keeps as the statement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Bundle {
    pub tool: Tool,
    pub migrations: Vec<File>,
    /// What looks wrong between the files and the database's own list.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl Bundle {
    pub fn to_text(&self) -> Result<String> {
        serde_json::to_string(self).map_err(|e| Error::Storage(e.to_string()))
    }

    pub fn read(text: &str) -> Option<Self> {
        if !text.trim_start().starts_with('{') {
            return None;
        }
        serde_json::from_str(text).ok()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepKind {
    /// Changes the structure.
    Structure,
    /// Changes rows of `tables[0]`.
    Rows,
    /// Adds a file to the tool's own list. Its SQL differs per database.
    Record(Tool, Box<File>),
}

/// Table names are as DBGuard shows them: without `public`, `dbo` or `main`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rename {
    Table {
        from: String,
        to: String,
    },
    Column {
        table: String,
        from: String,
        to: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub sql: String,
    pub kind: StepKind,
    pub tables: Vec<String>,
    /// Existing values could be lost, so they are counted before and after.
    pub risky: bool,
    pub renames: Vec<Rename>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    pub steps: Vec<Step>,
    pub tool: Option<Tool>,
    pub files: Vec<String>,
    pub warnings: Vec<String>,
    /// SQLite only: the script turns foreign keys off while it rebuilds tables.
    pub links_off: bool,
}

impl Migration {
    pub fn changes_rows(&self) -> bool {
        self.steps.iter().any(|s| s.kind == StepKind::Rows)
    }
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// Tables in which the tools keep their lists.
pub fn is_record_table(name: &str) -> bool {
    let name = name.to_lowercase();
    ["_prisma_migrations", "__drizzle_migrations"].contains(&name.as_str())
        || name.starts_with("drizzle.")
        || name.starts_with("supabase_migrations.")
}

/// The name as DBGuard shows it.
pub fn shown_name(parts: &[String], dialect: Dialect) -> String {
    let usual = match dialect {
        Dialect::Sqlite => "main",
        Dialect::Postgres => "public",
        Dialect::Mssql => "dbo",
        Dialect::Mysql => "",
    };
    match parts {
        [schema, name] if schema.eq_ignore_ascii_case(usual) => name.clone(),
        parts => parts.join("."),
    }
}

struct Reader {
    dialect: Dialect,
}

impl Reader {
    fn parts(&self, name: &ObjectName) -> Result<Vec<String>> {
        name.0
            .iter()
            .map(|part| match part.as_ident() {
                Some(i) if self.dialect == Dialect::Postgres && i.quote_style.is_none() => {
                    Ok(i.value.to_lowercase())
                }
                Some(i) => Ok(plain(i)),
                None => blocked(format!("Unsupported name: {name}")),
            })
            .collect()
    }

    fn table(&self, name: &ObjectName) -> Result<String> {
        let shown = shown_name(&self.parts(name)?, self.dialect);
        if is_record_table(&shown) {
            return blocked(format!(
                "{shown} is the list of finished migrations. Only DBGuard writes to it."
            ));
        }
        Ok(shown)
    }

    fn ident(&self, name: &sqlparser::ast::Ident) -> String {
        match name.quote_style {
            None if self.dialect == Dialect::Postgres => name.value.to_lowercase(),
            _ => plain(name),
        }
    }
}

/// Cuts a script into statements at the semicolons outside of quotes.
fn split(sql: &str, dialect: &dyn SqlDialect) -> Result<Vec<String>> {
    let sql = sql.replace(BREAKPOINT, ";\n");
    let tokens = Tokenizer::new(dialect, &sql)
        .with_unescape(false)
        .tokenize_with_location()
        .map_err(|e| Error::Blocked(format!("DBGuard could not understand this SQL: {e}")))?;
    let mut lines = vec![0];
    lines.extend(sql.match_indices('\n').map(|(i, _)| i + 1));
    // The tokenizer counts characters, and Rust cuts text at bytes.
    let place = |line: u64, column: u64| {
        let start = lines[(line as usize - 1).min(lines.len() - 1)];
        sql[start..]
            .char_indices()
            .nth(column as usize - 1)
            .map_or(sql.len(), |(i, _)| start + i)
    };
    let mut pieces = Vec::new();
    let mut start = None;
    for token in &tokens {
        match &token.token {
            Token::SemiColon => {
                if let Some(from) = start.take() {
                    let to = place(token.span.start.line, token.span.start.column);
                    pieces.push(sql[from..to].trim().to_owned());
                }
            }
            Token::Whitespace(_) | Token::EOF => {}
            _ if start.is_none() => {
                start = Some(place(token.span.start.line, token.span.start.column));
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        pieces.push(sql[from..].trim().to_owned());
    }
    Ok(pieces)
}

/// Prisma wraps its SQL Server files in this. DBGuard always uses one
/// transaction, so the wrapping adds nothing.
fn unwrap_prisma(sql: &str) -> &str {
    const START: &[&str] = &["BEGIN", "TRY", "BEGIN", "TRAN;"];
    const END: &[&str] = &[
        "COMMIT",
        "TRAN;",
        "END",
        "TRY",
        "BEGIN",
        "CATCH",
        "IF",
        "@@TRANCOUNT",
        ">",
        "0",
        "BEGIN",
        "ROLLBACK",
        "TRAN;",
        "END;",
        "THROW",
        "END",
        "CATCH",
    ];
    let mut inner = sql.trim();
    for word in START {
        match inner.strip_prefix(word) {
            Some(rest) => inner = rest.trim_start(),
            None => return sql,
        }
    }
    for word in END.iter().rev() {
        match inner.strip_suffix(word) {
            Some(rest) => inner = rest.trim_end(),
            None => return sql,
        }
    }
    inner
}

/// Functions that only make a value, and are common in table definitions.
const MAKES_A_VALUE: &[&str] = &[
    "array_agg",
    "array_length",
    "auth.email",
    "auth.jwt",
    "auth.role",
    "auth.uid",
    "bin_to_uuid",
    "cardinality",
    "char",
    "chr",
    "concat_ws",
    "convert",
    "current_setting",
    "date_part",
    "datename",
    "datepart",
    "encode",
    "format",
    "gen_random_bytes",
    "gen_random_uuid",
    "group_concat",
    "initcap",
    "isjson",
    "isnumeric",
    "json_array",
    "json_build_array",
    "json_build_object",
    "json_object",
    "json_quote",
    "json_valid",
    "jsonb_agg",
    "jsonb_array_length",
    "jsonb_build_array",
    "jsonb_build_object",
    "jsonb_set",
    "jsonb_typeof",
    "lpad",
    "md5",
    "newid",
    "newsequentialid",
    "nextval",
    "num_nonnulls",
    "num_nulls",
    "position",
    "random",
    "randomblob",
    "rank",
    "regexp_replace",
    "row_number",
    "rpad",
    "setweight",
    "split_part",
    "string_agg",
    "strpos",
    "to_char",
    "to_date",
    "to_json",
    "to_jsonb",
    "to_timestamp",
    "to_tsvector",
    "translate",
    "unhex",
    "uuid",
    "uuid_generate_v4",
    "uuid_to_bin",
    "uuidv4",
    "uuidv7",
    "year",
    "month",
    "day",
];

/// Refuses hidden work anywhere inside a step.
struct Walk {
    statements: usize,
    needs_as: bool,
}

impl Visitor for Walk {
    type Break = String;

    fn pre_visit_statement(&mut self, _: &Statement) -> ControlFlow<String> {
        self.statements += 1;
        match self.statements {
            1 => ControlFlow::Continue(()),
            _ => ControlFlow::Break("A statement inside another statement is not allowed.".into()),
        }
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<String> {
        if !query.locks.is_empty() || query.for_clause.is_some() {
            return ControlFlow::Break("Row-locking queries are not allowed.".into());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<String> {
        if select.into.is_some() {
            return ControlFlow::Break("SELECT INTO is not allowed. Use CREATE TABLE.".into());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<String> {
        match factor {
            TableFactor::Table {
                alias: Some(alias), ..
            }
            | TableFactor::Derived {
                alias: Some(alias), ..
            } if self.needs_as && !alias.explicit => ControlFlow::Break(format!(
                "Write AS before the name {}, or remove it.",
                alias.name
            )),
            TableFactor::Table { with_hints, .. } if !with_hints.is_empty() => {
                ControlFlow::Break("Table hints are not allowed.".into())
            }
            TableFactor::Table { args: None, .. }
            | TableFactor::Derived { .. }
            | TableFactor::NestedJoin { .. } => ControlFlow::Continue(()),
            _ => ControlFlow::Break("Table functions are not allowed.".into()),
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<String> {
        if let Expr::Function(function) = expr {
            let name = function.name.to_string().to_lowercase().replace('"', "");
            let name = name.strip_prefix("extensions.").unwrap_or(&name);
            if ![PURE, CLOCK, MAKES_A_VALUE]
                .iter()
                .any(|l| l.contains(&name))
            {
                return ControlFlow::Break(format!(
                    "The function {name} is not on the allowed list, because it could do hidden work."
                ));
            }
        }
        ControlFlow::Continue(())
    }
}

enum Read {
    Step(Step),
    /// Allowed, and without a meaning here.
    Nothing,
}

fn read_statement(statement: &Statement, sql: String, r: &Reader) -> Result<Read> {
    let mut walk = Walk {
        statements: 0,
        needs_as: r.dialect == Dialect::Mssql,
    };
    if let ControlFlow::Break(message) = statement.visit(&mut walk) {
        return blocked(message);
    }
    let mut tables = Vec::new();
    let mut renames = Vec::new();
    let mut risky = false;
    let mut kind = StepKind::Structure;
    match statement {
        Statement::CreateTable(t) => {
            if t.temporary || t.external || t.or_replace {
                return blocked("Only normal tables can be created.");
            }
            if t.query.is_some() || t.like.is_some() || t.clone.is_some() {
                return blocked("Write the columns of a new table out instead of copying a table.");
            }
            if t.inherits.is_some() || t.partition_of.is_some() {
                return blocked("Partitions and inherited tables are not supported.");
            }
            tables.push(r.table(&t.name)?);
        }
        Statement::CreateIndex(i) => {
            if i.concurrently {
                return blocked(
                    "Remove CONCURRENTLY. DBGuard saves a migration all at once, and that \
                     cannot be done together.",
                );
            }
            tables.push(r.table(&i.table_name)?);
        }
        Statement::AlterTable(alter) => {
            let table = r.table(&alter.name)?;
            for operation in &alter.operations {
                risky |= read_operation(operation, &table, &mut renames, r)?;
            }
            tables.push(table);
        }
        Statement::RenameTable(list) => {
            for rename in list {
                let (from, to) = (r.table(&rename.old_name)?, r.table(&rename.new_name)?);
                tables.push(from.clone());
                renames.push(Rename::Table { from, to });
            }
        }
        Statement::Drop {
            object_type,
            names,
            temporary,
            table,
            ..
        } => {
            if *temporary {
                return blocked("Temporary tables are not supported.");
            }
            match object_type {
                ObjectType::Table => {
                    risky = true;
                    for name in names {
                        tables.push(r.table(name)?);
                    }
                }
                ObjectType::Schema => {
                    return blocked("Drop the tables of a schema one by one first.");
                }
                ObjectType::Index
                | ObjectType::View
                | ObjectType::MaterializedView
                | ObjectType::Type
                | ObjectType::Sequence => {
                    if let Some(table) = table {
                        tables.push(r.table(table)?);
                    }
                }
                other => return blocked(format!("DROP {other} is not allowed.")),
            }
        }
        Statement::CreateType { representation, .. } => {
            if !matches!(
                representation,
                Some(
                    UserDefinedTypeRepresentation::Enum { .. }
                        | UserDefinedTypeRepresentation::Composite { .. }
                )
            ) {
                return blocked("Only enum and composite types can be created.");
            }
        }
        Statement::CreateView(view) => {
            if view.temporary {
                return blocked("Temporary views are not supported.");
            }
        }
        Statement::AlterType(_)
        | Statement::CreateSchema { .. }
        | Statement::CreateExtension(_)
        | Statement::CreatePolicy(_)
        | Statement::AlterPolicy(_)
        | Statement::DropPolicy(_)
        | Statement::AlterIndex { .. }
        | Statement::Comment { .. } => {}
        Statement::Insert(insert) => {
            let TableObject::TableName(name) = &insert.table else {
                return blocked("INSERT must name one table.");
            };
            // REPLACE deletes rows, and nothing would show that.
            if insert.replace_into || insert.or.is_some() {
                return blocked("INSERT OR ... and REPLACE are not allowed.");
            }
            kind = StepKind::Rows;
            tables.push(r.table(name)?);
        }
        Statement::Update(update) => {
            let TableFactor::Table { name, .. } = &update.table.relation else {
                return blocked("UPDATE must name one table.");
            };
            if !update.table.joins.is_empty() {
                return blocked("UPDATE with a join is not allowed. Use a subquery.");
            }
            kind = StepKind::Rows;
            risky = true;
            tables.push(r.table(name)?);
        }
        Statement::Delete(delete) => {
            let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
            let [table] = from.as_slice() else {
                return blocked("DELETE must name one table.");
            };
            let TableFactor::Table { name, .. } = &table.relation else {
                return blocked("DELETE must name one table.");
            };
            if !delete.tables.is_empty() || !table.joins.is_empty() {
                return blocked("DELETE from several tables is not allowed.");
            }
            kind = StepKind::Rows;
            risky = true;
            tables.push(r.table(name)?);
        }
        // One transaction holds the whole migration anyway.
        Statement::StartTransaction { statements, .. } if statements.is_empty() => {
            return Ok(Read::Nothing);
        }
        Statement::Commit { end: false, .. } => return Ok(Read::Nothing),
        Statement::Query(_) => {
            return blocked("A migration cannot read rows. Send a SELECT by itself.");
        }
        _ => {
            let words: Vec<_> = sql.split_whitespace().take(2).collect();
            return blocked(format!(
                "{} is not supported in a migration. Functions, triggers, permissions and \
                 settings could do hidden work, so run them yourself.",
                words.join(" ").to_uppercase()
            ));
        }
    }
    Ok(Read::Step(Step {
        sql,
        kind,
        tables,
        risky,
        renames,
    }))
}

/// Whether the operation could lose values.
fn read_operation(
    operation: &AlterTableOperation,
    table: &str,
    renames: &mut Vec<Rename>,
    r: &Reader,
) -> Result<bool> {
    use AlterTableOperation as Op;
    let column = |from: &sqlparser::ast::Ident, to: &sqlparser::ast::Ident| Rename::Column {
        table: table.to_owned(),
        from: r.ident(from),
        to: r.ident(to),
    };
    Ok(match operation {
        Op::DropColumn { .. } | Op::ModifyColumn { .. } => true,
        Op::AlterColumn { op, .. } => matches!(op, AlterColumnOperation::SetDataType { .. }),
        Op::ChangeColumn {
            old_name, new_name, ..
        } => {
            if old_name != new_name {
                renames.push(column(old_name, new_name));
            }
            true
        }
        Op::RenameColumn {
            old_column_name,
            new_column_name,
        } => {
            renames.push(column(old_column_name, new_column_name));
            false
        }
        Op::RenameTable { table_name } => {
            let (RenameTableNameKind::As(name) | RenameTableNameKind::To(name)) = table_name;
            let mut to = r.table(name)?;
            // PostgreSQL keeps the table in its schema.
            if let (Some((schema, _)), false) = (table.rsplit_once('.'), to.contains('.')) {
                to = format!("{schema}.{to}");
            }
            renames.push(Rename::Table {
                from: table.to_owned(),
                to,
            });
            false
        }
        Op::AddConstraint { .. }
        | Op::AddColumn { .. }
        | Op::DropConstraint { .. }
        | Op::DropPrimaryKey { .. }
        | Op::DropForeignKey { .. }
        | Op::DropIndex { .. }
        | Op::RenameConstraint { .. }
        | Op::EnableRowLevelSecurity
        | Op::DisableRowLevelSecurity
        | Op::ForceRowLevelSecurity
        | Op::NoForceRowLevelSecurity
        | Op::Algorithm { .. }
        | Op::Lock { .. } => false,
        other => {
            return blocked(format!(
                "This part of ALTER TABLE is not supported: {other}"
            ));
        }
    })
}

/// Drizzle names the sequence of an identity column, as PostgreSQL allows but
/// the parser does not. Only the parser gets this text. The database still gets
/// the original, and accepts just one statement in it.
fn without_sequence_name(sql: &str) -> String {
    const MARK: &str = "as identity (sequence name \"";
    let mut text = sql.to_owned();
    while let Some(at) = text.to_ascii_lowercase().find(MARK) {
        let start = at + "as identity (".len();
        let mut end = at + MARK.len();
        // `"name"` or `"schema"."name"`
        loop {
            let Some(close) = text[end..].find('"') else {
                return sql.to_owned();
            };
            end += close + 1;
            match text[end..].strip_prefix(".\"") {
                Some(_) => end += 2,
                None => break,
            }
        }
        text.replace_range(start..end, "");
    }
    text
}

/// Prisma turns links off while it rebuilds a table. True if this does so.
fn read_pragma(text: &str) -> Result<bool> {
    let text = text.to_lowercase();
    let (name, value) = text["pragma".len()..]
        .split_once('=')
        .unwrap_or((&text["pragma".len()..], ""));
    match (name.trim(), value.trim()) {
        ("foreign_keys", "off" | "0" | "false") => Ok(true),
        ("foreign_keys" | "defer_foreign_keys", _) | ("foreign_key_check", "") => Ok(false),
        (other, _) => blocked(format!("PRAGMA {other} is not allowed.")),
    }
}

/// Prisma starts SQL Server files with this. The schema always exists.
const PRISMA_SCHEMA: &str = "IF NOT EXISTS (SELECT * FROM sys.schemas WHERE name = N'dbo') \
     EXEC sp_executesql N'CREATE SCHEMA [dbo];'";

/// The parser does not know the word NONCLUSTERED here, which only says what
/// CREATE INDEX does anyway.
fn plain_index(piece: &str) -> String {
    let words: Vec<_> = piece.split_whitespace().take(4).collect();
    let is = |at: usize, word: &str| words.get(at).is_some_and(|w| w.eq_ignore_ascii_case(word));
    let at = if is(1, "unique") { 2 } else { 1 };
    if !(is(0, "create") && is(at, "nonclustered") && is(at + 1, "index")) {
        return piece.to_owned();
    }
    let word = words[at];
    piece.replacen(word, "", 1)
}

/// T-SQL writes ADD once for several columns, and the parser wants it for each.
fn repeat_add(piece: &str, dialect: &dyn SqlDialect) -> String {
    let words: Vec<_> = piece.split_whitespace().take(4).collect();
    let is_add = matches!(words.as_slice(), [a, t, _, add]
        if a.eq_ignore_ascii_case("alter") && t.eq_ignore_ascii_case("table") && add.eq_ignore_ascii_case("add"));
    let tokens = Tokenizer::new(dialect, piece)
        .with_unescape(false)
        .tokenize();
    let (true, Ok(tokens)) = (is_add, tokens) else {
        return piece.to_owned();
    };
    let mut depth = 0;
    let mut text = String::new();
    for token in tokens {
        match token {
            Token::LParen => depth += 1,
            Token::RParen => depth -= 1,
            _ => {}
        }
        text += &token.to_string();
        if token == Token::Comma && depth == 0 {
            text += " ADD ";
        }
    }
    text
}

fn read_script(sql: &str, dialect: Dialect, into: &mut Migration) -> Result<()> {
    if dialect == Dialect::Mysql && (sql.contains("/*!") || sql.contains("/*M!")) {
        return blocked("MySQL version comments (/*! ... */) are not allowed.");
    }
    let sql = match dialect {
        Dialect::Mssql => unwrap_prisma(sql),
        _ => sql,
    };
    let parser = parser_for(dialect);
    let reader = Reader { dialect };
    for piece in split(sql, parser)? {
        // Supabase writes this at the top. It only affects functions.
        if piece
            .to_lowercase()
            .replace(' ', "")
            .eq("setcheck_function_bodies=off")
        {
            continue;
        }
        if dialect == Dialect::Sqlite && piece.to_lowercase().starts_with("pragma") {
            into.links_off |= read_pragma(&piece)?;
            continue;
        }
        if dialect == Dialect::Mssql && piece == PRISMA_SCHEMA {
            continue;
        }
        let readable = match dialect {
            Dialect::Mssql => repeat_add(&plain_index(&piece), parser),
            _ => without_sequence_name(&piece),
        };
        let mut found = parse(parser, &readable).map_err(|e| {
            let start: String = piece.chars().take(80).collect();
            Error::Blocked(format!("DBGuard could not understand “{start}”: {e}"))
        })?;
        if found.len() != 1 {
            return blocked("Put a semicolon after each statement.");
        }
        let statement = found.remove(0);
        // T-SQL needs no semicolons, so there only the checked text is sent. It
        // also needs a statement of its own for each part of ALTER TABLE.
        let parts = match statement {
            Statement::AlterTable(alter) if dialect == Dialect::Mssql => alter
                .operations
                .iter()
                .map(|operation| {
                    let mut one = alter.clone();
                    one.operations = vec![operation.clone()];
                    Statement::AlterTable(one)
                })
                .collect(),
            other => vec![other],
        };
        for statement in parts {
            let text = if dialect == Dialect::Mssql {
                let printed = statement.to_string();
                if parse(parser, &printed).ok().as_deref() != Some(std::slice::from_ref(&statement))
                {
                    return blocked(
                        "DBGuard could not read this SQL reliably. Write it in a simpler way.",
                    );
                }
                printed
            } else {
                piece.clone()
            };
            if let Read::Step(step) = read_statement(&statement, text, &reader)? {
                into.steps.push(step);
            }
        }
    }
    Ok(())
}

/// Reads a script or a [`Bundle`]. At least one step must change the structure,
/// because a change of rows alone gets a better preview when it is sent alone.
pub fn check(text: &str, dialect: Dialect) -> Result<Migration> {
    if text.len() > MAX_TEXT {
        return blocked("This migration is too long. Send fewer files at once.");
    }
    let mut migration = Migration {
        steps: Vec::new(),
        tool: None,
        files: Vec::new(),
        warnings: Vec::new(),
        links_off: false,
    };
    match Bundle::read(text) {
        Some(bundle) => {
            if bundle.tool == Tool::Supabase && dialect != Dialect::Postgres {
                return blocked("Supabase migrations need PostgreSQL.");
            }
            migration.tool = Some(bundle.tool);
            migration.warnings = bundle.warnings;
            for file in bundle.migrations {
                read_script(&file.sql, dialect, &mut migration)
                    .map_err(|e| Error::Blocked(format!("{}: {e}", file.name)))?;
                migration.files.push(file.name.clone());
                migration.steps.push(Step {
                    sql: String::new(),
                    kind: StepKind::Record(bundle.tool, Box::new(file)),
                    tables: Vec::new(),
                    risky: false,
                    renames: Vec::new(),
                });
            }
        }
        None => {
            read_script(text, dialect, &mut migration)?;
            if !migration
                .steps
                .iter()
                .any(|s| s.kind == StepKind::Structure)
            {
                return blocked("Send exactly one statement at a time.");
            }
        }
    }
    if migration.steps.is_empty() {
        return blocked("This migration is empty.");
    }
    if migration.steps.len() > MAX_STEPS {
        return blocked(format!("A migration can have at most {MAX_STEPS} steps."));
    }
    Ok(migration)
}

// ---- Project folders ----

pub fn sha256(text: &[u8]) -> String {
    let digest = aws_lc_rs::digest::digest(&aws_lc_rs::digest::SHA256, text);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn read_file(name: String, when: i64, path: &Path) -> Result<File> {
    let bytes = std::fs::read(path)
        .map_err(|e| Error::Blocked(format!("Cannot read {}: {e}", path.display())))?;
    let sql = String::from_utf8(bytes)
        .map_err(|_| Error::Blocked(format!("{} is not UTF-8 text.", path.display())))?;
    Ok(File {
        name,
        checksum: sha256(sql.as_bytes()),
        when,
        sql,
    })
}

fn names_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// Finds the migration files of a project. `folder` is the project itself or
/// the folder that holds the migrations.
pub fn read_folder(folder: &Path) -> Result<Bundle> {
    if !folder.is_absolute() {
        return blocked("Send the full path of the project folder.");
    }
    if !folder.is_dir() {
        return blocked(format!("There is no folder {}.", folder.display()));
    }
    const USUAL: &[&str] = &[
        "",
        "prisma/migrations",
        "migrations",
        "drizzle",
        "supabase/migrations",
        "drizzle/migrations",
        "src/db/migrations",
        "db/migrations",
        "src/drizzle",
    ];
    let mut found: Vec<(Tool, PathBuf)> = Vec::new();
    for place in USUAL {
        let path = if place.is_empty() {
            folder.to_owned()
        } else {
            folder.join(place)
        };
        if let Some(tool) = tool_of(&path)? {
            found.push((tool, path));
        }
    }
    match found.as_slice() {
        [] => blocked(
            "No Prisma, Drizzle or Supabase migrations were found there. Send the folder that \
             holds them, or send the SQL with propose_change.",
        ),
        [(tool, path)] => Ok(Bundle {
            tool: *tool,
            migrations: read_tool(*tool, path)?,
            warnings: Vec::new(),
        }),
        several => blocked(format!(
            "There are several migration folders. Send one of them: {}",
            several
                .iter()
                .map(|(_, p)| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn tool_of(path: &Path) -> Result<Option<Tool>> {
    if path.join("meta/_journal.json").is_file() {
        return Ok(Some(Tool::Drizzle));
    }
    let names = names_in(path);
    let has = |name: &String, file: &str| path.join(name).join(file).is_file();
    if names.iter().any(|n| has(n, "snapshot.json")) {
        return blocked(
            "This is Drizzle's newer folder layout, which DBGuard does not know yet. Send the SQL \
             with propose_change.",
        );
    }
    if path.join("migration_lock.toml").is_file() || names.iter().any(|n| has(n, "migration.sql")) {
        return Ok(Some(Tool::Prisma));
    }
    let is_supabase =
        path.ends_with("supabase/migrations") && names.iter().any(|n| supabase_name(n).is_some());
    Ok(is_supabase.then_some(Tool::Supabase))
}

/// `20240101120000_add_users.sql` in its two parts.
fn supabase_name(file: &str) -> Option<(&str, &str)> {
    let (version, name) = file.strip_suffix(".sql")?.split_once('_')?;
    let digits = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
    digits.then_some((version, name))
}

fn read_tool(tool: Tool, path: &Path) -> Result<Vec<File>> {
    let names = names_in(path);
    match tool {
        Tool::Prisma => names
            .into_iter()
            .filter(|n| path.join(n).join("migration.sql").is_file())
            .map(|n| {
                let file = path.join(&n).join("migration.sql");
                read_file(n, 0, &file)
            })
            .collect(),
        Tool::Supabase => names
            .into_iter()
            .filter(|n| supabase_name(n).is_some())
            .map(|n| {
                let file = path.join(&n);
                read_file(n, 0, &file)
            })
            .collect(),
        Tool::Drizzle => {
            #[derive(Deserialize)]
            struct Journal {
                entries: Vec<Entry>,
            }
            #[derive(Deserialize)]
            struct Entry {
                when: i64,
                tag: String,
            }
            let text = std::fs::read_to_string(path.join("meta/_journal.json"))?;
            let journal: Journal = serde_json::from_str(&text)
                .map_err(|e| Error::Blocked(format!("Drizzle's _journal.json is broken: {e}")))?;
            journal
                .entries
                .into_iter()
                .map(|e| {
                    if e.tag.contains(['/', '\\']) {
                        return blocked("Drizzle's _journal.json names a file in another folder.");
                    }
                    let file = path.join(format!("{}.sql", e.tag));
                    read_file(e.tag, e.when, &file)
                })
                .collect()
        }
    }
}

/// The version and name that Supabase keeps for a file.
pub fn supabase_parts(file: &File) -> (&str, &str) {
    supabase_name(&file.name).unwrap_or((&file.name, ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(sql: &str, dialect: Dialect) -> Vec<Step> {
        check(sql, dialect)
            .unwrap_or_else(|e| panic!("{sql}: {e}"))
            .steps
    }

    #[test]
    fn cuts_only_at_real_semicolons() {
        let sql = "-- a; comment\nCREATE TABLE \"a;b\" (x text DEFAULT 'é;''');\n\n/* ; */ \
                   CREATE INDEX i ON \"a;b\" (x);--> statement-breakpoint\nDROP TABLE c";
        let found = steps(sql, Dialect::Postgres);
        assert_eq!(found.len(), 3);
        assert_eq!(found[0].sql, "CREATE TABLE \"a;b\" (x text DEFAULT 'é;''')");
        assert_eq!(found[1].sql, "CREATE INDEX i ON \"a;b\" (x)");
        assert_eq!(found[2].tables, ["c"]);
        assert!(found[2].risky && !found[0].risky);
    }

    #[test]
    fn reads_what_the_tools_write() {
        let prisma = "PRAGMA defer_foreign_keys=ON;\nPRAGMA foreign_keys=OFF;\n\
            CREATE TABLE \"new_User\" (\"id\" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT);\n\
            INSERT INTO \"new_User\" (\"id\") SELECT \"id\" FROM \"User\";\n\
            DROP TABLE \"User\";\nALTER TABLE \"new_User\" RENAME TO \"User\";\n\
            PRAGMA foreign_keys=ON;\nPRAGMA defer_foreign_keys=OFF;";
        let read = check(prisma, Dialect::Sqlite).unwrap();
        assert!(read.links_off && read.changes_rows());
        assert_eq!(read.steps.len(), 4);

        let enums = "BEGIN;\nCREATE TYPE \"Role_new\" AS ENUM ('A', 'B');\n\
            ALTER TABLE \"User\" ALTER COLUMN \"role\" TYPE \"Role_new\" USING (\"role\"::text::\"Role_new\");\n\
            ALTER TYPE \"Role\" RENAME TO \"Role_old\";\nDROP TYPE \"Role_old\";\nCOMMIT;";
        assert_eq!(steps(enums, Dialect::Postgres).len(), 4);

        let identity = "CREATE TABLE \"a\" (\"id\" integer PRIMARY KEY GENERATED ALWAYS AS IDENTITY \
            (sequence name \"public\".\"a_id_seq\" INCREMENT BY 1 MINVALUE 1 START WITH 1 CACHE 1))";
        assert_eq!(steps(identity, Dialect::Postgres)[0].sql, identity);

        let server = "BEGIN TRY\n\nBEGIN TRAN;\n\n-- CreateTable\nCREATE TABLE [dbo].[User] (\n\
            [id] INT NOT NULL IDENTITY(1,1),\n[name] NVARCHAR(1000),\n\
            CONSTRAINT [User_pkey] PRIMARY KEY CLUSTERED ([id])\n);\n\nCOMMIT TRAN;\n\nEND TRY\n\
            BEGIN CATCH\n\nIF @@TRANCOUNT > 0\nBEGIN\n    ROLLBACK TRAN;\nEND;\nTHROW\n\nEND CATCH\n";
        let read = steps(server, Dialect::Mssql);
        assert_eq!((read.len(), read[0].tables[0].as_str()), (1, "User"));
        let several = "ALTER TABLE [dbo].[User] ADD [a] NVARCHAR(10),\n[b] DECIMAL(3,1) NOT NULL CONSTRAINT [d] DEFAULT 1";
        let read = steps(several, Dialect::Mssql);
        assert_eq!(
            read[1].sql,
            "ALTER TABLE [dbo].[User] ADD [b] DECIMAL(3,1) NOT NULL CONSTRAINT [d] DEFAULT 1"
        );
    }

    #[test]
    fn blocks_hidden_work_and_rows_alone() {
        for (sql, why) in [
            (
                "CREATE FUNCTION f() RETURNS int LANGUAGE sql AS 'SELECT 1'",
                "hidden work",
            ),
            ("GRANT ALL ON a TO b", "hidden work"),
            ("CREATE TABLE a (x int DEFAULT evil())", "evil"),
            ("CREATE TABLE a AS SELECT * FROM b", "columns"),
            ("DROP TABLE a; SELECT pg_sleep(1)", "pg_sleep"),
            ("DROP SCHEMA public CASCADE", "one by one"),
            ("DROP DATABASE shop", "DROP DATABASE"),
            ("DROP TABLE _prisma_migrations", "finished migrations"),
            ("CREATE INDEX CONCURRENTLY i ON a (x)", "CONCURRENTLY"),
            ("DELETE FROM a; DELETE FROM b", "one statement"),
            ("TRUNCATE a", "not supported"),
            ("ALTER TABLE a OWNER TO b", "ALTER TABLE"),
        ] {
            let Err(Error::Blocked(message)) = check(sql, Dialect::Postgres) else {
                panic!("allowed: {sql}");
            };
            assert!(message.contains(why), "{sql}: {message}");
        }
        for sql in [
            "ALTER TABLE a ADD x INT DROP TABLE b",
            "CREATE TABLE a (x INT) EXEC evil",
            "DROP TABLE a SHUTDOWN",
        ] {
            assert!(check(sql, Dialect::Mssql).is_err(), "allowed: {sql}");
        }
    }

    #[test]
    fn keeps_what_sql_server_indexes_and_keys_say() {
        let read = |sql: &str| steps(sql, Dialect::Mssql)[0].sql.clone();
        let index = read("CREATE UNIQUE NONCLUSTERED INDEX [i] ON [dbo].[t]([a] DESC)");
        assert_eq!(index, "CREATE UNIQUE INDEX [i] ON [dbo].[t]([a] DESC)");
        // A clustered index is another thing, so it is kept or refused.
        for sql in [
            "CREATE CLUSTERED INDEX [i] ON [dbo].[t]([a])",
            "CREATE TABLE [t] ([a] INT NOT NULL, CONSTRAINT [k] PRIMARY KEY NONCLUSTERED ([a]))",
            "CREATE TABLE [t] ([a] INT NOT NULL, CONSTRAINT [k] UNIQUE CLUSTERED ([a]))",
        ] {
            if let Ok(found) = check(sql, Dialect::Mssql) {
                assert!(
                    found.steps[0].sql.contains("CLUSTERED"),
                    "{}",
                    found.steps[0].sql
                );
            }
        }
    }

    #[test]
    fn reads_the_sql_server_files_of_prisma() {
        let folder = "../dbguard-connectors/tests/projects/sqlserver/prisma-app";
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join(folder);
        let text = read_folder(&folder).unwrap().to_text().unwrap();
        assert_eq!(check(&text, Dialect::Mssql).unwrap().steps.len(), 8);
    }

    #[test]
    fn finds_the_files_of_a_project() {
        let home = tempfile::TempDir::new().unwrap();
        let write = |name: &str, text: &str| {
            let path = home.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        assert!(read_folder(home.path()).is_err());
        write("prisma/migrations/2_b/migration.sql", "DROP TABLE b");
        write("prisma/migrations/1_a/migration.sql", "abc");
        let found = read_folder(home.path()).unwrap();
        assert_eq!(found.tool, Tool::Prisma);
        assert_eq!(found.migrations[0].name, "1_a");
        assert_eq!(
            found.migrations[0].checksum,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(Bundle::read(&found.to_text().unwrap()).unwrap(), found);

        write("supabase/migrations/20240101_x.sql", "DROP TABLE c");
        assert!(read_folder(home.path()).is_err(), "two tools");
        let one = read_folder(&home.path().join("supabase/migrations")).unwrap();
        assert_eq!(supabase_parts(&one.migrations[0]), ("20240101", "x"));

        write("other/drizzle/0000_x.sql", "DROP TABLE d");
        write(
            "other/drizzle/meta/_journal.json",
            r#"{"version":"7","entries":[{"idx":0,"version":"7","when":17,"tag":"0000_x","breakpoints":true}]}"#,
        );
        let found = read_folder(&home.path().join("other")).unwrap();
        assert_eq!((found.tool, found.migrations[0].when), (Tool::Drizzle, 17));
    }
}
