//! Looks for database passwords in a project's `.env` files. An agent that can
//! read one can go around DBGuard.

use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::{Error, Result, address, model::Connection};

const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 1024 * 1024;
const SKIP: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    "dist",
    "build",
    ".next",
    ".turbo",
    "vendor",
    "venv",
    ".venv",
];

/// One line that holds a password. Its value is never included.
#[derive(Debug, Serialize)]
pub struct Found {
    pub file: String,
    pub name: String,
    /// The database in DBGuard that it opens, if it is one of them.
    pub database: Option<String>,
}

pub fn scan(folder: &Path, connections: &[Connection]) -> Result<Vec<Found>> {
    let mut found = Vec::new();
    walk(folder, |path, name| {
        if name.starts_with(".env") || name.ends_with(".env") {
            read(folder, path.to_owned(), connections, &mut found);
        }
    })?;
    found.sort_by(|a, b| (&a.file, &a.name).cmp(&(&b.file, &b.name)));
    Ok(found)
}

/// Calls `each` for every file of a project, without what tools put there.
pub fn walk(folder: &Path, mut each: impl FnMut(&Path, &str)) -> Result<()> {
    if !folder.is_dir() {
        return Err(Error::NotFound("This folder does not exist.".into()));
    }
    let mut seen = 0;
    let mut folders = vec![folder.to_owned()];
    while let Some(current) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue; // not allowed to look inside
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_FILES {
                return Err(Error::Blocked(
                    "This folder is very large. Choose one project instead.".into(),
                ));
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_dir() {
                if !SKIP.contains(&name.as_str()) {
                    folders.push(entry.path());
                }
            } else if kind.is_file() {
                each(&entry.path(), &name);
            }
        }
    }
    Ok(())
}

fn read(folder: &Path, path: PathBuf, connections: &[Connection], found: &mut Vec<Found>) {
    let small = path.metadata().is_ok_and(|m| m.len() <= MAX_BYTES);
    let Some(text) = small.then(|| std::fs::read_to_string(&path).ok()).flatten() else {
        return;
    };
    for line in text.lines() {
        let line = line.trim();
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        let value = value.trim().trim_matches(['"', '\'']);
        if name.starts_with('#') || value.is_empty() {
            continue;
        }
        let address = address::parse(value).ok().filter(|a| a.password.is_some());
        let upper = name.to_uppercase();
        let is_password = [
            "DB", "DATABASE", "PG", "POSTGRES", "MYSQL", "MARIADB", "MONGO", "MSSQL",
        ]
        .iter()
        .any(|word| upper.contains(word))
            && ["PASS", "PWD"].iter().any(|word| upper.contains(word));
        if address.is_none() && !is_password {
            continue;
        }
        let database = address.and_then(|a| {
            connections
                .iter()
                .find(|c| c.target.host == a.target.host && c.target.database == a.target.database)
                .map(|c| c.name.clone())
        });
        found.push(Found {
            file: path
                .strip_prefix(folder)
                .unwrap_or(&path)
                .display()
                .to_string(),
            name: name.to_owned(),
            database,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DatabaseKind, Target};

    #[test]
    fn finds_passwords_but_never_shows_them() {
        let dir = tempfile::TempDir::new().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            ".env",
            "# DATABASE_URL=postgres://u:hidden-1@h/x\nPORT=3000\n\
             export DATABASE_URL=\"postgres://u:hidden-2@db.example.com/shop\"\nPUBLIC_URL=https://a.b\n",
        );
        write(
            "api/.env.local",
            "DB_PASSWORD='hidden-3'\nDB_PASSWORD_FILE=\nEMAIL_PASSWORD=x\n",
        );
        write("node_modules/x/.env", "DB_PASSWORD=hidden-4\n");
        write("notes.txt", "DB_PASSWORD=hidden-5\n");
        let shop = Connection {
            id: "1".into(),
            name: "shop".into(),
            kind: DatabaseKind::Postgres,
            target: Target {
                host: "db.example.com".into(),
                database: "shop".into(),
                ..Target::default()
            },
            allow_reads: false,
            allow_structure: false,
            environment: None,
            rules: Default::default(),
        };
        let found = scan(dir.path(), &[shop]).unwrap();
        let names: Vec<_> = found.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["DATABASE_URL", "DB_PASSWORD"]);
        assert_eq!(found[0].database.as_deref(), Some("shop"));
        assert!(!serde_json::to_string(&found).unwrap().contains("hidden"));
    }
}
