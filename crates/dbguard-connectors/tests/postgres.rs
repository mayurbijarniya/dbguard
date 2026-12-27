//! The whole safety list, run on a real PostgreSQL server.
//! Each test starts its own private server and deletes it afterwards.

mod common;

use std::{fs, sync::Arc, time::Duration};

use common::MemorySecrets;
use dbguard_connectors::{Connectors, postgres::LocalServer};
use dbguard_core::{
    Error,
    connector::Login,
    engine::{Engine, Proposal},
    model::{Change, Connection, DatabaseKind, Status},
    store::Store,
};
use tempfile::TempDir;
use tokio_postgres::{Client, NoTls, SimpleQueryMessage};

const DELETE_INACTIVE: &str = "DELETE FROM customers WHERE NOT active";
const SHOP: &str = "
    CREATE TABLE customers (id int PRIMARY KEY, name text, active bool NOT NULL);
    CREATE TABLE orders (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, total numeric(10,2),
      customer_id int REFERENCES customers ON DELETE CASCADE);
    INSERT INTO customers SELECT i, 'Customer ' || i, i % 4 <> 0 FROM generate_series(1, 100) i;
    INSERT INTO orders (total, customer_id) SELECT 50, id FROM customers WHERE id % 8 = 0;";

struct Shop {
    db: Client,
    engine: Engine,
    dir: TempDir,
    _server: LocalServer,
}

impl Shop {
    async fn new(sql: &str) -> Self {
        let folder = TempDir::new().unwrap();
        let server = tokio::task::spawn_blocking(|| LocalServer::start_in(folder))
            .await
            .unwrap()
            .unwrap();
        let target = server.target("postgres");
        let (db, connection) =
            tokio_postgres::connect(&format!("host={} user=postgres", target.host), NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        db.batch_execute(sql).await.unwrap();
        let dir = TempDir::new().unwrap();
        let engine = Self::engine(&dir);
        let connection = Connection {
            id: String::new(),
            name: "shop".into(),
            kind: DatabaseKind::Postgres,
            target,
            allow_reads: true,
            allow_structure: true,
            environment: None,
            rules: Default::default(),
        };
        engine
            .add_connection(
                connection,
                Login {
                    password: Some("pass-word-123".into()),
                    token: None,
                },
            )
            .await
            .unwrap();
        Self {
            db,
            engine,
            dir,
            _server: server,
        }
    }

    fn engine(dir: &TempDir) -> Engine {
        Engine::new(
            Store::open(&dir.path().join("dbguard.db")).unwrap(),
            Arc::new(Connectors {
                copies: dir.path().join("copies"),
                apis: Default::default(),
            }),
            Arc::new(MemorySecrets::default()),
            Some(Duration::from_secs(300)),
        )
        .unwrap()
    }

    async fn dump(&self, table: &str) -> Vec<String> {
        let sql = format!("SELECT whole_row::text FROM {table} whole_row ORDER BY 1");
        let rows = self.db.simple_query(&sql).await.unwrap();
        rows.into_iter()
            .filter_map(|m| match m {
                SimpleQueryMessage::Row(r) => r.get(0).map(str::to_owned),
                _ => None,
            })
            .collect()
    }

    async fn everything(&self) -> [Vec<String>; 2] {
        [self.dump("customers").await, self.dump("orders").await]
    }

    async fn propose(&self, sql: &str) -> Change {
        match self.engine.propose("shop", sql, "test", "").await.unwrap() {
            Proposal::Change(change) => *change,
            Proposal::Rows(_) => panic!("expected a change"),
        }
    }

    async fn waiting(&self, sql: &str) -> Change {
        let change = self.propose(sql).await;
        assert_eq!(change.status, Status::Waiting, "{sql}: {}", change.message);
        change
    }

    async fn applied(&self, sql: &str) -> Change {
        let id = self.waiting(sql).await.id;
        let change = self.engine.approve(&id, false).await.unwrap();
        assert_eq!(change.status, Status::Applied, "{sql}: {}", change.message);
        change
    }

    async fn blocked(&self, sql: &str, why: &str) {
        let change = self.propose(sql).await;
        assert_eq!(change.status, Status::Blocked, "{sql}");
        assert!(change.message.contains(why), "{sql}: {}", change.message);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn preview_reject_apply_once_and_undo() {
    let shop = Shop::new(SHOP).await;
    let before = shop.everything().await;
    let change = shop.waiting(DELETE_INACTIVE).await;
    assert_eq!(
        change.summary,
        "25 rows will be deleted from customers. 12 rows will also be deleted from orders."
    );
    assert_eq!(shop.everything().await, before);
    assert_eq!(
        fs::read_dir(shop.dir.path().join("copies"))
            .unwrap()
            .count(),
        0
    );
    shop.engine.reject(&change.id).unwrap();
    assert!(shop.engine.approve(&change.id, false).await.is_err());
    assert_eq!(shop.everything().await, before);

    let change = shop.waiting(DELETE_INACTIVE).await;
    let (a, b) = tokio::join!(
        shop.engine.approve(&change.id, false),
        shop.engine.approve(&change.id, false)
    );
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(), 1);
    assert_eq!(shop.dump("customers").await.len(), 75);
    assert_eq!(shop.dump("orders").await.len(), 0);
    assert_eq!(
        shop.engine.undo(&change.id).await.unwrap().status,
        Status::Undone
    );
    assert_eq!(shop.everything().await, before);

    // Test 16: the password is in none of DBGuard's files.
    for file in fs::read_dir(shop.dir.path()).unwrap().flatten() {
        if file.path().is_file() {
            let bytes = fs::read(file.path()).unwrap();
            assert!(
                !bytes.windows(13).any(|w| w == b"pass-word-123"),
                "{:?}",
                file.path()
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edits_after_the_preview_are_conflicts() {
    let shop = Shop::new(SHOP).await;
    for edit in [
        "UPDATE customers SET name = 'New name' WHERE id = 4",
        "UPDATE customers SET active = false WHERE id = 1",
        "INSERT INTO orders (total, customer_id) VALUES (9, 4)",
        "UPDATE orders SET total = 51 WHERE customer_id = 8",
    ] {
        let change = shop.waiting(DELETE_INACTIVE).await;
        shop.db.batch_execute(edit).await.unwrap();
        let edited = shop.everything().await;
        let result = shop.engine.approve(&change.id, false).await.unwrap();
        assert_eq!(
            result.status,
            Status::Conflict,
            "{edit}: {}",
            result.message
        );
        assert_eq!(shop.everything().await, edited, "{edit}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsafe_statements_and_tables_are_blocked() {
    let shop = Shop::new(
        "CREATE TABLE a (id int PRIMARY KEY, x int); INSERT INTO a VALUES (1, 1);
         CREATE TABLE no_key (x int); INSERT INTO no_key VALUES (1);
         CREATE TABLE parent (id int PRIMARY KEY); INSERT INTO parent VALUES (1);
         CREATE TABLE child (id int PRIMARY KEY, p int REFERENCES parent ON DELETE CASCADE);
         INSERT INTO child VALUES (1, 1);
         CREATE FUNCTION evil() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN DELETE FROM a; RETURN OLD; END $$;
         CREATE TRIGGER hidden AFTER DELETE ON child FOR EACH ROW EXECUTE FUNCTION evil();
         CREATE FUNCTION sneaky() RETURNS int LANGUAGE plpgsql AS
           $$ BEGIN DELETE FROM a; RETURN 1; END $$;
         CREATE TABLE d (id int PRIMARY KEY, x int DEFAULT sneaky());
         CREATE TABLE ruled (id int PRIMARY KEY);
         CREATE RULE r AS ON DELETE TO ruled DO ALSO DELETE FROM a;
         CREATE TABLE parts (id int PRIMARY KEY) PARTITION BY RANGE (id);
         CREATE VIEW v AS SELECT * FROM a;",
    )
    .await;
    shop.blocked("DELETE FROM a; DELETE FROM a", "one statement")
        .await;
    shop.blocked(
        "GRANT SELECT ON a TO public",
        "not supported in a migration",
    )
    .await;
    shop.blocked("UPDATE a SET x = sneaky()", "not on the allowed list")
        .await;
    shop.blocked("DELETE FROM no_key", "no primary key").await;
    shop.blocked("DELETE FROM child", "trigger").await;
    shop.blocked("DELETE FROM parent", "trigger").await;
    shop.blocked("INSERT INTO d (id) VALUES (1)", "sneaky")
        .await;
    shop.blocked("DELETE FROM ruled", "rule").await;
    shop.blocked("DELETE FROM parts", "partitioned").await;
    shop.blocked("DELETE FROM v", "no normal table").await;
    shop.blocked("UPDATE a SET id = 5", "identifies the row")
        .await;
    shop.blocked("DELETE FROM a WHERE id = 99", "not change any")
        .await;
    assert_eq!(shop.dump("a").await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn undo_never_overwrites_newer_edits() {
    let shop = Shop::new(SHOP).await;
    for (sql, edit) in [
        (
            "UPDATE customers SET name = 'a' WHERE id = 1",
            "UPDATE customers SET name = 'b' WHERE id = 1",
        ),
        (
            "DELETE FROM customers WHERE id = 4",
            "INSERT INTO customers VALUES (4, 'Someone', true)",
        ),
        (
            "INSERT INTO customers VALUES (500, 'New', true)",
            "INSERT INTO orders (total, customer_id) VALUES (5, 500)",
        ),
    ] {
        let change = shop.applied(sql).await;
        shop.db.batch_execute(edit).await.unwrap();
        let edited = shop.everything().await;
        let error = shop.engine.undo(&change.id).await.unwrap_err();
        assert!(matches!(error, Error::Conflict(_)), "{edit}: {error}");
        assert_eq!(shop.everything().await, edited, "{edit}");
        assert_eq!(
            shop.engine.change(&change.id).unwrap().status,
            Status::Applied
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn values_links_and_defaults_survive_apply_and_undo() {
    let shop = Shop::new(
        "CREATE SCHEMA \"Odd\";
         CREATE TYPE mood AS ENUM ('ok', 'bad');
         CREATE TABLE \"Odd\".\"T \"\"x\" (\"Id\" uuid PRIMARY KEY DEFAULT gen_random_uuid(),
           n numeric, f float8, t text, b bytea, j jsonb, a int[], ts timestamptz DEFAULT now(),
           m mood, twice numeric GENERATED ALWAYS AS (n * 2) STORED);
         INSERT INTO \"Odd\".\"T \"\"x\" (n, f, t, b, j, a, ts, m) VALUES
           (0.10, 0.1, 'héllo 🦀', '\\x00ff', '{\"a\": [1, null]}', '{1,NULL}', '2026-12-26 10:00+05:30', 'ok'),
           (NULL, 'NaN', '', NULL, NULL, NULL, 'infinity', NULL);
         CREATE TABLE staff (id int PRIMARY KEY, boss int REFERENCES staff ON DELETE CASCADE);
         CREATE TABLE badge (id int PRIMARY KEY, s int REFERENCES staff ON DELETE SET NULL);
         INSERT INTO staff VALUES (1, NULL), (2, 1), (3, 2), (4, NULL);
         INSERT INTO badge VALUES (1, 3), (2, 4);",
    )
    .await;
    let odd = "\"Odd\".\"T \"\"x\"";
    let everything = async || {
        [
            shop.dump(odd).await,
            shop.dump("staff").await,
            shop.dump("badge").await,
        ]
    };
    let before = everything().await;
    for (sql, summary) in [
        (
            format!("DELETE FROM {odd}"),
            "2 rows will be deleted from Odd.T \"x.",
        ),
        (
            format!("INSERT INTO {odd} (n) VALUES (5)"),
            "1 row will be added to Odd.T \"x.",
        ),
        (
            format!("UPDATE {odd} AS q SET n = q.n + 1, ts = now() WHERE q.n IS NOT NULL"),
            "1 row will be changed in Odd.T \"x.",
        ),
        (
            "DELETE FROM Staff WHERE id = 1".to_owned(),
            "3 rows will be deleted from staff. 1 row will also be changed in badge.",
        ),
    ] {
        let change = shop.applied(&sql).await;
        assert_eq!(change.summary, summary);
        assert_ne!(everything().await, before, "{sql}");
        shop.engine.undo(&change.id).await.unwrap();
        assert_eq!(everything().await, before, "{sql}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reads_are_read_only_and_a_crash_leaves_nothing_behind() {
    let shop = Shop::new(SHOP).await;
    let query = "SELECT id, name FROM customers ORDER BY id";
    let Proposal::Rows(rows) = shop
        .engine
        .propose("shop", query, "test", "")
        .await
        .unwrap()
    else {
        panic!("expected rows");
    };
    assert_eq!((rows.rows.len(), rows.truncated), (100, false));

    // A preview server left running by a crash is stopped and deleted.
    let copies = shop.dir.path().join("copies");
    fs::create_dir_all(&copies).unwrap();
    let folder = TempDir::with_prefix_in("dbguard-copy-", &copies).unwrap();
    let left = folder.path().to_owned();
    let crashed = tokio::task::spawn_blocking(|| LocalServer::start_in(folder))
        .await
        .unwrap()
        .unwrap();
    let target = crashed.target("postgres");
    std::mem::forget(crashed);
    assert!(shop.engine.remove_leftovers().await.unwrap().is_empty());
    assert!(!left.exists());
    assert!(!std::path::Path::new(&target.host).exists());
}

/// How many servers run from the folder with the copies.
fn servers(folder: &std::path::Path) -> usize {
    let list = std::process::Command::new("ps")
        .args(["-axo", "command"])
        .output();
    let list = String::from_utf8_lossy(&list.unwrap().stdout).into_owned();
    list.lines()
        .filter(|l| l.contains(folder.to_str().unwrap()))
        .count()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stopped_preview_leaves_no_server_and_no_copy() {
    let mut shop = Shop::new(SHOP).await;
    let before = shop.everything().await;
    let copies = shop.dir.path().join("copies");
    let engine = Arc::new(shop.engine);
    let given = engine.clone();
    // Long enough to be stopped while the copy is at work.
    let slow = "DELETE FROM customers WHERE id > (SELECT count(*) FROM customers a, customers b, \
                customers c, customers d, customers e, customers f)";
    let work = tokio::spawn(async move {
        let _ = given.propose_as("slow".into(), "shop", slow, "t", "").await;
    });
    for _ in 0..600 {
        if servers(&copies) > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(servers(&copies) > 0, "the copy is running");
    tokio::time::sleep(Duration::from_secs(1)).await;
    engine.stop_preview("slow").unwrap();
    work.await.unwrap();
    assert_eq!(engine.change("slow").unwrap().status, Status::Rejected);
    // What was at work ends by itself, and takes its files along.
    let folders = || std::fs::read_dir(&copies).map_or(0, |c| c.count());
    let started = std::time::Instant::now();
    while servers(&copies) + folders() > 0 {
        let waited = started.elapsed();
        assert!(waited < Duration::from_secs(30), "something stays");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("gone after {:?}", started.elapsed());
    shop.engine = Arc::into_inner(engine).unwrap();
    assert_eq!(shop.everything().await, before);
    shop.waiting("DELETE FROM customers WHERE id = 1").await;
}

#[tokio::test]
async fn links_in_a_circle_are_measured_and_undone() {
    let shop = Shop::new(SHOP).await;
    let sql = "CREATE TABLE a (id int PRIMARY KEY, c_id int);
         CREATE TABLE b (id int PRIMARY KEY, a_id int REFERENCES a ON DELETE CASCADE);
         CREATE TABLE c (id int PRIMARY KEY, b_id int REFERENCES b ON DELETE CASCADE);
         ALTER TABLE a ADD FOREIGN KEY (c_id) REFERENCES c ON DELETE CASCADE;
         INSERT INTO a VALUES (1, NULL), (2, NULL); INSERT INTO b VALUES (1, 1), (2, 2);
         INSERT INTO c VALUES (1, 1), (2, 2); UPDATE a SET c_id = id;";
    shop.db.batch_execute(sql).await.unwrap();
    let before = [
        shop.dump("a").await,
        shop.dump("b").await,
        shop.dump("c").await,
    ];
    let change = shop.applied("DELETE FROM a WHERE id = 1").await;
    let tables = change.applied.as_ref().unwrap().tables.iter();
    assert_eq!(tables.map(|t| t.counts().2).sum::<usize>(), 3);
    assert_eq!(shop.dump("c").await.len(), 1);
    shop.engine.undo(&change.id).await.unwrap();
    let after = [
        shop.dump("a").await,
        shop.dump("b").await,
        shop.dump("c").await,
    ];
    assert_eq!(after, before);
}
