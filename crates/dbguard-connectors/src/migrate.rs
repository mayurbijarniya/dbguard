//! Runs a migration and measures what it did. All SQL databases share this.
//!
//! The structure is read before and after, and values that could be lost are
//! counted. The preview and the real change use the same [`measure`] code.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    future::Future,
    hash::{DefaultHasher, Hash, Hasher},
};

use dbguard_core::{
    Error, Result,
    check::Dialect,
    connector::RealState,
    effect::{Action, Guard, Loss, LossKind, Migrated, StepEffect, StructureChange},
    migration::{
        Bundle, File, Migration, Rename, StepKind, Tool, is_record_table, sha256, shown_name,
        supabase_parts,
    },
};

pub type Texts = Vec<Vec<Option<String>>>;

/// An open connection, with everything as text.
pub trait Session: Send {
    fn dialect(&self) -> Dialect;
    /// Runs one of DBGuard's own queries.
    fn rows(&mut self, sql: &str) -> impl Future<Output = Result<Texts>> + Send;
    /// Runs exactly one statement and returns how many rows it touched. It must
    /// refuse text that holds more than one.
    fn run(&mut self, sql: &str) -> impl Future<Output = Result<u64>> + Send;
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Object {
    kind: String,
    /// The table it belongs to, or empty.
    table: String,
    name: String,
    definition: String,
    /// For a foreign key, the table it points to.
    parent: String,
    /// The table in SQL, quoted. For a view or a type, its own name.
    sql: String,
    /// Names before any renaming.
    old_table: String,
    old_name: String,
    /// The definition with new names, because renaming rewrites it.
    renamed: String,
}

type Id = (String, String, String);

#[derive(Debug, Clone, Default)]
pub struct Structure(BTreeMap<Id, Object>);

fn quote(dialect: Dialect, name: &str) -> String {
    match dialect {
        Dialect::Mysql => format!("`{}`", name.replace('`', "``")),
        Dialect::Mssql => format!("[{}]", name.replace(']', "]]")),
        _ => format!("\"{}\"", name.replace('"', "\"\"")),
    }
}

fn literal(dialect: Dialect, text: &str) -> String {
    let text = text.replace('\'', "''");
    match dialect {
        Dialect::Mysql => format!("'{}'", text.replace('\\', "\\\\")),
        Dialect::Mssql => format!("N'{text}'"),
        _ => format!("'{text}'"),
    }
}

/// These belong to no table.
const ALONE: &[&str] = &["view", "type", "sequence", "schema", "extension"];

/// Shown for a rule without a name of its own.
const UNNAMED: &str = "unnamed ";

/// SQL Server names such rules with random digits, like `FK__orders__user__3A81B327`.
/// They are never the same on the copy and the real database.
fn is_automatic(name: &str) -> bool {
    let digits = name.rsplit_once("__").map_or("", |(_, end)| end);
    ["PK__", "FK__", "UQ__", "DF__", "CK__"]
        .iter()
        .any(|start| name.starts_with(start))
        && [8, 16].contains(&digits.len())
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'A'..=b'F').contains(&b))
}

/// Drops rules whose names are only known to the server.
fn drop_unnamed(o: &Object) -> std::result::Result<String, String> {
    let text = |t: &str| t.replace('\'', "''");
    let (table, definition) = (text(&o.sql), text(&o.definition));
    let source = match o.kind.as_str() {
        "default" => format!(
            "sys.default_constraints WHERE CONCAT(COL_NAME(parent_object_id, parent_column_id), ' ', definition) = N'{definition}' AND"
        ),
        "check rule" => format!("sys.check_constraints WHERE definition = N'{definition}' AND"),
        _ => {
            return Err(format!(
                "SQL Server chose the name of the new {} itself, so DBGuard cannot undo this. With a name of its own it can.",
                o.kind
            ));
        }
    };
    Ok(drop_all(&table, &source))
}

/// `table` is already written for use inside a string.
fn drop_all(table: &str, source: &str) -> String {
    format!(
        "DECLARE @drop nvarchar(max) = (SELECT STRING_AGG(CAST(N'ALTER TABLE {table} DROP CONSTRAINT ' + QUOTENAME(name) AS nvarchar(max)), N'; ') FROM {source} parent_object_id = OBJECT_ID(N'{table}')); EXEC (@drop)"
    )
}

/// Each returns: kind, schema, table, name, definition, parent schema, parent.
fn structure_queries(dialect: Dialect) -> &'static [&'static str] {
    match dialect {
        Dialect::Postgres => &[
            "WITH t AS (
               SELECT c.oid, n.nspname::text AS s, c.relname::text AS r, c.relkind::text AS k,
                      c.relrowsecurity AS secure, c.relforcerowsecurity AS forced
               FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
               WHERE c.relpersistence <> 't' AND n.nspname <> 'information_schema'
                 AND n.nspname !~ '^pg_')
             SELECT 'table', s, r, '', '', NULL, NULL FROM t WHERE k IN ('r', 'p')
             UNION ALL SELECT 'row security', s, r, 'row security',
               CASE WHEN forced THEN 'on, also for the owner' ELSE 'on' END, NULL, NULL
             FROM t WHERE k IN ('r', 'p') AND secure
             UNION ALL SELECT 'column', s, r, a.attname::text,
               format_type(a.atttypid, a.atttypmod)
               || CASE WHEN a.attnotnull THEN ', not null' ELSE '' END
               || CASE a.attidentity WHEN 'a' THEN ', identity' WHEN 'd' THEN ', identity by default'
                  ELSE '' END
               || CASE WHEN d.adbin IS NULL THEN '' WHEN a.attgenerated <> '' THEN ', generated ' ELSE ', default ' END
               || coalesce(pg_get_expr(d.adbin, d.adrelid), ''), NULL, NULL
             FROM t JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum > 0 AND NOT a.attisdropped
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE k IN ('r', 'p')
             UNION ALL SELECT CASE c.contype WHEN 'p' THEN 'primary key' WHEN 'u' THEN 'unique rule'
                 WHEN 'f' THEN 'foreign key' WHEN 'c' THEN 'check rule' ELSE 'exclusion rule' END,
               t.s, t.r, c.conname::text, pg_get_constraintdef(c.oid), p.s, p.r
             FROM t JOIN pg_constraint c ON c.conrelid = t.oid
             LEFT JOIN t p ON p.oid = c.confrelid AND c.confrelid <> 0
             WHERE c.contype IN ('p', 'u', 'f', 'c', 'x')
             UNION ALL SELECT 'index', s, r, i.relname::text, pg_get_indexdef(i.oid), NULL, NULL
             FROM t JOIN pg_index x ON x.indrelid = t.oid JOIN pg_class i ON i.oid = x.indexrelid
             WHERE NOT EXISTS (SELECT FROM pg_constraint c WHERE c.conindid = i.oid
                               AND c.contype IN ('p', 'u', 'x'))
             UNION ALL SELECT 'trigger', s, r, g.tgname::text, pg_get_triggerdef(g.oid), NULL, NULL
             FROM t JOIN pg_trigger g ON g.tgrelid = t.oid AND NOT g.tgisinternal
             UNION ALL SELECT 'policy', s, r, p.polname::text,
               concat_ws(', ', p.polcmd::text, (SELECT string_agg(coalesce(o.rolname, 'public'), ' ' ORDER BY 1)
                   FROM unnest(p.polroles) role LEFT JOIN pg_roles o ON o.oid = role),
                 'using ' || pg_get_expr(p.polqual, p.polrelid),
                 'check ' || pg_get_expr(p.polwithcheck, p.polrelid)), NULL, NULL
             FROM t JOIN pg_policy p ON p.polrelid = t.oid
             UNION ALL SELECT 'view', s, r, '', pg_get_viewdef(t.oid), NULL, NULL
             FROM t WHERE k IN ('v', 'm')
             UNION ALL SELECT 'sequence', s, r, '', '', NULL, NULL FROM t
             WHERE k = 'S' AND NOT EXISTS (SELECT FROM pg_depend d
               WHERE d.classid = 'pg_class'::regclass AND d.objid = t.oid AND d.deptype IN ('a', 'i'))
             UNION ALL SELECT 'type', n.nspname::text, y.typname::text, '',
               coalesce((SELECT string_agg(quote_literal(e.enumlabel), ', ' ORDER BY e.enumsortorder)
                         FROM pg_enum e WHERE e.enumtypid = y.oid),
                        (SELECT string_agg(a.attname || ' ' || format_type(a.atttypid, a.atttypmod), ', '
                                ORDER BY a.attnum)
                         FROM pg_attribute a WHERE a.attrelid = y.typrelid AND a.attnum > 0), ''), NULL, NULL
             FROM pg_type y JOIN pg_namespace n ON n.oid = y.typnamespace
             LEFT JOIN pg_class c ON c.oid = y.typrelid
             WHERE (y.typtype = 'e' OR c.relkind = 'c') AND n.nspname <> 'information_schema'
               AND n.nspname !~ '^pg_'
             UNION ALL SELECT 'schema', '', nspname::text, '', '', NULL, NULL FROM pg_namespace
             WHERE nspname <> 'information_schema' AND nspname !~ '^pg_'
             UNION ALL SELECT 'extension', '', extname::text, '', '', NULL, NULL FROM pg_extension",
        ],
        Dialect::Sqlite => &[
            r"WITH t AS (SELECT name FROM main.sqlite_schema
                         WHERE type = 'table' AND name NOT LIKE 'sqlite\_%' ESCAPE '\')
              SELECT 'table', 'main', name, '', '', NULL, NULL FROM t
              UNION ALL SELECT 'column', 'main', t.name, c.name,
                c.type || CASE WHEN c.pk > 0 THEN ', key' ELSE '' END
                || CASE WHEN c.\x22notnull\x22 THEN ', not null' ELSE '' END
                || coalesce(', default ' || c.dflt_value, '')
                || CASE WHEN c.hidden IN (2, 3) THEN ', generated' ELSE '' END, NULL, NULL
              FROM t, pragma_table_xinfo(t.name) c
              UNION ALL SELECT 'unique rule', 'main', t.name,
                (SELECT group_concat(i.name, ', ') FROM pragma_index_info(l.name) i), '', NULL, NULL
              FROM t, pragma_index_list(t.name) l WHERE l.origin = 'u'
              UNION ALL SELECT 'foreign key', 'main', t.name, group_concat(f.\x22from\x22, ', '),
                'to ' || f.\x22table\x22 || ', on delete ' || f.on_delete || ', on update ' || f.on_update,
                'main', f.\x22table\x22
              FROM t, pragma_foreign_key_list(t.name) f GROUP BY t.name, f.id
              UNION ALL SELECT type, 'main', tbl_name, name, sql, NULL, NULL FROM main.sqlite_schema
              WHERE type IN ('index', 'trigger') AND sql IS NOT NULL
              UNION ALL SELECT 'view', 'main', name, '', sql, NULL, NULL FROM main.sqlite_schema
              WHERE type = 'view'",
        ],
        // Separate queries, because their texts have different collations.
        Dialect::Mysql => &[
            "SELECT 'table', '', table_name, '', '', NULL, NULL FROM information_schema.tables
             WHERE table_schema = database() AND table_type = 'BASE TABLE'",
            "SELECT 'column', '', c.table_name, c.column_name,
               concat(c.column_type, if(c.is_nullable = 'NO', ', not null', ''),
                 if(c.column_default IS NULL, '', concat(', default ', c.column_default)),
                 if(c.extra = '', '', concat(', ', lower(c.extra))),
                 if(coalesce(c.generation_expression, '') = '', '', concat(', as ', c.generation_expression)),
                 if(c.collation_name IS NULL, '', concat(', ', c.collation_name))), NULL, NULL
             FROM information_schema.columns c JOIN information_schema.tables t
               ON t.table_schema = c.table_schema AND t.table_name = c.table_name
             WHERE c.table_schema = database() AND t.table_type = 'BASE TABLE'",
            "SELECT if(index_name = 'PRIMARY', 'primary key', 'index'), '', table_name, index_name,
               concat(if(max(non_unique) = 0, 'unique ', ''), '(',
                 group_concat(coalesce(column_name, 'an expression'),
                   if(sub_part IS NULL, '', concat('(', sub_part, ')')) ORDER BY seq_in_index), ')'),
               NULL, NULL
             FROM information_schema.statistics WHERE table_schema = database()
             GROUP BY table_name, index_name",
            "SELECT 'foreign key', '', r.table_name, r.constraint_name,
               concat('(', group_concat(k.column_name ORDER BY k.ordinal_position), ') to ',
                 r.referenced_table_name, '(',
                 group_concat(k.referenced_column_name ORDER BY k.ordinal_position),
                 '), on delete ', r.delete_rule, ', on update ', r.update_rule),
               '', r.referenced_table_name
             FROM information_schema.referential_constraints r
             JOIN information_schema.key_column_usage k
               ON k.constraint_schema = r.constraint_schema AND k.constraint_name = r.constraint_name
               AND k.table_name = r.table_name
             WHERE r.constraint_schema = database()
             GROUP BY r.table_name, r.constraint_name, r.referenced_table_name, r.delete_rule, r.update_rule",
            "SELECT 'check rule', '', table_name, constraint_name, '', NULL, NULL
             FROM information_schema.table_constraints
             WHERE table_schema = database() AND constraint_type = 'CHECK'",
            "SELECT 'trigger', '', event_object_table, trigger_name, '', NULL, NULL
             FROM information_schema.triggers WHERE event_object_schema = database()",
            "SELECT 'view', '', table_name, '', '', NULL, NULL FROM information_schema.tables
             WHERE table_schema = database() AND table_type = 'VIEW'",
        ],
        Dialect::Mssql => &[
            "SELECT 'table', SCHEMA_NAME(schema_id), name, '', '', NULL, NULL FROM sys.tables
             WHERE is_ms_shipped = 0",
            "SELECT 'column', SCHEMA_NAME(t.schema_id), t.name, c.name,
               CONCAT(TYPE_NAME(c.user_type_id),
                 CASE WHEN TYPE_NAME(c.user_type_id) IN ('nvarchar', 'nchar')
                        THEN CONCAT('(', IIF(c.max_length = -1, 'max', CAST(c.max_length / 2 AS varchar(9))), ')')
                      WHEN TYPE_NAME(c.user_type_id) IN ('varchar', 'char', 'varbinary', 'binary')
                        THEN CONCAT('(', IIF(c.max_length = -1, 'max', CAST(c.max_length AS varchar(9))), ')')
                      WHEN TYPE_NAME(c.user_type_id) IN ('decimal', 'numeric')
                        THEN CONCAT('(', c.precision, ',', c.scale, ')')
                      WHEN TYPE_NAME(c.user_type_id) IN ('datetime2', 'datetimeoffset', 'time')
                        THEN CONCAT('(', c.scale, ')') ELSE '' END,
                 IIF(c.is_nullable = 0, ', not null', ''), IIF(c.is_identity = 1, ', identity', ''),
                 IIF(g.definition IS NULL, '', CONCAT(', as ', g.definition))), NULL, NULL
             FROM sys.tables t JOIN sys.columns c ON c.object_id = t.object_id
             LEFT JOIN sys.computed_columns g ON g.object_id = c.object_id AND g.column_id = c.column_id
             WHERE t.is_ms_shipped = 0",
            "SELECT 'default', SCHEMA_NAME(t.schema_id), t.name, d.name,
               CONCAT(COL_NAME(d.parent_object_id, d.parent_column_id), ' ', d.definition), NULL, NULL
             FROM sys.default_constraints d JOIN sys.tables t ON t.object_id = d.parent_object_id",
            "SELECT 'check rule', SCHEMA_NAME(t.schema_id), t.name, c.name, c.definition, NULL, NULL
             FROM sys.check_constraints c JOIN sys.tables t ON t.object_id = c.parent_object_id",
            "SELECT CASE WHEN i.is_primary_key = 1 THEN 'primary key'
                 WHEN i.is_unique_constraint = 1 THEN 'unique rule' ELSE 'index' END,
               SCHEMA_NAME(t.schema_id), t.name, i.name,
               CONCAT(IIF(i.is_unique = 1, 'unique ', ''), LOWER(i.type_desc) COLLATE DATABASE_DEFAULT, ' (',
                 (SELECT STRING_AGG(CONCAT(COL_NAME(x.object_id, x.column_id),
                      IIF(x.is_descending_key = 1, ' desc', ''), IIF(x.is_included_column = 1, ' included', '')), ', ')
                    WITHIN GROUP (ORDER BY x.index_column_id)
                  FROM sys.index_columns x WHERE x.object_id = i.object_id AND x.index_id = i.index_id),
                 ')', IIF(i.has_filter = 1, CONCAT(' where ', i.filter_definition), '')), NULL, NULL
             FROM sys.indexes i JOIN sys.tables t ON t.object_id = i.object_id
             WHERE i.name IS NOT NULL AND t.is_ms_shipped = 0",
            "SELECT 'foreign key', SCHEMA_NAME(t.schema_id), t.name, f.name,
               CONCAT('(', (SELECT STRING_AGG(COL_NAME(k.parent_object_id, k.parent_column_id), ', ')
                    WITHIN GROUP (ORDER BY k.constraint_column_id)
                  FROM sys.foreign_key_columns k WHERE k.constraint_object_id = f.object_id),
                 ') to ', p.name, ', on delete ', LOWER(f.delete_referential_action_desc) COLLATE DATABASE_DEFAULT,
                 ', on update ', LOWER(f.update_referential_action_desc) COLLATE DATABASE_DEFAULT),
               SCHEMA_NAME(p.schema_id), p.name
             FROM sys.foreign_keys f JOIN sys.tables t ON t.object_id = f.parent_object_id
             JOIN sys.tables p ON p.object_id = f.referenced_object_id",
            "SELECT 'trigger', SCHEMA_NAME(t.schema_id), t.name, g.name, '', NULL, NULL
             FROM sys.triggers g JOIN sys.tables t ON t.object_id = g.parent_id",
            "SELECT 'view', SCHEMA_NAME(schema_id), name, '', OBJECT_DEFINITION(object_id), NULL, NULL
             FROM sys.views WHERE is_ms_shipped = 0",
            "SELECT 'schema', '', name, '', '', NULL, NULL FROM sys.schemas WHERE schema_id < 16384",
        ],
    }
}

pub async fn structure<S: Session>(db: &mut S) -> Result<Structure> {
    let dialect = db.dialect();
    let mut found = BTreeMap::new();
    for sql in structure_queries(dialect) {
        // A raw string cannot hold a quote, so they are written as \x22.
        for row in db.rows(&sql.replace(r"\x22", "\"")).await? {
            let at = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
            let path = |schema: String, name: String| match schema.as_str() {
                "" => vec![name],
                _ => vec![schema, name],
            };
            let kind = at(0);
            let own = path(at(1), at(2));
            let shown = shown_name(&own, dialect);
            let sql: Vec<_> = own.iter().map(|p| quote(dialect, p)).collect();
            let alone = ALONE.contains(&kind.as_str());
            let (table, name) = match kind.as_str() {
                _ if alone => (String::new(), shown),
                "table" => (String::new(), shown),
                _ if dialect == Dialect::Mssql && kind != "index" && is_automatic(&at(3)) => {
                    (shown, format!("{UNNAMED}{}", at(4)))
                }
                _ => (shown, at(3)),
            };
            let home = if table.is_empty() { &name } else { &table };
            let ours =
                kind == "schema" && ["drizzle", "supabase_migrations"].contains(&name.as_str());
            if is_record_table(home) || ours {
                continue;
            }
            let parent = match at(6).as_str() {
                "" => String::new(),
                name => shown_name(&path(at(5), name.to_owned()), dialect),
            };
            let object = Object {
                parent,
                sql: sql.join("."),
                old_table: table.clone(),
                old_name: name.clone(),
                definition: at(4),
                renamed: at(4),
                kind: kind.clone(),
                table: table.clone(),
                name: name.clone(),
            };
            found.insert((kind, table, name), object);
        }
    }
    Ok(Structure(found))
}

impl Structure {
    /// The same text for the same structure.
    fn print(&self) -> String {
        let mut hasher = DefaultHasher::new();
        for (id, object) in &self.0 {
            (id, &object.definition, &object.parent).hash(&mut hasher);
        }
        format!("{:016x}", hasher.finish())
    }

    fn table(&self, name: &str, dialect: Dialect) -> Option<&Object> {
        self.0.values().find(|o| {
            o.kind == "table"
                && match dialect {
                    Dialect::Postgres => o.name == name,
                    _ => o.name.eq_ignore_ascii_case(name),
                }
        })
    }

    fn of_table<'a>(&'a self, table: &'a str) -> impl Iterator<Item = &'a Object> {
        self.0.values().filter(move |o| o.table == table)
    }

    fn has_table(&self, name: &str) -> bool {
        self.0
            .contains_key(&("table".into(), String::new(), name.into()))
    }

    /// The table and every table that points to it, directly or not.
    fn with_linked(&self, table: &str) -> BTreeSet<String> {
        let mut found = BTreeSet::from([table.to_owned()]);
        let mut open = vec![table.to_owned()];
        while let Some(parent) = open.pop() {
            for link in self.0.values() {
                let points =
                    link.kind == "foreign key" && link.parent.eq_ignore_ascii_case(&parent);
                if points && found.insert(link.table.clone()) {
                    open.push(link.table.clone());
                }
            }
        }
        found
    }

    /// The old structure under its new names, so that a renamed table is not
    /// mistaken for a removed one.
    fn renamed(&self, renames: &[Rename], dialect: Dialect) -> (Self, Vec<StructureChange>) {
        let mut objects: Vec<Object> = self.0.values().cloned().collect();
        let same = |a: &str, b: &str| match dialect {
            Dialect::Postgres => a == b,
            _ => a.eq_ignore_ascii_case(b),
        };
        for rename in renames {
            match rename {
                Rename::Table { from, to } => {
                    if !objects
                        .iter()
                        .any(|o| o.kind == "table" && same(&o.name, from))
                    {
                        continue; // made by the script itself
                    }
                    for o in &mut objects {
                        if o.kind == "table" && same(&o.name, from) {
                            o.name.clone_from(to);
                        }
                        if same(&o.table, from) {
                            o.table.clone_from(to);
                            o.renamed = o.renamed.replace(from.as_str(), to);
                        }
                        if !o.parent.is_empty() && same(&o.parent, from) {
                            o.parent.clone_from(to);
                            o.renamed = o.renamed.replace(from.as_str(), to);
                        }
                    }
                }
                Rename::Column { table, from, to } => {
                    for o in &mut objects {
                        let near = same(&o.table, table) || same(&o.parent, table);
                        if o.kind == "column" && same(&o.table, table) && same(&o.name, from) {
                            o.name.clone_from(to);
                        } else if near && o.kind != "column" {
                            o.renamed = o.renamed.replace(from.as_str(), to);
                            if dialect == Dialect::Sqlite && same(&o.table, table) {
                                o.name = o.name.replace(from.as_str(), to); // named by columns
                            }
                        }
                    }
                }
            }
        }
        let changes = objects
            .iter()
            .filter(|o| ["table", "column"].contains(&o.kind.as_str()) && o.name != o.old_name)
            .map(|o| StructureChange {
                action: Action::Renamed,
                kind: o.kind.clone(),
                table: o.table.clone(),
                name: o.name.clone(),
                before: o.old_name.clone(),
                after: o.name.clone(),
                parts: Vec::new(),
            })
            .collect();
        let objects = objects
            .into_iter()
            .map(|o| ((o.kind.clone(), o.table.clone(), o.name.clone()), o))
            .collect();
        (Self(objects), changes)
    }
}

/// `before` must already carry the new names.
fn differences(before: &Structure, after: &Structure) -> Vec<StructureChange> {
    let mut changes = Vec::new();
    let one = |action, o: &Object, all: &Structure| StructureChange {
        action,
        kind: o.kind.clone(),
        table: o.table.clone(),
        name: o.name.clone(),
        before: String::new(),
        after: String::new(),
        parts: match o.kind.as_str() {
            "table" => all
                .of_table(&o.name)
                .map(|p| match p.kind.as_str() {
                    "column" => format!("{} {}", p.name, p.definition),
                    kind => format!("{kind} {} {}", p.name, p.definition)
                        .trim_end()
                        .to_owned(),
                })
                .collect(),
            _ => Vec::new(),
        },
    };
    for (id, old) in &before.0 {
        match after.0.get(id) {
            None if old.table.is_empty() || after.has_table(&old.table) => {
                changes.push(StructureChange {
                    before: old.definition.clone(),
                    ..one(Action::Removed, old, before)
                });
            }
            Some(new) if ![&old.definition, &old.renamed].contains(&&new.definition) => {
                changes.push(StructureChange {
                    before: old.definition.clone(),
                    after: new.definition.clone(),
                    ..one(Action::Changed, old, before)
                });
            }
            _ => {}
        }
    }
    for (id, new) in &after.0 {
        let known = before.0.contains_key(id);
        if !known && (new.table.is_empty() || before.has_table(&new.table)) {
            changes.push(StructureChange {
                after: new.definition.clone(),
                ..one(Action::Added, new, after)
            });
        }
    }
    changes
}

fn renames(migration: &Migration) -> Vec<Rename> {
    let all = migration.steps.iter().flat_map(|s| &s.renames);
    all.cloned().collect()
}

struct Counts {
    rows: u64,
    /// Values that are not NULL, by column.
    values: HashMap<String, u64>,
}

fn number(value: Option<&Option<String>>) -> Result<u64> {
    value
        .and_then(|v| v.as_ref())
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| Error::Database("The server did not return a number.".into()))
}

async fn count<S: Session>(db: &mut S, all: &Structure, table: &Object) -> Result<Counts> {
    let dialect = db.dialect();
    let columns: Vec<&Object> = all
        .of_table(&table.name)
        .filter(|o| o.kind == "column")
        .collect();
    let mut list = vec!["count(*)".to_owned()];
    list.extend(columns.iter().map(|c| {
        format!(
            "count(CASE WHEN {} IS NULL THEN NULL ELSE 1 END)",
            quote(dialect, &c.name)
        )
    }));
    let rows = db
        .rows(&format!("SELECT {} FROM {}", list.join(", "), table.sql))
        .await?;
    let row = rows.first().map(Vec::as_slice).unwrap_or_default();
    let mut values = HashMap::new();
    for (i, column) in columns.iter().enumerate() {
        values.insert(column.name.clone(), number(row.get(i + 1))?);
    }
    Ok(Counts {
        rows: number(row.first())?,
        values,
    })
}

/// Tables whose values could be lost, by their name before the migration.
fn at_risk(
    migration: &Migration,
    before: &Structure,
    renamed: &Structure,
    dialect: Dialect,
) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for step in migration.steps.iter().filter(|s| s.risky) {
        for table in &step.tables {
            let known = before
                .table(table, dialect)
                .or(renamed.table(table, dialect));
            let Some(known) = known else {
                continue; // made by the script itself
            };
            let old = known.old_name.clone();
            match step.kind {
                StepKind::Rows => found.extend(before.with_linked(&old)),
                _ => {
                    found.insert(old);
                }
            }
        }
    }
    found
}

fn no_triggers(migration: &Migration, before: &Structure, dialect: Dialect) -> Result<()> {
    for step in migration.steps.iter().filter(|s| s.kind == StepKind::Rows) {
        for name in &step.tables {
            let Some(table) = before.table(name, dialect) else {
                continue;
            };
            for near in before.with_linked(&table.name) {
                if let Some(trigger) = before.of_table(&near).find(|o| o.kind == "trigger") {
                    return blocked(format!(
                        "The table {near} has a trigger, {}, which could do hidden work.",
                        trigger.name
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Checks that save the user from waiting for a copy.
pub async fn prepare<S: Session>(db: &mut S, migration: &Migration) -> Result<Structure> {
    let real = structure(db).await?;
    no_triggers(migration, &real, db.dialect())?;
    Ok(real)
}

fn at_step(n: usize, sql: &str, e: Error) -> Error {
    let start: String = sql.split_whitespace().collect::<Vec<_>>().join(" ");
    let start: String = start.chars().take(70).collect();
    match e {
        Error::Database(why) => Error::Database(format!("step {n} ({start}): {why}")),
        other => other,
    }
}

/// What a copy leaves out, because it could do hidden work there.
const LEFT_OUT: &[&str] = &["trigger", "policy", "row security", "view"];

fn compare(
    migration: &Migration,
    before: &Structure,
    after: &Structure,
    dialect: Dialect,
) -> (Structure, Vec<StructureChange>) {
    let (renamed, mut changes) = before.renamed(&renames(migration), dialect);
    changes.retain(|c| match c.table.as_str() {
        "" => after.has_table(&c.name),
        table => after
            .0
            .contains_key(&("column".into(), table.into(), c.name.clone())),
    });
    changes.extend(differences(&renamed, after));
    // The most important parts first, in the summary and on the screen.
    changes.sort_by_key(|c| match c.kind.as_str() {
        "table" => 0,
        "column" => 1,
        "view" | "type" | "schema" | "sequence" | "extension" => 3,
        _ => 2,
    });
    (renamed, changes)
}

/// The SQL that a step runs, and the rest of what it needs.
async fn run_step<S: Session>(db: &mut S, n: usize, migration: &Migration) -> Result<Option<u64>> {
    let step = &migration.steps[n];
    match &step.kind {
        StepKind::Structure => {
            db.run(&step.sql)
                .await
                .map_err(|e| at_step(n + 1, &step.sql, e))?;
            Ok(None)
        }
        StepKind::Rows => {
            let rows = db.run(&step.sql).await;
            rows.map(Some).map_err(|e| at_step(n + 1, &step.sql, e))
        }
        StepKind::Record(tool, file) => {
            record(db, *tool, file).await?;
            Ok(None)
        }
    }
}

/// Runs every step inside the caller's transaction and measures the effect.
///
/// `real` is the structure of the real database when `db` is a copy of it.
pub async fn measure<S: Session>(
    db: &mut S,
    migration: &Migration,
    real: Option<&Structure>,
) -> Result<Migrated> {
    let dialect = db.dialect();
    let mut before = structure(db).await?;
    let mut missing: Vec<Object> = Vec::new();
    if let Some(real) = real {
        for (id, object) in &real.0 {
            if LEFT_OUT.contains(&object.kind.as_str()) && !before.0.contains_key(id) {
                missing.push(object.clone());
                before.0.insert(id.clone(), object.clone());
            }
        }
    }
    no_triggers(migration, &before, dialect)?;
    let (renamed, _) = before.renamed(&renames(migration), dialect);
    let risk = at_risk(migration, &before, &renamed, dialect);
    let mut old_counts = HashMap::new();
    for name in &risk {
        if let Some(table) = before.table(name, dialect) {
            old_counts.insert(name.clone(), count(db, &before, table).await?);
        }
    }

    let mut steps = Vec::new();
    for (n, step) in migration.steps.iter().enumerate() {
        let rows = run_step(db, n, migration).await?;
        if !step.sql.is_empty() {
            steps.push(StepEffect {
                sql: step.sql.clone(),
                rows,
            });
        }
    }

    let mut after = structure(db).await?;
    for object in missing {
        // Renaming keeps them, and dropping their table takes them along.
        let known = renamed.0.values().find(|o| {
            (&o.kind, &o.old_table, &o.old_name) == (&object.kind, &object.table, &object.name)
        });
        if let Some(o) = known
            && (o.table.is_empty() || after.has_table(&o.table))
        {
            let id = (o.kind.clone(), o.table.clone(), o.name.clone());
            after.0.entry(id).or_insert_with(|| o.clone());
        }
    }
    let (renamed, changes) = compare(migration, &before, &after, dialect);

    let mut lost = Vec::new();
    for (old_name, old) in &old_counts {
        let Some(table) = renamed
            .0
            .values()
            .find(|o| o.kind == "table" && o.old_name == *old_name)
        else {
            continue;
        };
        let mut lose = |kind, column: &str, count| {
            if count > 0 {
                lost.push(Loss {
                    kind,
                    table: old_name.clone(),
                    column: column.to_owned(),
                    count,
                });
            }
        };
        let Some(now) = after.table(&table.name, dialect) else {
            lose(LossKind::Rows, "", old.rows);
            continue;
        };
        let new = count(db, &after, now).await?;
        let rows_gone = old.rows.saturating_sub(new.rows);
        lose(LossKind::Rows, "", rows_gone);
        for column in renamed.of_table(&table.name).filter(|o| o.kind == "column") {
            let had = old
                .values
                .get(&column.old_name)
                .copied()
                .unwrap_or_default();
            let id = (
                "column".to_owned(),
                column.table.clone(),
                column.name.clone(),
            );
            let Some(now) = after.0.get(&id) else {
                lose(LossKind::Values, &column.old_name, had);
                continue;
            };
            let has = new.values.get(&column.name).copied().unwrap_or_default();
            lose(
                LossKind::Values,
                &column.old_name,
                had.saturating_sub(has).saturating_sub(rows_gone),
            );
            let kind = |o: &Object| o.definition.split(", ").next().map(str::to_owned);
            if kind(column) != kind(now) {
                lose(LossKind::Converted, &column.old_name, has.min(had));
            }
        }
    }
    lost.sort_by_key(|l| (l.kind as u8, l.table.clone(), l.column.clone()));

    let mut done = Migrated {
        files: migration.files.clone(),
        steps,
        changes,
        lost,
        step_by_step: dialect == Dialect::Mysql,
        ..Migrated::default()
    };
    match reverse(migration, &done, &after, dialect) {
        Ok(sql) => {
            for change in done.changes.iter().filter(|c| c.action == Action::Added) {
                done.guards.extend(guard(db, change, &after).await?);
            }
            done.reverse = Some(sql);
        }
        Err(why) => done.no_undo = why,
    }
    Ok(done)
}

/// SQL that takes the additions away again, or why that is not possible.
fn reverse(
    migration: &Migration,
    done: &Migrated,
    after: &Structure,
    dialect: Dialect,
) -> std::result::Result<Vec<String>, String> {
    if done.is_lossy() || done.changes.iter().any(|c| c.action == Action::Removed) {
        return Err("This removed something, so DBGuard cannot undo it. Use a backup.".into());
    }
    if migration.changes_rows() {
        return Err("This also changed rows, so DBGuard cannot undo it. Use a backup.".into());
    }
    if done.changes.iter().any(|c| c.action == Action::Changed) {
        return Err(
            "This changed existing parts, so DBGuard cannot undo it. Send the opposite change."
                .into(),
        );
    }
    let id = |c: &StructureChange| (c.kind.clone(), c.table.clone(), c.name.clone());
    let added: Vec<&Object> = done
        .changes
        .iter()
        .filter(|c| c.action == Action::Added)
        .filter_map(|c| after.0.get(&id(c)))
        .collect();
    let new_tables: Vec<&Object> = added
        .iter()
        .copied()
        .filter(|o| o.kind == "table")
        .collect();
    let q = |name: &str| quote(dialect, name);
    let mut sql = Vec::new();
    // Links first, because new tables can point to each other.
    let links = new_tables
        .iter()
        .flat_map(|t| after.of_table(&t.name))
        .filter(|o| o.kind == "foreign key" && dialect != Dialect::Sqlite);
    let own = |kind: &'static str| added.iter().copied().filter(move |o| o.kind == kind);
    for o in links.chain(own("foreign key")) {
        if dialect == Dialect::Sqlite {
            continue; // goes together with its column
        }
        if dialect == Dialect::Mssql && o.name.starts_with(UNNAMED) {
            // All links of a new table are new.
            let drop = match new_tables.iter().any(|t| t.name == o.table) {
                true => drop_all(&o.sql.replace('\'', "''"), "sys.foreign_keys WHERE"),
                false => drop_unnamed(o)?,
            };
            if !sql.contains(&drop) {
                sql.push(drop);
            }
            continue;
        }
        let word = match dialect {
            Dialect::Mysql => "FOREIGN KEY",
            _ => "CONSTRAINT",
        };
        sql.push(format!("ALTER TABLE {} DROP {word} {}", o.sql, q(&o.name)));
    }
    for o in own("view") {
        sql.push(format!("DROP VIEW {}", o.sql));
    }
    for o in own("policy") {
        sql.push(format!("DROP POLICY {} ON {}", q(&o.name), o.sql));
    }
    for o in own("row security") {
        sql.push(format!("ALTER TABLE {} DISABLE ROW LEVEL SECURITY", o.sql));
    }
    for o in own("index") {
        sql.push(match dialect {
            Dialect::Mysql | Dialect::Mssql => format!("DROP INDEX {} ON {}", q(&o.name), o.sql),
            Dialect::Sqlite => format!("DROP INDEX {}", q(&o.name)),
            // An index lives in the schema of its table.
            Dialect::Postgres => {
                let schema = o.sql.split("\".\"").next().unwrap_or_default();
                format!("DROP INDEX {schema}\".{}", q(&o.name))
            }
        });
    }
    for kind in [
        "default",
        "check rule",
        "unique rule",
        "exclusion rule",
        "primary key",
    ] {
        for o in own(kind) {
            sql.push(match (dialect, kind) {
                (Dialect::Mysql, "primary key") => {
                    format!("ALTER TABLE {} DROP PRIMARY KEY", o.sql)
                }
                (Dialect::Mssql, _) if o.name.starts_with(UNNAMED) => drop_unnamed(o)?,
                _ => format!("ALTER TABLE {} DROP CONSTRAINT {}", o.sql, q(&o.name)),
            });
        }
    }
    for o in own("column") {
        sql.push(format!("ALTER TABLE {} DROP COLUMN {}", o.sql, q(&o.name)));
    }
    for (kind, word) in [
        ("table", "TABLE"),
        ("sequence", "SEQUENCE"),
        ("type", "TYPE"),
        ("extension", "EXTENSION"),
        ("schema", "SCHEMA"),
    ] {
        for o in own(kind) {
            sql.push(format!("DROP {word} {}", o.sql));
        }
    }
    for rename in renames(migration).iter().rev() {
        let find = |name: &str| after.table(name, dialect);
        match rename {
            _ if dialect == Dialect::Mssql => {
                return Err("DBGuard cannot undo renaming in SQL Server.".into());
            }
            Rename::Table { from, to } => match find(to) {
                Some(table) => {
                    let name = from.rsplit('.').next().unwrap_or(from);
                    sql.push(format!("ALTER TABLE {} RENAME TO {}", table.sql, q(name)));
                }
                None => {
                    return Err(
                        "Several renames cannot be undone. Send the opposite change.".into(),
                    );
                }
            },
            Rename::Column { table, from, to } => match find(table) {
                Some(table) => sql.push(format!(
                    "ALTER TABLE {} RENAME COLUMN {} TO {}",
                    table.sql,
                    q(to),
                    q(from)
                )),
                None => {
                    return Err(
                        "Several renames cannot be undone. Send the opposite change.".into(),
                    );
                }
            },
        }
    }
    for step in &migration.steps {
        if let StepKind::Record(tool, file) = &step.kind {
            sql.push(forget(dialect, *tool, file));
        }
    }
    Ok(sql)
}

async fn guard<S: Session>(
    db: &mut S,
    change: &StructureChange,
    after: &Structure,
) -> Result<Option<Guard>> {
    let dialect = db.dialect();
    let Some(object) = after.0.get(&(
        change.kind.clone(),
        change.table.clone(),
        change.name.clone(),
    )) else {
        return Ok(None);
    };
    match change.kind.as_str() {
        "table" => Ok(Some(Guard::Empty {
            table: change.name.clone(),
            sql: format!("SELECT count(*) FROM {}", object.sql),
        })),
        "column" => {
            let name = quote(dialect, &change.name);
            let text = match dialect {
                Dialect::Postgres => format!("{name}::text"),
                Dialect::Mysql => format!("CAST({name} AS CHAR)"),
                Dialect::Mssql => format!("CAST({name} AS nvarchar(4000))"),
                Dialect::Sqlite => name,
            };
            let sql = format!(
                "SELECT count(DISTINCT {text}), min({text}) FROM {}",
                object.sql
            );
            let rows = db.rows(&sql).await?;
            let value = rows.first().and_then(|r| r.get(1)).cloned().flatten();
            Ok(Some(Guard::Same {
                table: change.table.clone(),
                column: change.name.clone(),
                sql,
                value,
            }))
        }
        _ => Ok(None),
    }
}

/// Tries the undo on a copy. If it does not lead back to the old structure, it
/// is not offered.
async fn try_reverse<S: Session>(db: &mut S, done: &mut Migrated, start: &Structure) {
    let Some(sql) = done.reverse.clone() else {
        return;
    };
    let worked = async {
        for statement in &sql {
            db.run(statement).await?;
        }
        let now = structure(db).await?;
        let mut before = start.clone();
        before
            .0
            .retain(|id, _| !LEFT_OUT.contains(&id.0.as_str()) || now.0.contains_key(id));
        Ok::<_, Error>(differences(&before, &now).is_empty())
    }
    .await;
    if !matches!(worked, Ok(true)) {
        done.reverse = None;
        done.guards.clear();
        done.no_undo =
            "Undoing this did not work on the copy, so DBGuard does not offer it.".into();
    }
}

/// Finishes a preview: it notes the real structure and tries the undo.
/// `start` is the copy before the change. A Supabase copy lacks parts of the real one.
pub async fn finish_preview<S: Session>(
    db: &mut S,
    mut done: Migrated,
    real: &Structure,
    start: &Structure,
) -> Migrated {
    done.base = real.print();
    try_reverse(db, &mut done, start).await;
    done
}

pub fn conflict() -> Error {
    Error::Conflict(
        "The database changed after the preview, so nothing was saved. Ask the agent to send the \
         change again."
            .into(),
    )
}

/// Runs the migration in the caller's transaction. An error means roll back.
pub async fn apply<S: Session>(
    db: &mut S,
    migration: &Migration,
    approved: &Migrated,
) -> Result<Migrated> {
    let mut done = measure(db, migration, None).await?;
    if !done.fits(approved) {
        return Err(conflict());
    }
    if approved.reverse.is_none() {
        // The copy showed that undo does not work.
        done.reverse = None;
        done.no_undo.clone_from(&approved.no_undo);
    }
    done.base.clone_from(&approved.base);
    Ok(done)
}

/// For databases that save each change of the structure right away. Everything
/// that can be checked is checked first. After that, a failed step cannot take
/// the earlier ones back, and the error says how far it came.
pub async fn apply_step_by_step<S: Session>(
    db: &mut S,
    migration: &Migration,
    approved: &Migrated,
    save_undo: impl FnOnce(&Migrated) -> Result<()>,
) -> Result<()> {
    let dialect = db.dialect();
    let before = structure(db).await?;
    if before.print() != approved.base {
        return Err(conflict());
    }
    no_triggers(migration, &before, dialect)?;
    for loss in &approved.lost {
        let Some(table) = before.table(&loss.table, dialect) else {
            return Err(conflict());
        };
        let now = count(db, &before, table).await?;
        let gone = |kind: &str, table: &str, name: &str| {
            approved.changes.iter().any(|c| {
                c.action == Action::Removed && c.kind == kind && c.table == table && c.name == name
            })
        };
        let values = now.values.get(&loss.column).copied().unwrap_or_default();
        // What data steps remove is checked when they run.
        let more = match loss.kind {
            LossKind::Rows => gone("table", "", &loss.table) && now.rows > loss.count,
            LossKind::Values => gone("column", &loss.table, &loss.column) && values > loss.count,
            LossKind::Converted => values > loss.count,
        };
        if more {
            return Err(conflict());
        }
    }
    save_undo(approved)?;

    let total = migration.steps.len();
    let mut expected = approved.steps.iter();
    let mut saved = 0;
    for (n, step) in migration.steps.iter().enumerate() {
        let expected = match step.sql.is_empty() {
            true => None,
            false => expected.next(),
        };
        let result = async {
            if step.kind != StepKind::Rows {
                return run_step(db, n, migration).await.map(|_| ());
            }
            db.rows("START TRANSACTION").await?;
            let rows = run_step(db, n, migration).await;
            let fits = matches!((&rows, expected), (Ok(rows), Some(e)) if *rows == e.rows);
            if fits {
                return db.rows("COMMIT").await.map(|_| ());
            }
            let _ = db.rows("ROLLBACK").await;
            rows.and_then(|_| Err(conflict()))
        }
        .await;
        match result {
            Ok(()) => saved += 1,
            Err(e @ Error::Unknown(_)) => return Err(e),
            Err(e) if saved == 0 => return Err(e),
            Err(e) => {
                return Err(Error::Partly(format!(
                    "Steps 1 to {saved} of {total} were saved, and the rest was not. This database \
                     cannot take them back. Step {} failed: {e}",
                    n + 1
                )));
            }
        }
    }
    let after = structure(db).await.map_err(|e| {
        Error::Unverified(format!(
            "Every step was saved, but the result could not be checked: {e}"
        ))
    })?;
    if compare(migration, &before, &after, dialect).1 != approved.changes {
        return Err(Error::Unverified(
            "Every step was saved, but the result differs from the preview. Look at the structure \
             under Databases."
                .into(),
        ));
    }
    Ok(())
}

fn refuse<T>(why: impl std::fmt::Display) -> Result<T> {
    Err(Error::Conflict(format!("Undo was refused. {why}")))
}

fn present(change: &StructureChange, now: &Structure) -> bool {
    now.0
        .get(&(
            change.kind.clone(),
            change.table.clone(),
            change.name.clone(),
        ))
        .is_some_and(|o| change.action == Action::Renamed || o.definition == change.after)
}

/// Takes the additions away again. The caller's transaction ends it.
pub async fn undo<S: Session>(db: &mut S, applied: &Migrated) -> Result<()> {
    let Some(reverse) = &applied.reverse else {
        return refuse(&applied.no_undo);
    };
    let before = structure(db).await?;
    if let Some(gone) = applied.changes.iter().find(|c| !present(c, &before)) {
        return refuse(format!(
            "The {} {} was changed since.",
            gone.kind, gone.name
        ));
    }
    for change in applied.changes.iter().filter(|c| c.kind == "table") {
        let now = differences(&Structure::default(), &before);
        let same = now
            .iter()
            .any(|c| c.kind == "table" && c.name == change.name && c.parts == change.parts);
        if change.action == Action::Added && !same {
            return refuse(format!("The table {} was changed since.", change.name));
        }
    }
    for guard in &applied.guards {
        match guard {
            Guard::Empty { table, sql } => {
                if number(db.rows(sql).await?.first().and_then(|r| r.first()))? > 0 {
                    return refuse(format!("The new table {table} has rows now."));
                }
            }
            Guard::Same {
                table,
                column,
                sql,
                value,
            } => {
                let rows = db.rows(sql).await?;
                let row = rows.first().map(Vec::as_slice).unwrap_or_default();
                let different = number(row.first())?;
                if different > 1 || row.get(1).cloned().flatten() != *value {
                    return refuse(format!("The new column {table}.{column} is in use now."));
                }
            }
        }
    }
    for (n, sql) in reverse.iter().enumerate() {
        if let Err(e) = db.run(sql).await {
            return match (applied.step_by_step && n > 0, e) {
                (_, e @ Error::Unknown(_)) => Err(e),
                (true, e) => Err(Error::Partly(format!(
                    "{n} of {} parts were taken away, and the rest was not: {e}",
                    reverse.len()
                ))),
                (false, e) => refuse(e),
            };
        }
    }
    if applied.step_by_step {
        return Ok(()); // saved already
    }
    // Nothing else may have gone along, such as an index someone added later.
    let after = structure(db).await?;
    let renames: Vec<Rename> = applied
        .changes
        .iter()
        .filter(|c| c.action == Action::Renamed)
        .map(|c| match c.kind.as_str() {
            "table" => Rename::Table {
                from: c.before.clone(),
                to: c.name.clone(),
            },
            _ => Rename::Column {
                table: c.table.clone(),
                from: c.before.clone(),
                to: c.name.clone(),
            },
        })
        .collect();
    let undone = differences(&after.renamed(&renames, db.dialect()).0, &before);
    let other = undone.iter().find(|c| !applied.changes.contains(c));
    match other {
        Some(c) => refuse(format!(
            "The {} {} would have gone as well.",
            c.kind, c.name
        )),
        None => Ok(()),
    }
}

/// After a lost connection: does the database have the new structure?
pub async fn real_state<S: Session>(db: &mut S, applied: &Migrated) -> Result<RealState> {
    let now = structure(db).await?;
    if applied.changes.is_empty() {
        return Ok(RealState::Neither);
    }
    let after = applied.changes.iter().all(|c| match c.action {
        Action::Removed => !now
            .0
            .contains_key(&(c.kind.clone(), c.table.clone(), c.name.clone())),
        _ => present(c, &now),
    });
    Ok(match (after, now.print() == applied.base) {
        (_, true) => RealState::Before,
        (true, _) => RealState::After,
        _ => RealState::Neither,
    })
}

// ---- The tools' own lists of finished migrations ----

fn list_table(dialect: Dialect, tool: Tool) -> &'static str {
    match (tool, dialect) {
        (Tool::Prisma, Dialect::Postgres) => "public._prisma_migrations",
        (Tool::Prisma, _) => "_prisma_migrations",
        (Tool::Drizzle, Dialect::Postgres) => "drizzle.__drizzle_migrations",
        (Tool::Drizzle, _) => "__drizzle_migrations",
        (Tool::Supabase, _) => "supabase_migrations.schema_migrations",
    }
}

async fn has_list<S: Session>(db: &mut S, tool: Tool) -> Result<bool> {
    let dialect = db.dialect();
    let name = literal(dialect, list_table(dialect, tool));
    let sql = match dialect {
        Dialect::Postgres => format!("SELECT count(to_regclass({name}))"),
        Dialect::Sqlite => format!("SELECT count(*) FROM main.sqlite_schema WHERE name = {name}"),
        Dialect::Mysql => format!(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema = database() AND table_name = {name}"
        ),
        Dialect::Mssql => format!("SELECT count(OBJECT_ID({name}))"),
    };
    if number(db.rows(&sql).await?.first().and_then(|r| r.first()))? > 0 {
        return Ok(true);
    }
    if (dialect, tool) == (Dialect::Postgres, Tool::Prisma) {
        let sql =
            "SELECT n.nspname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                   WHERE c.relname = '_prisma_migrations'";
        if let Some(schema) = db.rows(sql).await?.first().and_then(|r| r[0].clone()) {
            return blocked(format!(
                "Prisma uses the schema {schema} here. DBGuard can run migrations only in public."
            ));
        }
    }
    Ok(false)
}

/// Prisma accepts both kinds of line ends, so they are no edit.
fn has_checksum(file: &File, sum: &str) -> bool {
    let unix = file.sql.replace("\r\n", "\n");
    file.checksum == sum
        || sha256(unix.as_bytes()) == sum
        || sha256(unix.replace('\n', "\r\n").as_bytes()) == sum
}

fn names<'a>(files: impl Iterator<Item = &'a File>) -> Vec<String> {
    files.map(|f| f.name.clone()).collect()
}

/// The tools let these things pass or stop with an error, so the user decides.
fn warnings(edited: &[String], missing: &[String], late: &[String], then: &str) -> Vec<String> {
    let list = |names: &[String]| {
        let more = names.len().saturating_sub(3);
        let first = names[..names.len() - more].join(", ");
        match more {
            0 => first,
            _ => format!("{first} and {more} more"),
        }
    };
    let mut found = Vec::new();
    if !edited.is_empty() {
        found.push(format!(
            "Edited after it was run here: {}. The database does not have those edits.",
            list(edited)
        ));
    }
    if !missing.is_empty() {
        found.push(format!(
            "The database has migrations that this folder does not have: {}. The folder may be \
             out of date or on another branch.",
            list(missing)
        ));
    }
    if !late.is_empty() {
        let text = format!(
            "Older than the newest migration in the database: {}. {then}",
            list(late)
        );
        found.push(text.trim_end().to_owned());
    }
    found
}

/// Leaves only the files that this database does not have yet.
pub async fn pending<S: Session>(db: &mut S, mut bundle: Bundle) -> Result<Bundle> {
    let tool = bundle.tool;
    if tool == Tool::Supabase && db.dialect() != Dialect::Postgres {
        return blocked("Supabase migrations need PostgreSQL.");
    }
    if !has_list(db, tool).await? {
        return Ok(bundle);
    }
    let table = list_table(db.dialect(), tool);
    match tool {
        Tool::Prisma => {
            let sql = format!(
                "SELECT migration_name, CASE WHEN rolled_back_at IS NOT NULL THEN 'back'
                   WHEN finished_at IS NULL THEN 'failed' ELSE 'done' END, checksum FROM {table}"
            );
            let rows = db.rows(&sql).await?;
            let state = |r: &Vec<Option<String>>| r[1].clone().unwrap_or_default();
            if let Some(failed) = rows.iter().find(|r| state(r) == "failed") {
                return blocked(format!(
                    "The migration {} failed here before. Repair it with prisma migrate resolve first.",
                    failed[0].clone().unwrap_or_default()
                ));
            }
            let done: Vec<_> = rows.iter().filter(|r| state(r) == "done").collect();
            let record = |f: &File| done.iter().find(|r| r[0].as_deref() == Some(&f.name));
            let is_edited = |f: &&File| {
                record(f).is_some_and(|r| r[2].as_deref().is_some_and(|sum| !has_checksum(f, sum)))
            };
            let edited = names(bundle.migrations.iter().filter(is_edited));
            let missing: Vec<_> = done
                .iter()
                .filter_map(|r| r[0].clone())
                .filter(|name| !bundle.migrations.iter().any(|f| f.name == *name))
                .collect();
            let newest = done.iter().filter_map(|r| r[0].clone()).max();
            bundle.migrations.retain(|f| record(f).is_none());
            let late = |f: &&File| newest.as_ref().is_some_and(|n| f.name < *n);
            let late = names(bundle.migrations.iter().filter(late));
            bundle.warnings = warnings(&edited, &missing, &late, "");
        }
        Tool::Drizzle => {
            // Drizzle itself also looks only at the newest time.
            let rows = db
                .rows(&format!("SELECT created_at, hash FROM {table}"))
                .await?;
            let time = |r: &Vec<Option<String>>| r[0].as_ref()?.parse::<f64>().ok();
            let last = rows.iter().filter_map(time).fold(f64::MIN, f64::max);
            let record = |f: &File| rows.iter().find(|r| time(r) == Some(f.when as f64));
            let is_edited = |f: &&File| {
                record(f).is_some_and(|r| r[1].as_deref().is_some_and(|sum| !has_checksum(f, sum)))
            };
            let edited = names(bundle.migrations.iter().filter(is_edited));
            let missing: Vec<_> = rows
                .iter()
                .filter_map(time)
                .filter(|t| !bundle.migrations.iter().any(|f| f.when as f64 == *t))
                .map(|t| format!("the one with the time {t}"))
                .collect();
            let is_late = |f: &&File| f.when as f64 <= last && record(f).is_none();
            let late = names(bundle.migrations.iter().filter(is_late));
            bundle.migrations.retain(|f| f.when as f64 > last);
            bundle.warnings = warnings(
                &edited,
                &missing,
                &late,
                "Drizzle never runs such a file, so it is not part of this change. Generate it again.",
            );
        }
        Tool::Supabase => {
            let rows = db.rows(&format!("SELECT version FROM {table}")).await?;
            let known = |f: &File| {
                let version = supabase_parts(f).0;
                rows.iter().any(|r| r[0].as_deref() == Some(version))
            };
            let missing: Vec<_> = rows
                .iter()
                .filter_map(|r| r[0].clone())
                .filter(|v| !bundle.migrations.iter().any(|f| supabase_parts(f).0 == v))
                .collect();
            let newest = rows.iter().filter_map(|r| r[0].clone()).max();
            bundle.migrations.retain(|f| !known(f));
            let late = |f: &&File| newest.as_deref().is_some_and(|n| supabase_parts(f).0 < n);
            let late = names(bundle.migrations.iter().filter(late));
            bundle.warnings = warnings(&[], &missing, &late, "");
        }
    }
    Ok(bundle)
}

/// The same tables that the tools make themselves.
fn create_list(dialect: Dialect, tool: Tool) -> Vec<String> {
    let table = list_table(dialect, tool);
    let prisma = |id, short, time, name, long, now, number| {
        vec![format!(
            "CREATE TABLE {table} (id {id} PRIMARY KEY NOT NULL, checksum {short} NOT NULL,
               finished_at {time}, migration_name {name} NOT NULL, logs {long}, rolled_back_at {time},
               started_at {time} NOT NULL DEFAULT {now}, applied_steps_count {number} NOT NULL DEFAULT 0)"
        )]
    };
    match (tool, dialect) {
        (Tool::Prisma, Dialect::Postgres) => prisma(
            "VARCHAR(36)",
            "VARCHAR(64)",
            "TIMESTAMPTZ",
            "VARCHAR(255)",
            "TEXT",
            "now()",
            "INTEGER",
        ),
        (Tool::Prisma, Dialect::Mysql) => prisma(
            "VARCHAR(36)",
            "VARCHAR(64)",
            "DATETIME(3)",
            "VARCHAR(255)",
            "TEXT",
            "CURRENT_TIMESTAMP(3)",
            "INTEGER UNSIGNED",
        ),
        (Tool::Prisma, Dialect::Sqlite) => prisma(
            "TEXT",
            "TEXT",
            "DATETIME",
            "TEXT",
            "TEXT",
            "current_timestamp",
            "INTEGER UNSIGNED",
        ),
        (Tool::Prisma, Dialect::Mssql) => prisma(
            "VARCHAR(36)",
            "VARCHAR(64)",
            "DATETIMEOFFSET",
            "NVARCHAR(250)",
            "NVARCHAR(MAX)",
            "CURRENT_TIMESTAMP",
            "INT",
        ),
        (Tool::Drizzle, Dialect::Postgres) => vec![
            "CREATE SCHEMA IF NOT EXISTS drizzle".into(),
            format!(
                "CREATE TABLE {table} (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at bigint)"
            ),
        ],
        (Tool::Drizzle, Dialect::Mysql) => vec![format!(
            "CREATE TABLE {table} (id serial primary key, hash text not null, created_at bigint)"
        )],
        (Tool::Drizzle, Dialect::Mssql) => vec![format!(
            "CREATE TABLE {table} (id bigint identity PRIMARY KEY, hash nvarchar(max) NOT NULL, created_at bigint)"
        )],
        (Tool::Drizzle, Dialect::Sqlite) => vec![format!(
            "CREATE TABLE {table} (id SERIAL PRIMARY KEY, hash text NOT NULL, created_at numeric)"
        )],
        (Tool::Supabase, _) => vec![
            "CREATE SCHEMA IF NOT EXISTS supabase_migrations".into(),
            format!(
                "CREATE TABLE {table} (version text NOT NULL PRIMARY KEY, statements text[], name text)"
            ),
        ],
    }
}

/// Adds one file to the list, as the tool itself would.
async fn record<S: Session>(db: &mut S, tool: Tool, file: &File) -> Result<()> {
    let dialect = db.dialect();
    let table = list_table(dialect, tool);
    if !has_list(db, tool).await? {
        for sql in create_list(dialect, tool) {
            db.run(&sql).await?;
        }
    }
    let one = Bundle {
        tool,
        migrations: vec![file.clone()],
        warnings: Vec::new(),
    };
    if pending(db, one).await?.migrations.is_empty() {
        return Err(Error::Conflict(format!(
            "The migration {} was already run, so nothing was saved.",
            file.name
        )));
    }
    let text = |t: &str| literal(dialect, t);
    let sql = match tool {
        Tool::Prisma => {
            let now = match dialect {
                Dialect::Postgres => "now()",
                Dialect::Mysql => "UTC_TIMESTAMP(3)",
                Dialect::Mssql => "SYSDATETIMEOFFSET()",
                // Prisma keeps times in SQLite as milliseconds.
                Dialect::Sqlite => "CAST(strftime('%s', 'now') AS INTEGER) * 1000",
            };
            format!(
                "INSERT INTO {table} (id, checksum, finished_at, migration_name, started_at, applied_steps_count)
                 VALUES ({}, {}, {now}, {}, {now}, 1)",
                text(&uuid::Uuid::new_v4().to_string()),
                text(&file.checksum),
                text(&file.name)
            )
        }
        Tool::Drizzle => format!(
            "INSERT INTO {table} (hash, created_at) VALUES ({}, {})",
            text(&file.checksum),
            file.when
        ),
        Tool::Supabase => {
            let (version, name) = supabase_parts(file);
            format!(
                "INSERT INTO {table} (version, statements, name) VALUES ({}, ARRAY[{}], {})",
                text(version),
                text(&file.sql),
                text(name)
            )
        }
    };
    db.run(&sql).await.map(|_| ())
}

fn forget(dialect: Dialect, tool: Tool, file: &File) -> String {
    let table = list_table(dialect, tool);
    let text = |t: &str| literal(dialect, t);
    match tool {
        Tool::Prisma => format!(
            "DELETE FROM {table} WHERE migration_name = {} AND checksum = {}",
            text(&file.name),
            text(&file.checksum)
        ),
        Tool::Drizzle => format!("DELETE FROM {table} WHERE created_at = {}", file.when),
        Tool::Supabase => format!(
            "DELETE FROM {table} WHERE version = {}",
            text(supabase_parts(file).0)
        ),
    }
}
