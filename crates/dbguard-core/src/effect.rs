//! What a migration did, measured before and after it ran.

use serde::{Deserialize, Serialize};

use crate::model::plural;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Action {
    Added,
    Removed,
    Changed,
    Renamed,
}

/// One part of the structure that is different afterwards.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StructureChange {
    pub action: Action,
    /// `table`, `column`, `index`, `foreign key` and so on.
    pub kind: String,
    /// The table it belongs to. Empty for a table itself.
    pub table: String,
    pub name: String,
    pub before: String,
    pub after: String,
    /// The columns and rules of an added or removed table.
    pub parts: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum LossKind {
    Rows,
    Values,
    /// The values stay, but in another type, so a part of them may be cut off.
    Converted,
}

/// Data that is gone afterwards.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Loss {
    pub kind: LossKind,
    pub table: String,
    /// Empty when whole rows are gone.
    pub column: String,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StepEffect {
    pub sql: String,
    /// Rows that a data step touched. None for a change of the structure.
    pub rows: Option<u64>,
}

/// What must still be true of an added part when it is taken away again.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Guard {
    /// The table that this SQL counts has no rows.
    Empty { table: String, sql: String },
    /// Nobody gave the rows different values. `sql` returns how many different
    /// values there are, and the smallest one.
    Same {
        table: String,
        column: String,
        sql: String,
        value: Option<String>,
    },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Migrated {
    /// Files that are recorded as done.
    pub files: Vec<String>,
    pub steps: Vec<StepEffect>,
    pub changes: Vec<StructureChange>,
    pub lost: Vec<Loss>,
    /// SQL that takes everything away again. It was tried on the copy.
    pub reverse: Option<Vec<String>>,
    pub guards: Vec<Guard>,
    /// Why there is no undo.
    pub no_undo: String,
    /// The structure of the real database when the preview was made.
    pub base: String,
    /// The database saves every step by itself and cannot take a part back.
    pub step_by_step: bool,
}

impl Migrated {
    /// True when the real effect is what the user approved. It may lose less
    /// than the preview said, because a live database keeps moving, but never more.
    pub fn fits(&self, approved: &Migrated) -> bool {
        let no_worse = |loss: &Loss| {
            approved.lost.iter().any(|a| {
                (a.kind, &a.table, &a.column) == (loss.kind, &loss.table, &loss.column)
                    && loss.count <= a.count
            })
        };
        self.files == approved.files
            && self.steps == approved.steps
            && self.changes == approved.changes
            && self.lost.iter().all(no_worse)
    }

    pub fn is_lossy(&self) -> bool {
        self.lost.iter().any(|l| l.kind != LossKind::Converted)
    }

    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        for loss in &self.lost {
            let n = loss.count;
            parts.push(match loss.kind {
                LossKind::Rows => {
                    format!("{} will be deleted from {}.", plural(n, "row"), loss.table)
                }
                LossKind::Values => format!(
                    "{} will be deleted from {}.{}.",
                    plural(n, "value"),
                    loss.table,
                    loss.column
                ),
                LossKind::Converted => format!(
                    "{} will be converted in {}.{}.",
                    plural(n, "value"),
                    loss.table,
                    loss.column
                ),
            });
        }
        for (action, verb) in [
            (Action::Removed, "removed"),
            (Action::Added, "added"),
            (Action::Changed, "changed"),
            (Action::Renamed, "renamed"),
        ] {
            let mut kinds: Vec<(&str, u64)> = Vec::new();
            for change in self.changes.iter().filter(|c| c.action == action) {
                match kinds.iter_mut().find(|(k, _)| *k == change.kind) {
                    Some((_, n)) => *n += 1,
                    None => kinds.push((&change.kind, 1)),
                }
            }
            for (kind, n) in kinds {
                parts.push(format!("{} will be {verb}.", plural(n, kind)));
            }
        }
        let rows: u64 = self.steps.iter().filter_map(|s| s.rows).sum();
        if rows > 0 {
            parts.push(format!(
                "{} will be written by the script.",
                plural(rows, "row")
            ));
        }
        if !self.files.is_empty() {
            let files = plural(self.files.len() as u64, "migration");
            parts.push(format!("{files} will be recorded as done."));
        }
        parts.join(" ")
    }
}
