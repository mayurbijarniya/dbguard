//! Decides whether a statement is allowed. Anything not recognised is blocked.

use std::ops::ControlFlow;

use sqlparser::{
    ast::{
        AssignmentTarget, Expr, FromTable, Ident, ObjectName, Query, Select, SetExpr, Statement,
        TableFactor, TableObject, TableWithJoins, Visit, Visitor,
    },
    dialect::{
        Dialect as SqlDialect, MsSqlDialect, MySqlDialect, PostgreSqlDialect, SQLiteDialect,
    },
    parser::{Parser, ParserError, ParserOptions},
};

use crate::{
    Error, Result,
    document::Request,
    migration::{self, Bundle, Migration},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Sqlite,
    Postgres,
    Mysql,
    Mssql,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Select,
    Insert,
    Update,
    Delete,
    /// Several steps that change the structure. See [`Checked::migration`].
    Migration,
}

/// A statement that passed a checker. Only [`check`] and [`crate::document::check`]
/// can create one.
#[derive(Debug, Clone)]
pub struct Checked {
    sql: String,
    /// None for MongoDB.
    dialect: Option<Dialect>,
    kind: Kind,
    table: Option<Vec<String>>,
    source: String,
    filter: Option<String>,
    assigned: Vec<String>,
    insert_columns: Vec<String>,
    insert_rows: Option<Vec<Vec<String>>>,
    clock_columns: Vec<String>,
    request: Option<Request>,
    migration: Option<Migration>,
}

impl Checked {
    pub(crate) fn from_document(
        text: &str,
        kind: Kind,
        assigned: Vec<String>,
        request: Request,
    ) -> Self {
        Self {
            sql: text.to_owned(),
            dialect: None,
            kind,
            table: Some(vec![request.collection.clone()]),
            source: String::new(),
            filter: None,
            assigned,
            insert_columns: Vec::new(),
            insert_rows: None,
            clock_columns: Vec::new(),
            request: Some(request),
            migration: None,
        }
    }

    fn from_migration(text: &str, migration: Migration) -> Self {
        Self {
            sql: text.to_owned(),
            dialect: None,
            kind: Kind::Migration,
            table: None,
            source: String::new(),
            filter: None,
            assigned: Vec::new(),
            insert_columns: Vec::new(),
            insert_rows: None,
            clock_columns: Vec::new(),
            request: None,
            migration: Some(migration),
        }
    }

    /// The steps, if this changes the structure.
    pub fn migration(&self) -> Option<&Migration> {
        self.migration.as_ref()
    }

    /// The parts of a MongoDB request. None for SQL.
    pub fn request(&self) -> Option<&Request> {
        self.request.as_ref()
    }
    pub fn dialect(&self) -> Option<Dialect> {
        self.dialect
    }
    pub fn sql(&self) -> &str {
        &self.sql
    }
    pub fn kind(&self) -> Kind {
        self.kind
    }
    /// The one table the statement uses. Only a `SELECT` can have none.
    pub fn table(&self) -> Option<String> {
        self.table.as_ref().map(|parts| parts.join("."))
    }
    /// The same name in parts, such as `["public", "customers"]`.
    pub fn table_path(&self) -> &[String] {
        self.table.as_deref().unwrap_or_default()
    }
    /// The table of an UPDATE or DELETE as written, with its alias.
    pub fn source(&self) -> &str {
        &self.source
    }
    /// The WHERE condition of an UPDATE or DELETE.
    pub fn filter(&self) -> Option<&str> {
        self.filter.as_deref()
    }
    /// Columns an UPDATE sets.
    pub fn assigned(&self) -> &[String] {
        &self.assigned
    }
    /// The column list of an INSERT. Empty when it was left out.
    pub fn insert_columns(&self) -> &[String] {
        &self.insert_columns
    }
    /// The expressions in `INSERT ... VALUES`, or none for `INSERT ... SELECT`.
    pub fn insert_rows(&self) -> Option<&[Vec<String>]> {
        self.insert_rows.as_deref()
    }
    /// Columns the statement fills from the clock, such as `updated_at = now()`.
    pub fn clock_columns(&self) -> &[String] {
        &self.clock_columns
    }
}

pub(crate) const CLOCK: &[&str] = &[
    "current_timestamp",
    "current_date",
    "current_time",
    "localtimestamp",
    "now",
    "date",
    "time",
    "datetime",
    "julianday",
    "unixepoch",
    "strftime",
    "utc_timestamp",
    "getdate",
    "getutcdate",
    "sysdatetime",
    "sysutcdatetime",
    "sysdatetimeoffset",
];

/// Built-in functions that only calculate a value.
pub(crate) const PURE: &[&str] = &[
    "abs",
    "avg",
    "btrim",
    "ceil",
    "ceiling",
    "char_length",
    "coalesce",
    "concat",
    "count",
    "date_trunc",
    "floor",
    "greatest",
    "hex",
    "ifnull",
    "iif",
    "instr",
    "isnull",
    "json_array_length",
    "json_extract",
    "json_remove",
    "json_set",
    "json_type",
    "least",
    "left",
    "len",
    "length",
    "lower",
    "ltrim",
    "max",
    "min",
    "mod",
    "nullif",
    "power",
    "replace",
    "right",
    "round",
    "rtrim",
    "sign",
    "substr",
    "substring",
    "sum",
    "total",
    "trim",
    "typeof",
    "upper",
];

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// Keeps the escapes in quoted text. Without them, the parser can print text such
/// as `'a\'' DROP TABLE b --'` in a way that ends the quotes too early.
pub(crate) fn parse(
    dialect: &dyn SqlDialect,
    sql: &str,
) -> std::result::Result<Vec<Statement>, ParserError> {
    Parser::new(dialect)
        .with_options(ParserOptions::new().with_unescape(false))
        .try_with_sql(sql)?
        .parse_statements()
}

/// The real name, without quotes and escapes.
pub(crate) fn plain(ident: &Ident) -> String {
    let end = match ident.quote_style {
        Some('[') => ']',
        Some(quote) => quote,
        None => return ident.value.clone(),
    };
    ident
        .value
        .replace(&format!("{end}{end}"), &end.to_string())
}

pub(crate) fn parser_for(dialect: Dialect) -> &'static dyn SqlDialect {
    match dialect {
        Dialect::Sqlite => &SQLiteDialect {},
        Dialect::Postgres => &PostgreSqlDialect {},
        Dialect::Mysql => &MySqlDialect {},
        Dialect::Mssql => &MsSqlDialect {},
    }
}

/// One statement about rows, or a migration.
pub fn check(statement: &str, dialect: Dialect) -> Result<Checked> {
    if Bundle::read(statement).is_none() {
        let one = check_one(statement, dialect);
        let about_rows = ["select", "insert", "update", "delete", "with", "replace"];
        let first = statement.split_whitespace().next().unwrap_or_default();
        if one.is_ok() || about_rows.contains(&first.to_lowercase().as_str()) {
            // The text may still be a script that starts with rows.
            return match one {
                Ok(checked) => Ok(checked),
                Err(e) => migration::check(statement, dialect)
                    .map(|m| Checked::from_migration(statement, m))
                    .map_err(|_| e),
            };
        }
    }
    migration::check(statement, dialect).map(|m| Checked::from_migration(statement, m))
}

fn check_one(statement: &str, dialect: Dialect) -> Result<Checked> {
    let sql = statement.trim().trim_end_matches(';').trim_end();
    if sql.len() > 100_000 {
        return blocked("The statement is longer than 100,000 characters.");
    }
    // MySQL runs the text inside these comments, but parsers may skip it.
    if dialect == Dialect::Mysql && (sql.contains("/*!") || sql.contains("/*M!")) {
        return blocked("MySQL version comments (/*! ... */) are not allowed.");
    }

    let parser = parser_for(dialect);
    let mut statements = parse(parser, sql)
        .map_err(|e| Error::Blocked(format!("DBGuard could not understand this SQL: {e}")))?;
    if statements.len() != 1 {
        return blocked("Send exactly one statement at a time.");
    }
    let statement = statements.remove(0);
    // DBGuard and its connectors reuse text that the parser prints, so that text
    // must mean exactly what was checked.
    let printed = statement.to_string();
    if parse(parser, &printed).ok().as_deref() != Some(std::slice::from_ref(&statement)) {
        return blocked("DBGuard could not read this SQL reliably. Write it in a simpler way.");
    }

    let (kind, clock_columns) = match &statement {
        Statement::Query(_) => (Kind::Select, vec![]),
        Statement::Insert(_) => (Kind::Insert, check_insert(&statement)?),
        Statement::Update(_) => (Kind::Update, check_update(&statement)?),
        Statement::Delete(_) => {
            check_delete(&statement)?;
            (Kind::Delete, vec![])
        }
        _ => return blocked("Only SELECT, INSERT, UPDATE and DELETE are allowed."),
    };

    let mut assigned = Vec::new();
    let mut insert_columns = Vec::new();
    let mut insert_rows = None;
    if let Statement::Insert(insert) = &statement {
        for column in &insert.columns {
            insert_columns.push(last_name(column)?);
        }
        if let Some(SetExpr::Values(values)) = insert.source.as_ref().map(|s| s.body.as_ref()) {
            let as_text = |row: &[Expr]| row.iter().map(ToString::to_string).collect();
            insert_rows = Some(values.rows.iter().map(|row| as_text(row)).collect());
        }
    }
    let (source, filter) = match &statement {
        Statement::Update(update) => {
            for assignment in &update.assignments {
                if let AssignmentTarget::ColumnName(name) = &assignment.target {
                    assigned.push(last_name(name)?);
                }
            }
            (update.table.to_string(), update.selection.as_ref())
        }
        Statement::Delete(delete) => {
            let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
            (from[0].to_string(), delete.selection.as_ref())
        }
        _ => (String::new(), None),
    };
    let filter = filter.map(ToString::to_string);

    let mut walk = Walk {
        // PostgreSQL reads names without quotes as lower case.
        lower_case: dialect == Dialect::Postgres,
        needs_as: dialect == Dialect::Mssql,
        ..Walk::default()
    };
    if let ControlFlow::Break(message) = statement.visit(&mut walk) {
        return blocked(message);
    }
    if kind != Kind::Select && walk.table.is_none() {
        return blocked("DBGuard could not tell which table this changes.");
    }
    // Running the text that the parser prints means that the server sees the
    // same single statement. See also `needs_as` below.
    let sql = if dialect == Dialect::Mssql {
        printed
    } else {
        sql.to_owned()
    };
    Ok(Checked {
        sql,
        dialect: Some(dialect),
        kind,
        table: walk.table,
        source,
        filter,
        assigned,
        insert_columns,
        insert_rows,
        clock_columns,
        request: None,
        migration: None,
    })
}

fn check_insert(statement: &Statement) -> Result<Vec<String>> {
    let Statement::Insert(insert) = statement else {
        return blocked("Expected INSERT.");
    };
    if insert.or.is_some() || insert.ignore || insert.replace_into || insert.on.is_some() {
        return blocked(
            "INSERT with a conflict rule (OR, IGNORE, REPLACE, ON CONFLICT) is not allowed.",
        );
    }
    if insert.overwrite || insert.partitioned.is_some() || !insert.after_columns.is_empty() {
        return blocked("This form of INSERT is not supported.");
    }
    if insert.returning.is_some() {
        return blocked("RETURNING is not supported.");
    }
    if !matches!(insert.table, TableObject::TableName(_)) {
        return blocked("INSERT must name one table.");
    }
    if !insert.assignments.is_empty() {
        return blocked("Use INSERT ... VALUES instead of INSERT ... SET.");
    }

    let mut clock = Vec::new();
    if let Some(source) = &insert.source {
        let uses_clock = match source.body.as_ref() {
            SetExpr::Values(values) => {
                for row in &values.rows {
                    for (i, expr) in row.iter().enumerate().filter(|(_, e)| has_clock(*e)) {
                        let Some(column) = insert.columns.get(i) else {
                            return blocked(format!(
                                "List the column names when inserting a time such as {expr}."
                            ));
                        };
                        clock.push(last_name(column)?);
                    }
                }
                false
            }
            _ => has_clock(source.as_ref()),
        };
        if uses_clock {
            return blocked("INSERT ... SELECT cannot use the current time.");
        }
    }
    Ok(clock)
}

fn check_update(statement: &Statement) -> Result<Vec<String>> {
    let Statement::Update(update) = statement else {
        return blocked("Expected UPDATE.");
    };
    if update.or.is_some() || update.from.is_some() {
        return blocked("UPDATE OR ... and UPDATE ... FROM are not allowed.");
    }
    if update.returning.is_some() || update.output.is_some() {
        return blocked("RETURNING is not supported.");
    }
    if update.limit.is_some() || !update.order_by.is_empty() {
        return blocked("UPDATE with LIMIT or ORDER BY is not allowed.");
    }
    plain_table(&update.table)?;

    let mut clock = Vec::new();
    for assignment in &update.assignments {
        let AssignmentTarget::ColumnName(name) = &assignment.target else {
            return blocked("Set one column at a time.");
        };
        if has_clock(&assignment.value) {
            clock.push(last_name(name)?);
        }
    }
    Ok(clock)
}

fn check_delete(statement: &Statement) -> Result<()> {
    let Statement::Delete(delete) = statement else {
        return blocked("Expected DELETE.");
    };
    if !delete.tables.is_empty() || delete.using.is_some() {
        return blocked("DELETE from several tables is not allowed.");
    }
    if delete.returning.is_some() || delete.output.is_some() {
        return blocked("RETURNING is not supported.");
    }
    if delete.limit.is_some() || !delete.order_by.is_empty() {
        return blocked("DELETE with LIMIT or ORDER BY is not allowed.");
    }
    let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &delete.from;
    match from.as_slice() {
        [table] => plain_table(table),
        _ => blocked("DELETE must name one table."),
    }
}

fn plain_table(table: &TableWithJoins) -> Result<()> {
    if table.joins.is_empty() && matches!(table.relation, TableFactor::Table { .. }) {
        Ok(())
    } else {
        blocked("Joins are not allowed. Use one table.")
    }
}

fn last_name(name: &ObjectName) -> Result<String> {
    name.0
        .last()
        .and_then(|part| part.as_ident())
        .map(plain)
        .ok_or_else(|| Error::Blocked(format!("Unsupported name: {name}")))
}

fn has_clock<V: Visit>(node: &V) -> bool {
    struct Finder;
    impl Visitor for Finder {
        type Break = ();
        fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
            match expr {
                Expr::Function(f)
                    if CLOCK.contains(&f.name.to_string().to_lowercase().as_str()) =>
                {
                    ControlFlow::Break(())
                }
                _ => ControlFlow::Continue(()),
            }
        }
    }
    node.visit(&mut Finder).is_break()
}

/// Walks the whole statement, subqueries included.
#[derive(Default)]
struct Walk {
    table: Option<Vec<String>>,
    statements: usize,
    lower_case: bool,
    needs_as: bool,
}

impl Visitor for Walk {
    type Break = String;

    fn pre_visit_statement(&mut self, _: &Statement) -> ControlFlow<String> {
        self.statements += 1;
        if self.statements > 1 {
            return ControlFlow::Break(
                "A statement inside another statement is not allowed.".into(),
            );
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_query(&mut self, query: &Query) -> ControlFlow<String> {
        if query.with.is_some() || !query.locks.is_empty() || query.for_clause.is_some() {
            return ControlFlow::Break("WITH and row-locking queries are not allowed.".into());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_select(&mut self, select: &Select) -> ControlFlow<String> {
        if select.into.is_some() {
            return ControlFlow::Break("SELECT INTO creates a table, so it is not allowed.".into());
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, factor: &TableFactor) -> ControlFlow<String> {
        match factor {
            // T-SQL needs no semicolon, so in `SELECT * FROM a SHUTDOWN` the last
            // word is a name to this parser, but a command to the server.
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
            TableFactor::Table { args: None, .. } | TableFactor::Derived { .. } => {
                ControlFlow::Continue(())
            }
            _ => ControlFlow::Break("Table functions are not allowed.".into()),
        }
    }

    fn pre_visit_relation(&mut self, relation: &ObjectName) -> ControlFlow<String> {
        let mut parts = Vec::new();
        for part in &relation.0 {
            match part.as_ident() {
                Some(ident) if self.lower_case && ident.quote_style.is_none() => {
                    parts.push(ident.value.to_lowercase());
                }
                Some(ident) => parts.push(plain(ident)),
                None => return ControlFlow::Break(format!("Unsupported table name: {relation}")),
            }
        }
        match &self.table {
            Some(seen) if *seen != parts => ControlFlow::Break(format!(
                "Use one table per statement. This uses {} and {}.",
                seen.join("."),
                parts.join(".")
            )),
            _ => {
                self.table = Some(parts);
                ControlFlow::Continue(())
            }
        }
    }

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<String> {
        if let Expr::Function(function) = expr {
            let name = function.name.to_string().to_lowercase();
            if !PURE.contains(&name.as_str()) && !CLOCK.contains(&name.as_str()) {
                return ControlFlow::Break(format!(
                    "The function {name} is not on the allowed list, because it could do hidden work."
                ));
            }
        }
        ControlFlow::Continue(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(sql: &str) -> Checked {
        for dialect in [Dialect::Postgres, Dialect::Mysql] {
            check(sql, dialect).unwrap_or_else(|e| panic!("{dialect:?}: {sql}: {e}"));
        }
        check(sql, Dialect::Sqlite).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    #[test]
    fn allows_simple_statements() {
        assert_eq!(
            ok("DELETE FROM customers WHERE active = false;").table(),
            Some("customers".to_owned())
        );
        assert_eq!(ok("SELECT count(*) FROM customers").kind(), Kind::Select);
        ok("UPDATE customers SET name = upper(name) WHERE id IN (1, 2)");
        ok("INSERT INTO customers (id, name) VALUES (1, 'a;b'), (2, NULL)");
    }

    #[test]
    fn finds_columns_set_from_the_clock() {
        let update = ok("UPDATE t SET a = 1, seen = CURRENT_TIMESTAMP WHERE id = 1");
        assert_eq!(update.clock_columns(), ["seen"]);
        let insert = ok("INSERT INTO t (id, made) VALUES (1, CURRENT_TIMESTAMP)");
        assert_eq!(insert.clock_columns(), ["made"]);
    }

    #[test]
    fn blocks_everything_else() {
        for sql in [
            "",
            "not sql",
            "DELETE FROM a; DELETE FROM b",
            "TRUNCATE TABLE customers",
            "PRAGMA foreign_keys = OFF",
            "ATTACH DATABASE 'x.db' AS x",
            "BEGIN",
            "SELECT pg_terminate_backend(1)",
            "SELECT load_extension('x')",
            "SELECT * FROM a, b",
            "SELECT * FROM a JOIN b ON a.id = b.id",
            "SELECT * INTO b FROM a",
            "WITH x AS (DELETE FROM a RETURNING *) SELECT * FROM x",
            "UPDATE a SET x = 1 WHERE id IN (SELECT id FROM b)",
            "UPDATE a SET x = evil(1)",
            "UPDATE a SET x = 1 FROM b",
            "DELETE FROM a WHERE id = 1 RETURNING *",
            "DELETE FROM a USING b WHERE a.id = b.id",
            "INSERT INTO a (id) VALUES (random())",
            "INSERT INTO a (id) VALUES (1) ON CONFLICT DO NOTHING",
            "REPLACE INTO a (id) VALUES (1)",
            "INSERT OR REPLACE INTO a (id) VALUES (1)",
            "INSERT INTO a VALUES (1, CURRENT_TIMESTAMP)",
        ] {
            for dialect in [Dialect::Sqlite, Dialect::Postgres, Dialect::Mysql] {
                assert!(
                    matches!(check(sql, dialect), Err(Error::Blocked(_))),
                    "{dialect:?} allowed: {sql}"
                );
            }
        }
        assert!(check("DELETE FROM a /*! WHERE id = 1 */", Dialect::Mysql).is_err());
    }

    #[test]
    fn finds_hidden_statements_without_semicolons() {
        for (sql, printed) in [
            ("DELETE FROM a WHERE id = 1", "DELETE FROM a WHERE id = 1"),
            (
                "UPDATE [a b] SET x = getdate()",
                "UPDATE [a b] SET x = getdate()",
            ),
        ] {
            assert_eq!(check(sql, Dialect::Mssql).unwrap().sql(), printed);
        }
        for sql in [
            "DELETE FROM a COMMIT",
            "SELECT * FROM a SHUTDOWN",
            "SELECT * FROM (SELECT * FROM a) SHUTDOWN",
            "UPDATE a COMMIT SET x = 1",
            "DELETE FROM a WHERE id = 1 COMMIT",
            "DELETE FROM a WHERE id = 1 DROP TABLE b",
            "UPDATE a SET x = 1 EXEC evil",
            "SELECT 1 AS x EXEC evil",
            "SELECT * FROM a WITH (NOLOCK)",
            "EXEC evil",
            "DELETE FROM a OUTPUT deleted.*",
        ] {
            assert!(check(sql, Dialect::Mssql).is_err(), "allowed: {sql}");
        }
        // Here the server sees `AS SHUTDOWN`, which is an error, not a command.
        let odd = check("SELECT 1 SHUTDOWN", Dialect::Mssql).unwrap();
        assert_eq!(odd.sql(), "SELECT 1 AS SHUTDOWN");
    }

    #[test]
    fn printed_text_never_differs_from_what_was_checked() {
        // The parts that the connectors reuse keep their escapes.
        for filter in [
            r"b = 'it''s'",
            r"b = 'x\\'' OR c() --'",
            r"b = 'x\'' DROP TABLE c --'",
            r"b = 'two''''quotes'",
        ] {
            let sql = format!("DELETE FROM a WHERE {filter}");
            for dialect in [Dialect::Sqlite, Dialect::Postgres, Dialect::Mssql] {
                assert_eq!(check(&sql, dialect).unwrap().filter(), Some(filter));
            }
            // MySQL reads a backslash as an escape, so there the same text can be
            // an error. It must never become a different filter.
            if let Ok(checked) = check(&sql, Dialect::Mysql) {
                assert_eq!(checked.filter(), Some(filter));
            }
        }
        for sql in [
            "DELETE FROM a WHERE [x]] = 1 DROP TABLE b --] = 1",
            "DELETE FROM a WHERE x = N'y'' DROP TABLE b --'",
            r"DELETE FROM a WHERE x = N'y\'' DROP TABLE b --'",
            "UPDATE [a]] SET x = 1 DROP TABLE b --] SET y = 1",
        ] {
            assert_eq!(check(sql, Dialect::Mssql).unwrap().sql(), sql);
        }
        // Names lose their escapes when DBGuard looks them up.
        for (sql, dialect, table, column) in [
            ("UPDATE [a ]]b] SET [c]]] = 1", Dialect::Mssql, "a ]b", "c]"),
            (
                r#"UPDATE "A""b" SET "c""" = 1"#,
                Dialect::Postgres,
                "A\"b",
                "c\"",
            ),
            ("UPDATE `A``b` SET `c``` = 1", Dialect::Mysql, "A`b", "c`"),
        ] {
            let odd = check(sql, dialect).unwrap();
            assert_eq!(odd.table().as_deref(), Some(table));
            assert_eq!(odd.assigned(), [column]);
        }
    }
}
