//! What all backups share: a backup counts only after it was restored once and
//! compared with the real database, table by table.

use std::collections::BTreeMap;

use dbguard_core::{Error, Result, model::BackedUp};

/// What one table holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    pub rows: u64,
    /// The columns, and a sum over all values. Both sides are made the same
    /// way. Empty if this table has values that cannot be summed up.
    pub print: String,
}

pub type Counts = BTreeMap<String, Contents>;

/// `before` and `after` describe the real database around the backup. A live
/// database can change in between. Then the number of rows must lie between the
/// two, and nothing more can be said about the values.
pub fn verify(before: &Counts, after: &Counts, restored: &Counts) -> Result<BackedUp> {
    let mut compared = true;
    for (table, made) in restored {
        let sides = [before.get(table), after.get(table)];
        let known: Vec<u64> = sides.iter().flatten().map(|c| c.rows).collect();
        let low = known.iter().min().copied().unwrap_or(0);
        let high = known.iter().max().copied().unwrap_or(u64::MAX);
        let rows = made.rows;
        if !(low..=high).contains(&rows) {
            return Err(Error::Conflict(format!(
                "The backup of {table} has {rows} rows, but the database has {low} to {high}. \
                 If the database is busy right now, try again."
            )));
        }
        match sides {
            [Some(a), Some(b)] if a == b && !a.print.is_empty() && !made.print.is_empty() => {
                if a.print != made.print {
                    return Err(Error::Conflict(format!(
                        "The backup of {table} has the right number of rows, but its columns or \
                         values are not the same as in the database."
                    )));
                }
            }
            _ => compared = false,
        }
    }
    let lost = before
        .keys()
        .find(|t| after.contains_key(*t) && !restored.contains_key(*t));
    if let Some(table) = lost {
        return Err(Error::Conflict(format!(
            "The table {table} is missing in the backup."
        )));
    }
    Ok(BackedUp {
        tables: restored.len() as u64,
        rows: restored.values().map(|c| c.rows).sum(),
        compared,
        ..BackedUp::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts(list: &[(&str, u64, &str)]) -> Counts {
        let one = |(table, rows, print): &(&str, u64, &str)| {
            let print = (*print).to_owned();
            ((*table).to_owned(), Contents { rows: *rows, print })
        };
        list.iter().map(one).collect()
    }

    #[test]
    fn notices_missing_rows_and_tables() {
        let a = counts(&[("x", 3, "1"), ("y", 0, "0")]);
        let b = counts(&[("x", 5, "2"), ("y", 0, "0")]);
        for good in [3, 4, 5] {
            let made = verify(&a, &b, &counts(&[("x", good, "9"), ("y", 0, "0")])).unwrap();
            assert_eq!((made.tables, made.rows, made.compared), (2, good, false));
        }
        assert!(verify(&a, &b, &counts(&[("x", 2, "1"), ("y", 0, "0")])).is_err());
        assert!(verify(&a, &b, &counts(&[("x", 3, "1")])).is_err());
    }

    #[test]
    fn notices_other_values_when_nobody_was_writing() {
        let a = counts(&[("x", 3, "1")]);
        assert!(verify(&a, &a, &a).unwrap().compared);
        assert!(verify(&a, &a, &counts(&[("x", 3, "2")])).is_err());
        let unknown = counts(&[("x", 3, "")]);
        assert!(!verify(&unknown, &unknown, &unknown).unwrap().compared);
    }
}
