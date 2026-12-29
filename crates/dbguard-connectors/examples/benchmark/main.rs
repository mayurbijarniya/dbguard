//! Measures DBGuard: how fast a preview is, what it needs, and whether what it
//! shows is true. Everything goes through the same engine as the app.
//!
//! ```text
//! cargo run --release -p dbguard-connectors --example benchmark -- OUT.json KIND [ROWS,ROWS | none] [CASES]
//! ```
//!
//! `scripts/benchmark.sh` runs all of it. The data is made up and is deleted at
//! the end. Results are added to `OUT.json`, one entry for each KIND.

#[path = "../../tests/common/mod.rs"]
mod common;
mod databases;
mod shop;
mod truth;
mod watch;

use std::{
    io::{BufRead, BufReader},
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

use common::{MemorySecrets, shop as home};
use databases::{Database, Res, name_of};
use dbguard_connectors::Connectors;
use dbguard_core::{
    engine::{Engine, Proposal},
    model::{Change, Connection, DatabaseKind, Status, Target},
    store::Store,
};
use serde_json::{Value as Json, json};
use tempfile::TempDir;

/// One size is measured until this much time has passed, so the number of runs
/// differs. It is written next to each result.
const TIME: Duration = Duration::from_secs(40);
const RUNS: std::ops::RangeInclusive<usize> = 5..=30;
const CUSTOMERS: u64 = 10;

fn sql_kind(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Mariadb => "mysql",
        kind => name_of(kind),
    }
}

async fn propose(engine: &Engine, statement: &str) -> Res<Change> {
    match engine.propose("shop", statement, "benchmark", "").await? {
        Proposal::Change(change) => Ok(*change),
        Proposal::Rows(_) => Err("expected a change".into()),
    }
}

async fn waiting(engine: &Engine, statement: &str) -> Res<Change> {
    let change = propose(engine, statement).await?;
    match change.status {
        Status::Waiting => Ok(change),
        _ => Err(format!("{statement}: {}", change.message).into()),
    }
}

async fn engine_in(folder: &Path, connection: Connection, password: Option<&str>) -> Res<Engine> {
    let engine = Engine::new(
        Store::open(&folder.join("dbguard.db"))?,
        Arc::new(Connectors {
            copies: folder.join("copies"),
            apis: Default::default(),
        }),
        Arc::new(MemorySecrets::default()),
        Some(Duration::from_secs(300)),
    )?;
    let login = home::login(password, None);
    engine.add_connection(connection, login).await?;
    Ok(engine)
}

async fn engine_for(folder: &Path, db: &Database) -> Res<Engine> {
    let connection = home::connection(db.kind, db.target.clone());
    engine_in(folder, connection, db.password.as_deref()).await
}

fn ms(time: Duration) -> f64 {
    (time.as_secs_f64() * 1e5).round() / 100.0
}

/// The nearest-rank method: the P95 of fewer than 20 runs is the slowest one.
fn timings(mut runs: Vec<f64>) -> Json {
    let raw = runs.clone();
    runs.sort_by(f64::total_cmp);
    let at = |part: f64| runs[((runs.len() as f64 * part).ceil() as usize).max(1) - 1];
    json!({ "p50_ms": at(0.5), "p95_ms": at(0.95), "runs": raw.len(), "raw_ms": raw })
}

#[tokio::main]
async fn main() -> Res<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    if let [mode, folder, kind, statement] = &arguments[..]
        && mode == "one-preview"
    {
        return one_preview(Path::new(folder), kind, statement).await;
    }
    let [out, kind, more @ ..] = &arguments[..] else {
        return Err("Usage: benchmark OUT.json KIND [ROWS,ROWS | none] [CASES]".into());
    };
    let kind: DatabaseKind = serde_json::from_value(json!(kind))?;
    let mut sizes = Vec::new();
    for size in more
        .first()
        .map_or("1000,10000,100000", String::as_str)
        .split(',')
        .filter(|size| *size != "none")
    {
        sizes.push(size.parse::<u64>()?);
    }
    let cases = more.get(1).map_or(Ok(10), |n| n.parse())?;

    let mut all: Json = match std::fs::read(out) {
        Ok(text) => serde_json::from_slice(&text)?,
        Err(_) => json!({}),
    };
    if cases > 0 {
        let mut db = Database::new(kind).await?;
        println!(
            "{} {}: {cases} cases of each kind",
            name_of(kind),
            db.version
        );
        all[name_of(kind)]["version"] = json!(db.version);
        let folder = TempDir::new()?;
        let engine = engine_for(folder.path(), &db).await?;
        let score = truth::check(&mut db, &engine, cases).await?.json();
        println!("{}", serde_json::to_string_pretty(&score)?);
        all[name_of(kind)]["truth"] = score;
        db.end().await?;
    }
    let mut speed = Vec::new();
    for rows in sizes {
        let mut db = Database::new(kind).await?;
        all[name_of(kind)]["version"] = json!(db.version);
        shop::fill(&mut db, rows).await?;
        speed.push(measure(&mut db, rows).await?);
        db.end().await?;
    }
    if !speed.is_empty() {
        all[name_of(kind)]["speed"] = json!(speed);
    }
    std::fs::write(out, serde_json::to_string_pretty(&all)? + "\n")?;
    Ok(())
}

async fn measure(db: &mut Database, rows: u64) -> Res<Json> {
    let size = db.size().await?;
    let folder = TempDir::new()?;
    let engine = engine_for(folder.path(), db).await?;
    let delete = shop::delete(db, CUSTOMERS);
    let mut found = json!({ "rows": rows, "bytes": size });

    let mut cold = Vec::new();
    for _ in 0..3 {
        if db.kind == DatabaseKind::Sqlite && !watch::forget(Path::new(&db.target.path))? {
            break; // Only what was really cold is called that.
        }
        let start = Instant::now();
        let change = waiting(&engine, &delete).await?;
        cold.push(ms(start.elapsed()));
        engine.reject(&change.id)?;
        if db.kind != DatabaseKind::Sqlite {
            break;
        }
    }
    if !cold.is_empty() {
        found["first_preview"] = timings(cold);
    }

    // One more that does not count, so that every run finds the same caches.
    let warm = waiting(&engine, &delete).await?;
    engine.reject(&warm.id)?;
    let [mut preview, mut apply, mut undo] = [const { Vec::new() }; 3];
    let begin = Instant::now();
    while preview.len() < *RUNS.start() || (preview.len() < *RUNS.end() && begin.elapsed() < TIME) {
        let start = Instant::now();
        let change = waiting(&engine, &delete).await?;
        preview.push(ms(start.elapsed()));
        found["affected"] = json!(changed(&change));

        let start = Instant::now();
        let done = engine.approve(&change.id, false).await?;
        apply.push(ms(start.elapsed()));
        if done.status != Status::Applied {
            return Err(format!("not applied: {}", done.message).into());
        }
        let start = Instant::now();
        engine.undo(&change.id).await?;
        undo.push(ms(start.elapsed()));
    }
    found["preview"] = timings(preview);
    found["apply"] = timings(apply);
    found["undo"] = timings(undo);

    if let Some(copy) = time_of_copy(db, folder.path())? {
        found["copy"] = copy;
    }
    found["needs"] = watched(db, &delete)?;
    if rows == 100_000 {
        let mut more = Vec::new();
        for customers in [1, 10, 100, 1000] {
            let statement = shop::delete(db, customers);
            let mut runs = Vec::new();
            let mut affected = 0;
            for _ in 0..5 {
                let start = Instant::now();
                let change = waiting(&engine, &statement).await?;
                runs.push(ms(start.elapsed()));
                affected = changed(&change);
                engine.reject(&change.id)?;
            }
            more.push(json!({ "affected": affected, "preview": timings(runs) }));
        }
        found["by_affected_rows"] = json!(more);
        let time = found["preview"]["p50_ms"].as_f64().unwrap_or(100.0);
        found["interrupted"] = interrupted(db, &engine, &delete, time).await?;
    }
    let short: Json = ["preview", "apply", "undo", "first_preview", "copy"]
        .iter()
        .filter(|part| found[**part].is_object())
        .map(|part| {
            let part = part.to_string();
            let time = found[&part]["p50_ms"].clone();
            (part, time)
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    println!(
        "{rows} rows, {} MB: {short} {}",
        size / 1_000_000,
        found["needs"]
    );
    Ok(found)
}

fn changed(change: &Change) -> usize {
    let tables = change.preview.iter().flat_map(|p| &p.tables);
    tables.map(|t| t.rows.len()).sum()
}

/// Only SQLite's copy is one step that can be timed alone.
fn time_of_copy(db: &Database, folder: &Path) -> Res<Option<Json>> {
    if db.kind != DatabaseKind::Sqlite {
        return Ok(None);
    }
    let real = rusqlite::Connection::open(&db.target.path)?;
    let mut runs = Vec::new();
    for _ in 0..10 {
        let file = folder.join("only-a-copy.db");
        let start = Instant::now();
        drop(dbguard_connectors::sqlite::copy(&real, &file)?);
        runs.push(ms(start.elapsed()));
        std::fs::remove_file(file)?;
    }
    Ok(Some(timings(runs)))
}

/// The work of the process that is watched, or killed.
async fn one_preview(folder: &Path, kind: &str, statement: &str) -> Res<()> {
    let target: Target = serde_json::from_str(&std::env::var("BENCH_TARGET")?)?;
    let password = std::env::var("BENCH_PASSWORD").ok();
    let connection = home::connection(serde_json::from_value(json!(kind))?, target);
    let engine = engine_in(folder, connection, password.as_deref()).await?;
    println!("connected");
    tokio::time::sleep(Duration::from_millis(500)).await;
    println!("started");
    waiting(&engine, statement).await?;
    println!("done");
    Ok(())
}

fn start_one(
    db: &Database,
    folder: &Path,
    statement: &str,
) -> Res<(Child, impl Iterator<Item = String> + use<>)> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .arg("one-preview")
        .arg(folder)
        .args([name_of(db.kind), statement])
        .env("BENCH_TARGET", serde_json::to_string(&db.target)?)
        .stdout(Stdio::piped());
    if let Some(password) = &db.password {
        command.env("BENCH_PASSWORD", password);
    }
    let mut process = command.spawn()?;
    let lines = BufReader::new(process.stdout.take().ok_or("no output")?).lines();
    Ok((process, lines.map_while(Result::ok)))
}

/// Memory and disk of a whole preview, in a process of its own.
fn watched(db: &Database, statement: &str) -> Res<Json> {
    let folder = TempDir::new()?;
    let (mut process, mut lines) = start_one(db, folder.path(), statement)?;
    if lines.next().as_deref() != Some("connected") {
        return Err("the watched preview did not start".into());
    }
    std::thread::sleep(Duration::from_millis(250));
    let connected = watch::memory(process.id());
    let (mut memory, mut disk) = (connected, 0);
    while process.try_wait()?.is_none() {
        memory = memory.max(watch::memory(process.id()));
        disk = disk.max(watch::disk(&folder.path().join("copies")));
        std::thread::sleep(Duration::from_millis(5));
    }
    if lines.last().as_deref() != Some("done") {
        return Err("the watched preview did not end well".into());
    }
    Ok(
        json!({ "connected_bytes": connected, "peak_memory_bytes": memory, "peak_disk_bytes": disk }),
    )
}

/// Stops some previews, kills others, and looks at the database each time.
async fn interrupted(db: &mut Database, engine: &Engine, statement: &str, time: f64) -> Res<Json> {
    let mut before = Vec::new();
    for table in shop::TABLES {
        before.push(db.dump(table).await?);
    }
    let [mut stopped, mut killed, mut same, mut clean] = [0; 4];
    let parts = [0.1, 0.3, 0.5, 0.7, 0.9];
    for part in parts {
        let wait = Duration::from_secs_f64(time * part / 1000.0);
        let id = uuid::Uuid::new_v4().to_string();
        let work = engine.propose_as(id.clone(), "shop", statement, "benchmark", "");
        let stop = async {
            tokio::time::sleep(wait).await;
            engine.stop_preview(&id)
        };
        let (change, _) = tokio::join!(work, stop);
        if let Proposal::Change(change) = change? {
            stopped += i32::from(change.status == Status::Rejected);
            if change.status == Status::Waiting {
                engine.reject(&change.id)?;
            }
        }
        same += i32::from(unchanged(db, &before).await?);

        let folder = TempDir::new()?;
        let (mut process, mut lines) = start_one(db, folder.path(), statement)?;
        lines.find(|line| line == "started");
        tokio::time::sleep(wait).await;
        killed += i32::from(process.try_wait()?.is_none());
        process.kill()?;
        process.wait()?;
        same += i32::from(unchanged(db, &before).await?);
        // What the app does when it starts again.
        let copies = folder.path().join("copies");
        let connectors = Connectors {
            copies: copies.clone(),
            apis: Default::default(),
        };
        connectors.clean_start();
        std::fs::remove_file(folder.path().join("dbguard.db"))?;
        let again = engine_for(folder.path(), db).await?;
        again.remove_leftovers().await?;
        clean += i32::from(std::fs::read_dir(copies).map_or(0, Iterator::count) == 0);
    }
    Ok(
        json!({ "stopped": stopped, "killed": killed, "tries": parts.len(),
               "data_unchanged": same, "checks": parts.len() * 2, "left_nothing_behind": clean }),
    )
}

async fn unchanged(db: &mut Database, before: &[Vec<String>]) -> Res<bool> {
    for (table, before) in shop::TABLES.iter().zip(before) {
        if db.dump(table).await? != *before {
            return Ok(false);
        }
    }
    Ok(true)
}
