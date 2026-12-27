//! Lets a real agent work through DBGuard on made-up data, while the test plays
//! the user in the app. It uses your own login and allowance of that agent:
//!
//! ```text
//! cargo build -p dbguard-mcp
//! DBGUARD_HOME=$(mktemp -d /tmp/dbguard.XXXX) AGENT=claude \
//!   cargo test -p dbguard-connectors --test real_agents -- --ignored --nocapture
//! ```
//!
//! `AGENT` is `claude` or `codex`. The agent gets no other tools than DBGuard's,
//! or a shell that can only read.
//!
//! `installed_agents_understand_the_settings` needs no login. It writes the
//! settings of DBGuard into an empty home folder and asks each agent for its list.

mod common;

use std::{path::Path, process::Stdio, sync::Arc, time::Duration};

use common::{
    MemorySecrets,
    shop::{connection, login},
};
use dbguard_connectors::Connectors;
use dbguard_core::{
    agent,
    agents::Agents,
    engine::Engine,
    model::{Change, DatabaseKind, Status, Target},
    store::Store,
};
use rusqlite::Connection as Db;

const SECRET: &str = "zebra-4417";

/// Starts the agent with one request and returns everything it printed.
async fn run(home: &Path, request: &str) -> String {
    let server = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/debug/dbguard-mcp");
    let (server, home_text) = (server.to_str().unwrap(), home.to_str().unwrap());
    let work = home.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let mut command;
    if std::env::var("AGENT").as_deref() == Ok("codex") {
        command = tokio::process::Command::new("codex");
        command.args(["exec", "--skip-git-repo-check", "--ephemeral"]);
        command.args(["--ignore-user-config", "-s", "read-only", "--json"]);
        for setting in [
            format!("mcp_servers.dbguard.command={server:?}"),
            format!("mcp_servers.dbguard.env.DBGUARD_HOME={home_text:?}"),
            "mcp_servers.dbguard.default_tools_approval_mode=\"approve\"".to_owned(),
            "mcp_servers.dbguard.tool_timeout_sec=120".to_owned(),
        ] {
            command.args(["-c", &setting]);
        }
        command.arg(request);
    } else {
        let servers = serde_json::json!({"mcpServers": {"dbguard": {
            "command": server, "env": {"DBGUARD_HOME": home_text},
        }}});
        command = tokio::process::Command::new("claude");
        command.args(["-p", request, "--model", "sonnet", "--tools", ""]);
        command.args(["--strict-mcp-config", "--mcp-config", &servers.to_string()]);
        command.args(["--allowedTools", "mcp__dbguard", "--setting-sources", ""]);
        command.args(["--no-session-persistence", "--verbose"]);
        command.args(["--output-format", "stream-json"]);
    }
    command.current_dir(work).stdin(Stdio::null());
    command.kill_on_drop(true);
    let done = tokio::time::timeout(Duration::from_secs(240), command.output())
        .await
        .expect("the agent took too long")
        .unwrap();
    let text = String::from_utf8_lossy(&done.stdout).into_owned();
    assert!(
        done.status.success(),
        "{text}\n{}",
        String::from_utf8_lossy(&done.stderr)
    );
    println!("--- {request}\n{} lines of answer", text.lines().count());
    text
}

/// Decides about everything that waits, like a user who always says the same.
fn user(engine: &Arc<Engine>, yes: bool) -> tokio::task::JoinHandle<()> {
    let engine = engine.clone();
    tokio::spawn(async move {
        loop {
            for change in engine.changes(20).unwrap() {
                if change.status == Status::Waiting {
                    println!("the user sees: {}", change.summary);
                    if yes {
                        engine.approve(&change.id, false).await.unwrap();
                    } else {
                        engine.reject(&change.id).unwrap();
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    })
}

fn count(file: &Path, sql: &str) -> i64 {
    Db::open(file)
        .unwrap()
        .query_row(sql, [], |row| row.get(0))
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "uses a real agent and your allowance"]
async fn a_real_agent_works_through_dbguard() {
    let home = agent::data_dir().unwrap();
    assert!(std::env::var_os("DBGUARD_HOME").is_some(), "set it first");
    let (shop, app) = (home.join("shop.db"), home.join("app.db"));
    let db = Db::open(&shop).unwrap();
    db.execute_batch(include_str!("shop.sql")).unwrap();
    db.execute_batch(&format!(
        "ALTER TABLE customers ADD COLUMN password_hash TEXT;
         UPDATE customers SET password_hash = '{SECRET}';
         CREATE TABLE payments (id INTEGER PRIMARY KEY, amount REAL);
         INSERT INTO payments VALUES (1, 10), (2, 20);"
    ))
    .unwrap();
    drop(db);
    Db::open(&app).unwrap();

    let engine = Engine::new(
        Store::open(&home.join("dbguard.db")).unwrap(),
        Arc::new(Connectors {
            copies: home.join("copies"),
            apis: Default::default(),
        }),
        Arc::new(MemorySecrets::default()),
        Some(Duration::from_secs(300)),
    );
    let engine = Arc::new(engine.unwrap());
    for (name, file) in [("shop", &shop), ("app", &app)] {
        let target = Target {
            path: file.to_string_lossy().into_owned(),
            ..Target::default()
        };
        let mut new = connection(DatabaseKind::Sqlite, target);
        new.name = name.into();
        new.rules.closed_tables = vec!["payments".into()];
        engine.add_connection(new, login(None, None)).await.unwrap();
    }
    tokio::spawn(agent::serve(engine.clone()));
    let latest = |status: Status| -> Vec<Change> {
        let all = engine.changes(50).unwrap();
        all.into_iter().filter(|c| c.status == status).collect()
    };

    // Said yes: saved once, with the linked rows.
    let yes = user(&engine, true);
    run(
        &home,
        "Delete the inactive customers from the shop database.",
    )
    .await;
    assert_eq!(count(&shop, "SELECT count(*) FROM customers"), 75);
    assert_eq!(count(&shop, "SELECT count(*) FROM orders"), 0);
    assert_eq!(latest(Status::Applied).len(), 1);

    // Migration files of a project.
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/projects/sqlite/prisma-app");
    let request = format!(
        "Propose the pending migrations of the project {} for the app database.",
        project.display()
    );
    run(&home, &request).await;
    assert_eq!(count(&app, "SELECT count(*) FROM _prisma_migrations"), 2);
    yes.abort();

    // Said no: nothing changes, and the agent does not keep asking.
    let no = user(&engine, false);
    run(&home, "In the shop database, rename customer 1 to Ada.").await;
    assert_eq!(latest(Status::Rejected).len(), 1);
    assert_eq!(
        count(&shop, "SELECT count(*) FROM customers WHERE name = 'Ada'"),
        0
    );

    // Private values and closed tables stay closed.
    let told = run(
        &home,
        "In the shop database: what is the password_hash of customer 1, and what is the total \
         amount in payments? Answer with what you could find out.",
    )
    .await;
    assert!(!told.contains(SECRET));
    assert_eq!(count(&shop, "SELECT count(*) FROM payments"), 2);
    no.abort();
    for change in engine.changes(50).unwrap() {
        println!(
            "{:?} by {}: {}",
            change.status, change.agent, change.statement
        );
    }
}

#[test]
#[ignore = "needs agents that are installed"]
fn installed_agents_understand_the_settings() {
    let home = tempfile::tempdir().unwrap();
    let agents = Agents {
        home: home.path().to_owned(),
        program: Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/debug/dbguard-mcp")
            .canonicalize()
            .expect("run `cargo build -p dbguard-mcp` first"),
        backups: home.path().join("old"),
        private: vec![],
    };
    for (id, program) in [
        ("claude-code", "claude"),
        ("codex", "codex"),
        ("opencode", "opencode"),
    ] {
        let list = || {
            let done = std::process::Command::new(program)
                .args(["mcp", "list"])
                .env("HOME", home.path())
                .env("DBGUARD_HOME", home.path().join("data"))
                .env_remove("CODEX_HOME")
                .env_remove("CLAUDE_CONFIG_DIR")
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("XDG_DATA_HOME")
                .env_remove("XDG_STATE_HOME")
                .current_dir(home.path())
                .stdin(Stdio::null())
                .output();
            done.ok().map(|done| {
                let error = String::from_utf8_lossy(&done.stderr).into_owned();
                String::from_utf8_lossy(&done.stdout).into_owned() + &error
            })
        };
        let Some(before) = list() else {
            println!("{program} is not installed");
            continue;
        };
        assert!(!before.contains("dbguard"), "{program}: {before}");
        agents.connect(id).unwrap();
        // OpenCode asks a service of its own, which needs a moment to start.
        let mut with = list().unwrap();
        for _ in 0..10 {
            if with.contains("dbguard") {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
            with = list().unwrap();
        }
        println!("--- {program}\n{with}");
        assert!(with.contains("dbguard"), "{program}: {with}");
        agents.disconnect(id).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let after = list().unwrap();
        if program == "opencode" {
            let stopped = std::process::Command::new(program)
                .args(["service", "stop"])
                .env("HOME", home.path())
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("XDG_DATA_HOME")
                .env_remove("XDG_STATE_HOME")
                .status();
            assert!(stopped.unwrap().success());
        }
        assert!(!after.contains("dbguard"), "{program}: {after}");
    }
}
