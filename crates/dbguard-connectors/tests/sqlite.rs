//! The whole safety list, run on SQLite.

mod common;

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use common::MemorySecrets;
use dbguard_connectors::Connectors;
use dbguard_core::{
    Error,
    connector::Login,
    engine::{Engine, Proposal},
    model::{Change, Connection, DatabaseKind, Status, Target},
    store::Store,
};
use rusqlite::Connection as Db;
use tempfile::TempDir;

const DELETE_INACTIVE: &str = "DELETE FROM customers WHERE active = 0";

struct Shop {
    dir: TempDir,
    /// Outlives a restart, as the real keychain does.
    secrets: Arc<MemorySecrets>,
    engine: Engine,
}

impl Shop {
    async fn new() -> Self {
        Self::with(include_str!("shop.sql"), Duration::from_secs(300)).await
    }

    async fn with(sql: &str, approval_time: Duration) -> Self {
        let dir = TempDir::new().unwrap();
        Db::open(dir.path().join("shop.db"))
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        let secrets = Arc::new(MemorySecrets::default());
        let engine = Self::engine(&dir, secrets.clone(), approval_time);
        engine
            .add_connection(
                Connection {
                    id: String::new(),
                    name: "shop".into(),
                    kind: DatabaseKind::Sqlite,
                    target: Target {
                        path: dir.path().join("shop.db").to_string_lossy().into(),
                        ..Target::default()
                    },
                    allow_reads: false,
                    allow_structure: true,
                    environment: None,
                    rules: Default::default(),
                },
                Login::default(),
            )
            .await
            .unwrap();
        Self {
            dir,
            secrets,
            engine,
        }
    }

    fn engine(dir: &TempDir, secrets: Arc<MemorySecrets>, approval_time: Duration) -> Engine {
        Engine::new(
            Store::open(&dir.path().join("dbguard.db")).unwrap(),
            Arc::new(Connectors {
                copies: dir.path().join("copies"),
                apis: Default::default(),
            }),
            secrets,
            Some(approval_time),
        )
        .unwrap()
    }

    fn copies(&self) -> PathBuf {
        self.dir.path().join("copies")
    }

    fn db(&self) -> Db {
        Db::open(self.dir.path().join("shop.db")).unwrap()
    }

    fn dump(&self, table: &str) -> Vec<String> {
        let db = self.db();
        let mut query = db
            .prepare(&format!("SELECT * FROM {table} ORDER BY 1"))
            .unwrap();
        let n = query.column_count();
        query
            .query_map([], |r| {
                Ok((0..n)
                    .map(|i| format!("{:?}|", r.get_ref(i).unwrap()))
                    .collect())
            })
            .unwrap()
            .map(|r| r.unwrap())
            .collect()
    }

    fn everything(&self) -> Vec<Vec<String>> {
        vec![self.dump("customers"), self.dump("orders")]
    }

    async fn propose(&self, sql: &str) -> Change {
        match self.engine.propose("shop", sql, "test", "").await.unwrap() {
            Proposal::Change(change) => *change,
            Proposal::Rows(_) => panic!("expected a change"),
        }
    }

    async fn waiting(&self, sql: &str) -> Change {
        let change = self.propose(sql).await;
        assert_eq!(change.status, Status::Waiting, "{}", change.message);
        change
    }

    async fn blocked(&self, sql: &str, why: &str) {
        let change = self.propose(sql).await;
        assert_eq!(change.status, Status::Blocked, "{sql}");
        assert!(change.message.contains(why), "{sql}: {}", change.message);
    }
}

#[tokio::test]
async fn t01_t02_preview_and_reject_leave_the_database_alone() {
    let shop = Shop::new().await;
    let before = shop.everything();
    let change = shop.waiting(DELETE_INACTIVE).await;
    assert_eq!(
        change.summary,
        "25 rows will be deleted from customers. 12 rows will also be deleted from orders."
    );
    assert_eq!(shop.everything(), before);
    assert_eq!(fs::read_dir(shop.copies()).unwrap().count(), 0);

    assert_eq!(
        shop.engine.reject(&change.id).unwrap().status,
        Status::Rejected
    );
    assert!(shop.engine.approve(&change.id, false).await.is_err());
    assert_eq!(shop.everything(), before);
}

#[tokio::test]
async fn t03_t04_approve_applies_exactly_once() {
    let shop = Shop::new().await;
    let change = shop
        .waiting("UPDATE customers SET active = active + 1 WHERE id <= 3")
        .await;
    let (a, b) = tokio::join!(
        shop.engine.approve(&change.id, false),
        shop.engine.approve(&change.id, false)
    );
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(), 1);
    assert_eq!(
        shop.engine.change(&change.id).unwrap().status,
        Status::Applied
    );
    let total: i64 = shop
        .db()
        .query_row("SELECT sum(active) FROM customers WHERE id <= 3", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(total, 6);
}

#[tokio::test]
async fn t05_any_change_after_the_preview_is_a_conflict() {
    for edit in [
        "UPDATE customers SET name = 'New name' WHERE id = 4", // a target row
        "UPDATE customers SET active = 0 WHERE id = 1",        // one more match
        "INSERT INTO orders (total, customer_id) VALUES (9, 4)", // a new linked row
        "UPDATE orders SET total = 51 WHERE customer_id = 8",  // a linked row
    ] {
        let shop = Shop::new().await;
        let change = shop.waiting(DELETE_INACTIVE).await;
        shop.db().execute_batch(edit).unwrap();
        let edited = shop.everything();
        let result = shop.engine.approve(&change.id, false).await.unwrap();
        assert_eq!(result.status, Status::Conflict, "{edit}");
        assert_eq!(shop.everything(), edited, "{edit}");
    }
}

#[tokio::test]
async fn t05_unrelated_edits_do_not_conflict() {
    let shop = Shop::new().await;
    let change = shop.waiting(DELETE_INACTIVE).await;
    shop.db()
        .execute_batch("UPDATE customers SET name = 'x' WHERE id = 1")
        .unwrap();
    assert_eq!(
        shop.engine.approve(&change.id, false).await.unwrap().status,
        Status::Applied
    );
}

#[tokio::test]
async fn t06_approvals_expire() {
    let shop = Shop::with(include_str!("shop.sql"), Duration::from_millis(50)).await;
    let before = shop.everything();
    let change = shop.waiting(DELETE_INACTIVE).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(shop.engine.approve(&change.id, false).await.is_err());
    assert_eq!(
        shop.engine.change(&change.id).unwrap().status,
        Status::Expired
    );
    assert_eq!(shop.everything(), before);
}

#[tokio::test]
async fn t07_a_different_statement_needs_its_own_approval() {
    let shop = Shop::new().await;
    let first = shop.waiting("DELETE FROM customers WHERE id = 4").await;
    let second = shop.waiting("DELETE FROM customers WHERE id = 8").await;
    shop.engine.approve(&first.id, false).await.unwrap();
    assert_eq!(
        shop.engine.change(&second.id).unwrap().status,
        Status::Waiting
    );
    assert_eq!(shop.dump("customers").len(), 99);
}

#[tokio::test]
async fn t08_to_t11_unsafe_statements_and_tables_are_blocked() {
    let shop = Shop::with(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, x);
         CREATE TABLE no_key (x);
         INSERT INTO a VALUES (1, 1); INSERT INTO no_key VALUES (1);
         CREATE TABLE parent (id INTEGER PRIMARY KEY);
         CREATE TABLE child (id INTEGER PRIMARY KEY, p REFERENCES parent(id) ON DELETE CASCADE);
         INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1, 1);
         CREATE TRIGGER hidden AFTER DELETE ON child BEGIN DELETE FROM a; END;
         CREATE VIEW v AS SELECT * FROM a;",
        Duration::from_secs(300),
    )
    .await;
    shop.blocked("DELETE FROM a; DELETE FROM a", "one statement")
        .await;
    shop.blocked("VACUUM", "not supported in a migration").await;
    shop.blocked("DELETE FROM no_key", "no primary key").await;
    shop.blocked("DELETE FROM child", "trigger").await;
    shop.blocked("DELETE FROM parent", "trigger").await; // only through the link
    shop.blocked("DELETE FROM v", "no normal table").await;
    shop.blocked("DELETE FROM missing", "no normal table").await;
    shop.blocked("DELETE FROM a WHERE id = 99", "not change any")
        .await;
    assert_eq!(shop.dump("a").len(), 1);
}

#[tokio::test]
async fn t12_an_unknown_result_is_settled_from_the_real_rows() {
    // Saved, but the app closed before writing that down.
    let shop = Shop::new().await;
    let change = shop.waiting(DELETE_INACTIVE).await;
    shop.engine.approve(&change.id, false).await.unwrap();
    let history = Db::open(shop.dir.path().join("dbguard.db")).unwrap();
    let crash = || {
        history
            .execute("UPDATE changes SET status = 'APPLYING'", [])
            .unwrap()
    };
    crash();
    let engine = Shop::engine(&shop.dir, shop.secrets.clone(), Duration::from_secs(300));
    assert_eq!(engine.change(&change.id).unwrap().status, Status::Unknown);
    assert!(engine.approve(&change.id, false).await.is_err());
    assert_eq!(
        engine.resolve_unknown(&change.id).await.unwrap().status,
        Status::Applied
    );

    // The same crash, but the change never reached the database.
    engine.undo(&change.id).await.unwrap();
    history
        .execute("UPDATE changes SET undo_started = 0", [])
        .unwrap();
    crash();
    let engine = Shop::engine(&shop.dir, shop.secrets.clone(), Duration::from_secs(300));
    assert_eq!(
        engine.resolve_unknown(&change.id).await.unwrap().status,
        Status::Failed
    );
}

#[tokio::test]
async fn t13_leftover_copies_are_removed_at_start() {
    let shop = Shop::new().await;
    let left = shop.copies().join("dbguard-copy-crashed");
    let other = shop.copies().join("something-else");
    fs::create_dir_all(&left).unwrap();
    fs::create_dir_all(&other).unwrap();
    fs::write(left.join("copy.db"), "data").unwrap();
    assert!(shop.engine.remove_leftovers().await.unwrap().is_empty());
    assert!(!left.exists());
    assert!(other.exists());
}

#[tokio::test]
async fn t14_undo_restores_deleted_updated_and_inserted_rows() {
    for sql in [
        DELETE_INACTIVE,
        "UPDATE customers SET id = id + 1000, name = NULL WHERE id = 1",
        "UPDATE customers SET id = id + 1 WHERE id = 100",
        "INSERT INTO customers (id, name, active) VALUES (500, 'New', 1), (501, 'Two', 1)",
    ] {
        let shop = Shop::new().await;
        let before = shop.everything();
        let change = shop.waiting(sql).await;
        let done = shop.engine.approve(&change.id, false).await.unwrap();
        assert_eq!(done.status, Status::Applied, "{sql}: {}", done.message);
        assert_ne!(shop.everything(), before, "{sql}");
        assert_eq!(
            shop.engine.undo(&change.id).await.unwrap().status,
            Status::Undone,
            "{sql}"
        );
        assert_eq!(shop.everything(), before, "{sql}");
        assert!(shop.engine.undo(&change.id).await.is_err());
    }
}

#[tokio::test]
async fn t15_undo_never_overwrites_newer_edits() {
    for (sql, edit) in [
        (
            "UPDATE customers SET name = 'a' WHERE id = 1",
            "UPDATE customers SET name = 'A' WHERE id = 1",
        ),
        (
            "UPDATE customers SET name = 'a' WHERE id = 1",
            "DELETE FROM customers WHERE id = 1",
        ),
        (
            DELETE_INACTIVE,
            "INSERT INTO customers VALUES (4, 'Someone new', 1)",
        ),
        (
            "INSERT INTO customers VALUES (500, 'New', 1)",
            "INSERT INTO orders VALUES (99, 5, 500)",
        ),
    ] {
        let shop = Shop::new().await;
        let change = shop.waiting(sql).await;
        shop.engine.approve(&change.id, false).await.unwrap();
        shop.db().execute_batch(edit).unwrap();
        let edited = shop.everything();
        let error = shop.engine.undo(&change.id).await.unwrap_err();
        assert!(matches!(error, Error::Conflict(_)), "{edit}: {error}");
        assert_eq!(shop.everything(), edited, "{edit}");
        assert_eq!(
            shop.engine.change(&change.id).unwrap().status,
            Status::Applied
        );
    }
}

#[tokio::test]
async fn t17_every_kind_of_value_survives_delete_and_undo() {
    let shop = Shop::with(
        "CREATE TABLE \"odd \"\"name\" (
           id TEXT PRIMARY KEY COLLATE NOCASE, v, \"select\", g AS (v || '!'),
           made TEXT DEFAULT CURRENT_TIMESTAMP) WITHOUT ROWID;
         INSERT INTO \"odd \"\"name\" (id, v, \"select\") VALUES
           ('a', NULL, 9223372036854775807), ('b', 0.1, -0.0), ('c', 1.0, 1), ('d', 'héllo 🦀', x'00ff'),
           ('e', '2026-12-26', 1e300), ('f', '', 9e999);",
        Duration::from_secs(300),
    )
    .await;
    let table = "\"odd \"\"name\"";
    let before = shop.dump(table);
    let change = shop.waiting(&format!("DELETE FROM {table}")).await;
    let done = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    assert_eq!(shop.dump(table).len(), 0);
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!(shop.dump(table), before);
}

#[tokio::test]
async fn times_set_by_the_clock_do_not_cause_a_false_conflict() {
    let shop = Shop::with(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, x, made TEXT DEFAULT (strftime('%f', 'now')));
         INSERT INTO t VALUES (1, 1, 'old');",
        Duration::from_secs(300),
    )
    .await;
    for sql in [
        "INSERT INTO t (x) VALUES (2)",
        "UPDATE t SET x = 5, made = strftime('%f', 'now') WHERE id = 1",
    ] {
        let change = shop.waiting(sql).await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        let done = shop.engine.approve(&change.id, false).await.unwrap();
        assert_eq!(done.status, Status::Applied, "{sql}: {}", done.message);
        shop.engine.undo(&change.id).await.unwrap();
    }
    assert_eq!(shop.dump("t").len(), 1);
}

#[tokio::test]
async fn self_links_and_deep_links_are_measured() {
    let shop = Shop::with(
        "CREATE TABLE staff (id INTEGER PRIMARY KEY, boss REFERENCES staff(id) ON DELETE CASCADE);
         CREATE TABLE badge (id INTEGER PRIMARY KEY, s REFERENCES staff(id) ON DELETE SET NULL);
         INSERT INTO staff VALUES (1, NULL), (2, 1), (3, 2), (4, NULL);
         INSERT INTO badge VALUES (1, 3), (2, 4);",
        Duration::from_secs(300),
    )
    .await;
    let before = (shop.dump("staff"), shop.dump("badge"));
    let change = shop.waiting("DELETE FROM staff WHERE id = 1").await;
    assert_eq!(
        change.summary,
        "3 rows will be deleted from staff. 1 row will also be changed in badge."
    );
    shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(shop.dump("staff").len(), 1);
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!((shop.dump("staff"), shop.dump("badge")), before);
}

#[tokio::test]
async fn reads_are_off_until_the_user_allows_them() {
    let shop = Shop::new().await;
    let sql = "SELECT * FROM customers";
    assert!(shop.engine.propose("shop", sql, "test", "").await.is_err());
    let id = shop.engine.connections().unwrap()[0].id.clone();
    shop.engine.set_allow_reads(&id, true).unwrap();
    let Proposal::Rows(rows) = shop.engine.propose("shop", sql, "test", "").await.unwrap() else {
        panic!("expected rows");
    };
    assert_eq!((rows.rows.len(), rows.truncated), (100, false));
}

#[tokio::test]
async fn a_locked_database_fails_without_changes() {
    let shop = Shop::new().await;
    let change = shop.waiting(DELETE_INACTIVE).await;
    let other = shop.db();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let result = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(result.status, Status::Failed);
    assert!(
        result.message.contains("Another program"),
        "{}",
        result.message
    );
    other.execute_batch("ROLLBACK").unwrap();
    assert_eq!(shop.dump("customers").len(), 100);
}

#[tokio::test]
async fn a_wrong_path_does_not_create_a_file() {
    let shop = Shop::new().await;
    let path = shop.dir.path().join("missing.db");
    let connection = Connection {
        id: String::new(),
        name: "missing".into(),
        kind: DatabaseKind::Sqlite,
        target: Target {
            path: path.to_string_lossy().into(),
            ..Target::default()
        },
        allow_reads: false,
        allow_structure: true,
        environment: None,
        rules: Default::default(),
    };
    assert!(
        shop.engine
            .add_connection(connection, Login::default())
            .await
            .is_err()
    );
    assert!(!path.exists());
}
