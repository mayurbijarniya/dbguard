//! What the screens get to see of a change.

use dbguard_core::{
    effect::Migrated,
    engine::Engine,
    model::{Change, ChangeSet, Connection, RowChange, TableChange, Value},
    rules::Environment,
};
use serde::{Deserialize, Serialize};

/// What the first page holds. The others are asked for one by one.
const ROWS_SHOWN: usize = 200;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConnectionView {
    /// What DBGuard treats it as, also when the user has not said it.
    shown_as: Environment,
    can_back_up: bool,
    can_restore: bool,
    #[serde(flatten)]
    connection: Connection,
}

impl From<Connection> for ConnectionView {
    fn from(connection: Connection) -> Self {
        Self {
            shown_as: connection.environment(),
            can_back_up: connection.can_back_up(),
            can_restore: connection.can_restore(),
            connection,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableView {
    table: String,
    linked: bool,
    columns: Vec<String>,
    key: Vec<usize>,
    set_on_apply: Vec<usize>,
    inserted: usize,
    updated: usize,
    deleted: usize,
    /// How many rows the table had, if that is known.
    size: Option<u64>,
    /// The first rows only. The counts above cover all of them.
    rows: Vec<RowChange>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeView {
    #[serde(flatten)]
    change: Change,
    can_undo: bool,
    tables: Vec<TableView>,
    impacts: Vec<String>,
    note: String,
    /// Set for a change of the structure. Then there are no tables of rows.
    migration: Option<MigrationView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrationView {
    #[serde(flatten)]
    effect: Migrated,
    lossy: bool,
    undoable: bool,
}

pub fn view(engine: &Engine, mut change: Change) -> ChangeView {
    let can_undo = engine.can_undo(&change);
    let ChangeSet {
        tables,
        impacts,
        note,
        sizes,
        migration,
    } = change.preview.take().unwrap_or_default();
    ChangeView {
        can_undo,
        tables: tables
            .into_iter()
            .map(|mut t| {
                let (inserted, updated, deleted) = t.counts();
                t.rows.truncate(ROWS_SHOWN);
                without_exact(&mut t);
                TableView {
                    size: sizes.get(&t.table).copied(),
                    table: t.table,
                    linked: t.linked,
                    columns: t.columns,
                    key: t.key,
                    set_on_apply: t.set_on_apply,
                    inserted,
                    updated,
                    deleted,
                    rows: t.rows,
                }
            })
            .collect(),
        impacts,
        note,
        migration: migration.map(|effect| MigrationView {
            lossy: effect.is_lossy(),
            undoable: effect.reverse.is_some(),
            effect,
        }),
        change,
    }
}

/// Always the last column, so the positions of the others stay right.
fn without_exact(table: &mut TableChange) {
    let Some(hidden) = table.exact else { return };
    table.columns.truncate(hidden);
    for row in &mut table.rows {
        for side in [&mut row.before, &mut row.after].into_iter().flatten() {
            side.truncate(hidden);
        }
    }
}

/// Which rows of a changed table the user wants to see.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Page {
    table: usize,
    /// `inserted`, `updated`, `deleted`, or empty for all.
    kind: String,
    text: String,
    from: usize,
}

#[derive(Serialize, Debug, PartialEq)]
pub struct Rows {
    /// How many rows fit, on all pages together.
    total: usize,
    rows: Vec<RowChange>,
}

pub fn rows(mut change: Change, page: &Page) -> Option<Rows> {
    let mut tables = change.preview.take()?.tables;
    if page.table >= tables.len() {
        return None;
    }
    let mut table = tables.swap_remove(page.table);
    without_exact(&mut table);
    let text = page.text.trim().to_lowercase();
    let mut rows = table.rows;
    rows.retain(|row| {
        let kind = match (&row.before, &row.after) {
            (None, _) => "inserted",
            (_, None) => "deleted",
            _ => "updated",
        };
        let mut values = [&row.before, &row.after].into_iter().flatten().flatten();
        (page.kind.is_empty() || page.kind == kind)
            && (text.is_empty() || values.any(|v| contains(v, &text)))
    });
    let total = rows.len();
    let rows = rows.into_iter().skip(page.from).take(ROWS_SHOWN).collect();
    Some(Rows { total, rows })
}

fn contains(value: &Value, text: &str) -> bool {
    match value {
        Value::Null => text == "null",
        Value::Int(v) | Value::Real(v) | Value::Text(v) => v.to_lowercase().contains(text),
        Value::Blob(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_row_can_be_reached() {
        let row = |n: i64| RowChange {
            before: Some(vec![
                n.into(),
                Value::Text(format!("Name {n}")),
                Value::Null,
            ]),
            after: (n % 2 == 0).then(|| vec![n.into(), Value::Text("New".into()), Value::Null]),
        };
        let change: Change = serde_json::from_value(serde_json::json!({
            "id": "1", "connectionId": "c", "connectionName": "shop", "agent": "a",
            "statement": "s", "reason": "", "status": "WAITING", "message": "",
            "createdAt": 0, "summary": "", "undoStarted": false,
            "preview": { "tables": [{
                "table": "t", "linked": false, "columns": ["id", "name", "exact"],
                "key": [0], "set_on_apply": [], "exact": 2,
                "rows": (0..450).map(row).collect::<Vec<_>>(),
            }] },
        }))
        .unwrap();
        let find = |kind: &str, text: &str, from| {
            let page = Page {
                table: 0,
                kind: kind.into(),
                text: text.into(),
                from,
            };
            let found = rows(change.clone(), &page).unwrap();
            (found.total, found.rows.len())
        };
        assert_eq!(find("", "", 0), (450, 200));
        assert_eq!(find("", "", 400), (450, 50));
        assert_eq!(find("deleted", "", 200), (225, 25));
        assert_eq!(find("", "name 449", 0), (1, 1));
        assert_eq!(
            find("", "null", 0),
            (0, 0),
            "the hidden column is not searched"
        );
        let page = Page {
            table: 1,
            ..Page::default()
        };
        assert_eq!(rows(change.clone(), &page), None);
        let shown = rows(change.clone(), &Page::default()).unwrap().rows;
        assert_eq!(shown[0].before.as_ref().unwrap().len(), 2);
    }
}
