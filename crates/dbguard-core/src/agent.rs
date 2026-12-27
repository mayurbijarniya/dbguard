//! The private local socket between `dbguard-mcp` and the desktop app.
//!
//! There is deliberately no request that approves, rejects or undoes a change.

use std::{io, path::PathBuf, sync::Arc, time::Duration};

use interprocess::local_socket::{ListenerOptions, Name, tokio::Stream, tokio::prelude::*};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

use crate::{
    Error, Result,
    engine::{Engine, Proposal},
    migration::Bundle,
    model::{Change, Status, Table},
    rules::fits,
};

const MAX_REQUEST: u64 = 1024 * 1024;
const MAX_WAIT: u64 = 50;
/// Agents cannot read much more in one answer. This is about 15,000 words.
const MAX_SCHEMA: usize = 60_000;
/// Agents often give up after a minute. A slow preview goes on without them.
const ANSWER_TIME: Duration = Duration::from_secs(45);

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "request", rename_all = "snake_case")]
pub enum Request {
    ListDatabases,
    GetSchema {
        database: String,
        /// Names or patterns such as `order*`. Without any, everything.
        #[serde(default)]
        tables: Vec<String>,
    },
    ProposeChange {
        database: String,
        statement: String,
        reason: String,
        agent: String,
    },
    ProposeMigration {
        database: String,
        folder: PathBuf,
        reason: String,
        agent: String,
    },
    GetChangeStatus {
        change_id: String,
        wait_seconds: u64,
    },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ok(serde_json::Value),
    Error(String),
}

/// DBGuard's private folder. `DBGUARD_HOME` overrides it for tests.
pub fn data_dir() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("DBGUARD_HOME") {
        return Ok(path.into());
    }
    // On Windows not in the part of the profile that roams between computers,
    // and with the second copies beside it, not inside one shared folder.
    #[cfg(windows)]
    let found = directories::BaseDirs::new().map(|d| d.data_local_dir().join("DBGuard"));
    #[cfg(not(windows))]
    let found = directories::ProjectDirs::from("", "", "DBGuard").map(|d| d.data_dir().to_owned());
    found.ok_or_else(|| Error::Storage("Could not find your home folder.".into()))
}

fn socket_name() -> io::Result<Name<'static>> {
    let path = data_dir().map_err(io::Error::other)?.join("agent.sock");
    #[cfg(unix)]
    {
        use interprocess::local_socket::{GenericFilePath, ToFsName};
        path.into_os_string().to_fs_name::<GenericFilePath>()
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::{GenericNamespaced, ToNsName};
        path.to_string_lossy()
            .replace(['\\', ':'], "-")
            .to_ns_name::<GenericNamespaced>()
    }
}

/// Sends one request to the app. Any failure means the change did not happen.
pub async fn ask(request: &Request) -> Result<serde_json::Value> {
    let not_running =
        |_| Error::Blocked("DBGuard is not running, change blocked. Open the DBGuard app.".into());
    let stream = Stream::connect(socket_name()?).await.map_err(not_running)?;
    let mut line = serde_json::to_string(request).map_err(|e| Error::Storage(e.to_string()))?;
    line.push('\n');
    (&stream)
        .write_all(line.as_bytes())
        .await
        .map_err(not_running)?;

    let mut reply = String::new();
    BufReader::new(&stream).read_line(&mut reply).await?;
    match serde_json::from_str(&reply) {
        Ok(Response::Ok(value)) => Ok(value),
        Ok(Response::Error(message)) => Err(Error::Blocked(message)),
        Err(_) => Err(Error::Blocked(
            "DBGuard closed before it answered. Check the change's status before trying again."
                .into(),
        )),
    }
}

/// Answers agents until the app closes. The caller must hold the app's
/// single-instance lock, so a socket file left by a crash can be replaced.
pub async fn serve(engine: Arc<Engine>) -> Result<()> {
    loop {
        #[cfg(unix)]
        match std::fs::remove_file(data_dir()?.join("agent.sock")) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        }
        let listener = ListenerOptions::new().name(socket_name()?).create_tokio()?;
        while socket_exists() {
            // Look again now and then, in case someone deleted the socket.
            match tokio::time::timeout(Duration::from_secs(2), listener.accept()).await {
                Ok(Ok(stream)) => {
                    let engine = engine.clone();
                    tokio::spawn(async move {
                        let _ = answer(&engine, &stream).await; // the agent hung up
                    });
                }
                Ok(Err(_)) => tokio::time::sleep(Duration::from_millis(100)).await,
                Err(_) => {}
            }
        }
    }
}

fn socket_exists() -> bool {
    !cfg!(unix) || data_dir().is_ok_and(|dir| dir.join("agent.sock").exists())
}

async fn answer(engine: &Arc<Engine>, stream: &Stream) -> io::Result<()> {
    let mut line = String::new();
    BufReader::new(stream.take(MAX_REQUEST))
        .read_line(&mut line)
        .await?;
    let response = match serde_json::from_str(&line) {
        Ok(request) => match handle(engine, request).await {
            Ok(value) => Response::Ok(value),
            Err(e) => Response::Error(e.to_string()),
        },
        Err(_) => Response::Error("DBGuard did not understand this request.".into()),
    };
    let mut reply = serde_json::to_string(&response)?;
    reply.push('\n');
    let mut writer = stream;
    writer.write_all(reply.as_bytes()).await?;
    writer.flush().await
}

async fn handle(engine: &Arc<Engine>, request: Request) -> Result<serde_json::Value> {
    match request {
        Request::ListDatabases => {
            let list: Vec<_> = engine
                .connections()?
                .into_iter()
                .map(|c| {
                    serde_json::json!({
                        "name": c.name, "kind": c.kind, "agents_can_read_rows": c.allow_reads,
                        "agents_can_change_structure": c.allow_structure,
                        "environment": c.environment(),
                        "closed_tables": c.rules.closed_tables,
                        "most_rows_in_one_change": c.rules.max_rows,
                    })
                })
                .collect();
            Ok(list.into())
        }
        Request::GetSchema { database, tables } => {
            outline(engine.schema_for_agent(&database).await?, &tables)
        }
        Request::ProposeChange {
            database,
            statement,
            reason,
            agent,
        } => {
            if Bundle::read(&statement).is_some() {
                return Err(Error::Blocked(
                    "Send migration files with propose_migration, so that DBGuard reads them itself."
                        .into(),
                ));
            }
            send(engine, database, statement, agent, reason).await
        }
        Request::ProposeMigration {
            database,
            folder,
            reason,
            agent,
        } => {
            let statement = engine.pending_migrations(&database, &folder).await?;
            send(engine, database, statement, agent, reason).await
        }
        Request::GetChangeStatus {
            change_id,
            wait_seconds,
        } => {
            // Subscribe first, so a decision made in between is not missed.
            let mut updates = engine.updates();
            let deadline = tokio::time::sleep(Duration::from_secs(wait_seconds.min(MAX_WAIT)));
            tokio::pin!(deadline);
            loop {
                let change = engine.change(&change_id)?;
                let settled = !matches!(
                    change.status,
                    Status::Received | Status::Previewing | Status::Waiting | Status::Applying
                );
                if settled || wait_seconds == 0 {
                    return Ok(describe(engine, &change));
                }
                tokio::select! {
                    _ = updates.recv() => {}
                    () = &mut deadline => return Ok(describe(engine, &engine.change(&change_id)?)),
                }
            }
        }
    }
}

async fn send(
    engine: &Arc<Engine>,
    database: String,
    statement: String,
    agent: String,
    reason: String,
) -> Result<serde_json::Value> {
    let id = uuid::Uuid::new_v4().to_string();
    let (worker, name) = (engine.clone(), id.clone());
    let work = tokio::spawn(async move {
        worker
            .propose_as(name, &database, &statement, &agent, &reason)
            .await
    });
    match tokio::time::timeout(ANSWER_TIME, work).await {
        Ok(done) => match done.map_err(|e| Error::Storage(e.to_string()))?? {
            Proposal::Rows(rows) => {
                serde_json::to_value(rows).map_err(|e| Error::Storage(e.to_string()))
            }
            Proposal::Change(change) => Ok(describe(engine, &change)),
        },
        // The preview goes on. The agent can ask about it by its id.
        Err(_) => Ok(describe(engine, &engine.change(&id)?)),
    }
}

fn describe(engine: &Engine, change: &Change) -> serde_json::Value {
    // The database's own error, or a count, could give a private value away.
    if engine.names_private(change) {
        let mut open = change.clone();
        open.summary = "Only the user can see this, because it uses private columns.".into();
        open.preview = None;
        if !open.message.is_empty() {
            open.message = open.summary.clone();
        }
        return told(&open);
    }
    told(change)
}

fn told(change: &Change) -> serde_json::Value {
    let meaning = match change.status {
        Status::Received | Status::Previewing => "DBGuard is still working out the effect.",
        Status::Waiting => {
            "Nothing has changed yet. The user must approve or reject this in the DBGuard app."
        }
        Status::Blocked => "Not allowed. Nothing was changed.",
        Status::Rejected => "The user said no. Do not send the same change again unless they ask.",
        Status::Expired => "Nobody approved it in time. Nothing was changed.",
        Status::Conflict => "The data changed after the preview. Nothing was changed.",
        Status::Applying => "Being saved now.",
        Status::Applied => "Saved to the real database.",
        Status::Failed => "It failed. Nothing was changed.",
        Status::Unknown => {
            "The result is not known. Do not retry. Ask the user to check it in DBGuard."
        }
        Status::Partly => {
            "Only some steps were saved. Do not retry. Tell the user what the details say."
        }
        Status::Unverified => {
            "Every step was saved, but the result is not what the preview showed. Do not retry. \
             Tell the user what the details say."
        }
        Status::Undone => "It was applied, then the user undid it.",
    };
    serde_json::json!({
        "change_id": change.id,
        "status": change.status,
        "meaning": meaning,
        "effect": change.summary,
        "note": change.preview.as_ref().map(|p| &p.note).filter(|n| !n.is_empty()),
        "links": change.preview.as_ref().map(|p| &p.impacts),
        "structure": change.preview.as_ref().and_then(|p| p.migration.as_ref()).map(|m| &m.changes),
        "details": change.message,
    })
}

/// The structure, in a size that an agent can read. A large database is first
/// only a list of its tables, and the agent then asks for those that it needs.
fn outline(mut tables: Vec<Table>, wanted: &[String]) -> Result<serde_json::Value> {
    let storage = |e: serde_json::Error| Error::Storage(e.to_string());
    if !wanted.is_empty() {
        for name in wanted {
            if !tables.iter().any(|t| fits(name, &t.name)) {
                return Err(Error::NotFound(format!(
                    "There is no table {name} here, or the user closed it."
                )));
            }
        }
        tables.retain(|t| wanted.iter().any(|name| fits(name, &t.name)));
    }
    let all = serde_json::to_value(&tables).map_err(storage)?;
    // One wide table alone is always sent, because it cannot be asked for in parts.
    if tables.len() == 1 || all.to_string().len() <= MAX_SCHEMA {
        return Ok(all);
    }
    let count = tables.len();
    let note = "This is too much for one answer, so here are only the tables. Call get_schema again \
                with `tables`: the names of the few that you need, or a pattern such as order*.";
    let listed: Vec<_> = tables
        .iter()
        .map(|t| {
            let mut links: Vec<_> = t.links.iter().map(|l| &l.references_table).collect();
            links.dedup();
            serde_json::json!({"name": t.name, "columns": t.columns.len(), "links_to": links})
        })
        .collect();
    let list = serde_json::json!({"note": note, "table_count": count, "tables": listed});
    if list.to_string().len() <= MAX_SCHEMA {
        return Ok(list);
    }
    let mut left = MAX_SCHEMA;
    let names: Vec<_> = tables
        .iter()
        .map(|t| &t.name)
        .take_while(|name| {
            let size = name.len() + 3;
            let room = size <= left;
            left = left.saturating_sub(size);
            room
        })
        .collect();
    Ok(serde_json::json!({
        "note": note, "table_count": count, "tables_not_listed": count - names.len(), "tables": names,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column, Link};

    fn tables(count: usize, columns: usize) -> Vec<Table> {
        let column = |i| Column {
            name: format!("column_{i}"),
            data_type: "integer".into(),
            nullable: true,
            primary_key: i == 0,
        };
        let table = |i: usize| Table {
            name: format!("orders_{i}"),
            columns: (0..columns).map(column).collect(),
            links: vec![Link {
                columns: vec!["column_1".into()],
                references_table: "orders_0".into(),
            }],
        };
        (0..count).map(table).collect()
    }

    #[test]
    fn a_large_structure_is_read_in_parts() {
        let ask = |count, columns, wanted: &[&str]| {
            let wanted: Vec<_> = wanted.iter().map(|w| (*w).to_owned()).collect();
            outline(tables(count, columns), &wanted)
        };
        // A usual database is sent at once, as before.
        let small = ask(10, 10, &[]).unwrap();
        assert_eq!(small.as_array().unwrap().len(), 10);
        assert_eq!(small[0]["columns"][0]["primary_key"], true);

        let list = ask(100, 100, &[]).unwrap();
        assert_eq!(list["table_count"], 100);
        assert_eq!(list["tables"][7]["name"], "orders_7");
        assert_eq!(list["tables"][7]["columns"], 100);
        assert_eq!(list["tables"][7]["links_to"][0], "orders_0");
        assert!(list.to_string().len() < MAX_SCHEMA);

        let two = ask(100, 100, &["orders_7", "ORDERS_8"]).unwrap();
        assert_eq!(two.as_array().unwrap().len(), 2);
        assert_eq!(two[1]["columns"].as_array().unwrap().len(), 100);
        assert_eq!(
            ask(100, 9, &["*_1*"]).unwrap().as_array().unwrap().len(),
            11
        );
        // One table is never held back, however wide it is.
        let wide = ask(3, 3000, &["orders_2"]).unwrap();
        assert_eq!(wide[0]["columns"].as_array().unwrap().len(), 3000);
        assert!(ask(3, 3, &["orders_1", "secret"]).is_err());

        let huge = ask(20_000, 2, &[]).unwrap();
        let listed = huge["tables"].as_array().unwrap().len();
        assert!(listed > 1000 && huge.to_string().len() < MAX_SCHEMA + 1000);
        assert_eq!(huge["tables_not_listed"], 20_000 - listed);
    }
}
