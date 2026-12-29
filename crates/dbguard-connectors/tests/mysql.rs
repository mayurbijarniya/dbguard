//! The whole safety list, run on real MySQL and MariaDB
//! servers. Each test starts its own private server and deletes it afterwards.

mod common;

use std::{fs, sync::Arc, time::Duration};

use common::MemorySecrets;
use dbguard_connectors::{
    Connectors,
    mysql::{Flavor, LocalServer},
};
use dbguard_core::{
    Error,
    connector::Login,
    engine::{Engine, Proposal},
    model::{Change, Connection, DatabaseKind, Status},
    store::Store,
};
use mysql_async::{Conn, OptsBuilder, prelude::Queryable};
use tempfile::TempDir;
use tokio::sync::Mutex;

const DELETE_INACTIVE: &str = "DELETE FROM customers WHERE active = 0";
const SHOP: &str = "
    CREATE TABLE customers (id int PRIMARY KEY, name varchar(50), active bool NOT NULL);
    CREATE TABLE orders (id int AUTO_INCREMENT PRIMARY KEY, total decimal(10,2),
      customer_id int, FOREIGN KEY (customer_id) REFERENCES customers (id) ON DELETE CASCADE);
    INSERT INTO customers WITH RECURSIVE n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 100)
      SELECT i, concat('Customer ', i), i % 4 <> 0 FROM n;
    INSERT INTO orders (total, customer_id) SELECT 50, id FROM customers WHERE id % 8 = 0";

struct Shop {
    db: Mutex<Conn>,
    engine: Engine,
    dir: TempDir,
    _server: LocalServer,
}

impl Shop {
    async fn new(flavor: Flavor, sql: &str) -> Self {
        Self::on(LocalServer::start_in, flavor, sql).await
    }

    async fn on(
        start: fn(Flavor, TempDir) -> dbguard_core::Result<LocalServer>,
        flavor: Flavor,
        sql: &str,
    ) -> Self {
        let folder = TempDir::new().unwrap();
        let server = tokio::task::spawn_blocking(move || start(flavor, folder))
            .await
            .unwrap()
            .unwrap();
        let target = server.target("shop");
        let options = OptsBuilder::default()
            .user(Some("root"))
            .socket(Some(&target.host));
        let mut db = Conn::new(options).await.unwrap();
        db.query_drop(
            "CREATE DATABASE shop CHARACTER SET utf8mb4; USE shop; SET time_zone = '+00:00'",
        )
        .await
        .unwrap();
        db.query_drop(sql).await.unwrap();
        let dir = TempDir::new().unwrap();
        let engine = Engine::new(
            Store::open(&dir.path().join("dbguard.db")).unwrap(),
            Arc::new(Connectors {
                copies: dir.path().join("copies"),
                apis: Default::default(),
            }),
            Arc::new(MemorySecrets::default()),
            Some(Duration::from_secs(300)),
        )
        .unwrap();
        let kind = match flavor {
            Flavor::Mysql => DatabaseKind::Mysql,
            Flavor::Mariadb => DatabaseKind::Mariadb,
        };
        let connection = Connection {
            id: String::new(),
            name: "shop".into(),
            kind,
            target,
            allow_reads: true,
            allow_structure: true,
            environment: None,
            rules: Default::default(),
        };
        engine
            .add_connection(connection, Login::default())
            .await
            .unwrap();
        Self {
            db: Mutex::new(db),
            engine,
            dir,
            _server: server,
        }
    }

    async fn run(&self, sql: &str) {
        self.db.lock().await.query_drop(sql).await.unwrap();
    }

    async fn dump(&self, table: &str) -> Vec<String> {
        let sql = format!("SELECT * FROM {table} ORDER BY 1");
        let rows: Vec<mysql_async::Row> = self.db.lock().await.query(sql).await.unwrap();
        rows.into_iter()
            .map(|r| format!("{:?}", r.unwrap()))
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

async fn preview_reject_apply_once_and_undo(flavor: Flavor) {
    let shop = Shop::new(flavor, SHOP).await;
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

    for edit in [
        "UPDATE customers SET name = 'New name' WHERE id = 4",
        "UPDATE customers SET active = 0 WHERE id = 1",
        "INSERT INTO orders (total, customer_id) VALUES (9, 4)",
        "UPDATE orders SET total = 51 WHERE customer_id = 8",
    ] {
        let change = shop.waiting(DELETE_INACTIVE).await;
        shop.run(edit).await;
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
}

async fn unsafe_statements_and_tables_are_blocked(flavor: Flavor) {
    let shop = Shop::new(
        flavor,
        "CREATE TABLE a (id int PRIMARY KEY, x int); INSERT INTO a VALUES (1, 1);
         CREATE TABLE no_key (x int); INSERT INTO no_key VALUES (1);
         CREATE TABLE parent (id int PRIMARY KEY); INSERT INTO parent VALUES (1);
         CREATE TABLE child (id int PRIMARY KEY, p int,
           FOREIGN KEY (p) REFERENCES parent (id) ON DELETE CASCADE);
         INSERT INTO child VALUES (1, 1);
         CREATE TRIGGER hidden AFTER DELETE ON child FOR EACH ROW DELETE FROM a;
         CREATE TABLE old_engine (id int PRIMARY KEY) ENGINE = MyISAM;
         INSERT INTO old_engine VALUES (1);
         CREATE VIEW v AS SELECT * FROM a",
    )
    .await;
    shop.blocked("DELETE FROM a; DELETE FROM a", "one statement")
        .await;
    shop.blocked(
        "GRANT SELECT ON a TO nobody",
        "not supported in a migration",
    )
    .await;
    shop.blocked("UPDATE a SET x = sleep(1)", "not on the allowed list")
        .await;
    shop.blocked("DELETE FROM no_key", "no primary key").await;
    shop.blocked("DELETE FROM child", "trigger").await;
    shop.blocked("DELETE FROM parent", "trigger").await;
    shop.blocked("DELETE FROM old_engine", "cannot roll back")
        .await;
    shop.blocked("DELETE FROM v", "no normal table").await;
    shop.blocked("DELETE FROM mysql.user", "Only tables in shop")
        .await;
    shop.blocked("UPDATE a SET id = 5", "identifies the row")
        .await;
    shop.blocked("DELETE FROM a WHERE id = 99", "not change any")
        .await;
    assert_eq!(shop.dump("a").await.len(), 1);
}

async fn undo_never_overwrites_newer_edits(flavor: Flavor) {
    let shop = Shop::new(flavor, SHOP).await;
    for (sql, edit) in [
        (
            "UPDATE customers SET name = 'a' WHERE id = 1",
            "UPDATE customers SET name = 'A' WHERE id = 1",
        ),
        (
            "DELETE FROM customers WHERE id = 4",
            "INSERT INTO customers VALUES (4, 'Someone', 1)",
        ),
        (
            "INSERT INTO customers VALUES (500, 'New', 1)",
            "INSERT INTO orders (total, customer_id) VALUES (5, 500)",
        ),
    ] {
        let change = shop.applied(sql).await;
        shop.run(edit).await;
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

async fn values_links_and_defaults_survive_apply_and_undo(flavor: Flavor) {
    let shop = Shop::new(
        flavor,
        "CREATE TABLE `odd ``name` (id bigint unsigned AUTO_INCREMENT PRIMARY KEY,
           n decimal(20,2), f float, d double, t text, b blob, j json, dt datetime(6),
           ts timestamp(6) NOT NULL DEFAULT current_timestamp(6) ON UPDATE current_timestamp(6),
           e enum('ok','bad'), bits bit(10), y year, tm time,
           twice decimal(21,2) GENERATED ALWAYS AS (n * 2) STORED);
         INSERT INTO `odd ``name` (id, n, f, d, t, b, j, dt, ts, e, bits, y, tm) VALUES
           (18446744073709551000, 0.10, 0.1, 0.1, 'héllo 🦀 \\\\ \\'', x'00ff', '{\"a\": [1, null]}',
            '2026-12-26 10:00:00.123456', '2026-01-01 00:00:00', 'ok', b'1010', 2026, '-10:00:00'),
           (2, NULL, 1e30, 1e-300, '', NULL, NULL, NULL, '2026-01-01 00:00:00', NULL, NULL, NULL, NULL);
         ALTER TABLE `odd ``name` AUTO_INCREMENT = 18446744073709551100;
         CREATE TABLE staff (id int PRIMARY KEY, boss int,
           FOREIGN KEY (boss) REFERENCES staff (id) ON DELETE CASCADE);
         CREATE TABLE badge (id int PRIMARY KEY, s int,
           FOREIGN KEY (s) REFERENCES staff (id) ON DELETE SET NULL);
         INSERT INTO staff VALUES (1, NULL), (2, 1), (3, 2), (4, NULL);
         INSERT INTO badge VALUES (1, 3), (2, 4)",
    )
    .await;
    let odd = "`odd ``name`";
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
            "2 rows will be deleted from odd `name.",
        ),
        (
            format!("INSERT INTO {odd} (n) VALUES (5), (6)"),
            "2 rows will be added to odd `name.",
        ),
        (
            format!("UPDATE {odd} AS q SET q.n = q.n + 1 WHERE q.n IS NOT NULL"),
            "1 row will be changed in odd `name.",
        ),
        (
            "DELETE FROM shop.staff WHERE id = 1".to_owned(),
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

async fn hidden_triggers_and_crashes_are_handled(flavor: Flavor) {
    let shop = Shop::new(flavor, SHOP).await;
    shop.run("CREATE USER weak IDENTIFIED BY ''; GRANT SELECT, DELETE ON shop.* TO weak")
        .await;
    let mut connection = shop.engine.connections().unwrap()[0].clone();
    connection.name = "weak".into();
    connection.target.user = "weak".into();
    // MariaDB has an anonymous local user that can take the place of `weak`.
    if shop
        .engine
        .add_connection(connection, Login::default())
        .await
        .is_ok()
    {
        let Proposal::Change(change) = shop
            .engine
            .propose("weak", DELETE_INACTIVE, "test", "")
            .await
            .unwrap()
        else {
            panic!("expected a change");
        };
        assert_eq!(change.status, Status::Blocked);
        assert!(
            change.message.contains("TRIGGER permission"),
            "{}",
            change.message
        );
    }

    let copies = shop.dir.path().join("copies");
    fs::create_dir_all(&copies).unwrap();
    let folder = TempDir::with_prefix_in("dbguard-copy-", &copies).unwrap();
    let left = folder.path().to_owned();
    let crashed = tokio::task::spawn_blocking(move || LocalServer::start_in(flavor, folder))
        .await
        .unwrap()
        .unwrap();
    let socket = crashed.target("").host;
    std::mem::forget(crashed);
    assert!(shop.engine.remove_leftovers().await.unwrap().is_empty());
    assert!(!left.exists());
    assert!(!std::path::Path::new(&socket).exists());
}

async fn links_in_a_circle_are_measured_and_undone(flavor: Flavor) {
    let shop = Shop::new(flavor, SHOP).await;
    shop.run(
        "CREATE TABLE a (id int PRIMARY KEY, c_id int);
         CREATE TABLE b (id int PRIMARY KEY, a_id int,
           FOREIGN KEY (a_id) REFERENCES a (id) ON DELETE CASCADE);
         CREATE TABLE c (id int PRIMARY KEY, b_id int,
           FOREIGN KEY (b_id) REFERENCES b (id) ON DELETE CASCADE);
         ALTER TABLE a ADD FOREIGN KEY (c_id) REFERENCES c (id) ON DELETE CASCADE;
         INSERT INTO a VALUES (1, NULL), (2, NULL); INSERT INTO b VALUES (1, 1), (2, 2);
         INSERT INTO c VALUES (1, 1), (2, 2); UPDATE a SET c_id = id",
    )
    .await;
    let all = async || {
        [
            shop.dump("a").await,
            shop.dump("b").await,
            shop.dump("c").await,
        ]
    };
    let before = all().await;
    let change = shop.applied("DELETE FROM a WHERE id = 1").await;
    let tables = change.applied.as_ref().unwrap().tables.iter();
    assert_eq!(tables.map(|t| t.counts().2).sum::<usize>(), 3);
    assert_eq!(shop.dump("c").await.len(), 1);
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!(all().await, before);
}

/// Links over four tables, the last one empty. MySQL 26.10 leaves one of the two rows in `c` when it
/// follows the links in its new way, and none in the older way.
const FOUR_TABLES: &str = "
    CREATE TABLE a (id int PRIMARY KEY, v int);
    CREATE TABLE b (id int PRIMARY KEY, a_id int, v int,
      FOREIGN KEY (a_id) REFERENCES a (id) ON DELETE CASCADE);
    CREATE TABLE c (id int PRIMARY KEY, b_id int, v int,
      FOREIGN KEY (b_id) REFERENCES b (id) ON DELETE CASCADE);
    CREATE TABLE d (id int PRIMARY KEY, c_id int,
      FOREIGN KEY (c_id) REFERENCES c (id) ON DELETE CASCADE);
    INSERT INTO a VALUES (3, 1); INSERT INTO b VALUES (18, 3, 1), (30, 3, 1);
    INSERT INTO c VALUES (25, 30, 1), (26, 18, 1)";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_copy_follows_links_like_the_original() {
    for older in [false, true] {
        let start = match older {
            true => LocalServer::start_with_older_links,
            false => LocalServer::start_in,
        };
        let shop = Shop::on(start, Flavor::Mysql, FOUR_TABLES).await;
        let before = [shop.dump("b").await, shop.dump("c").await];
        // This would be refused if the copy had done something else.
        let change = shop.applied("DELETE FROM a WHERE id = 3").await;
        let preview = change.preview.unwrap();
        let shown = preview.tables.iter().find(|t| t.table == "c");
        let gone = 2 - shop.dump("c").await.len();
        assert_eq!(shown.map_or(0, |t| t.rows.len()), gone);
        if older {
            assert_eq!(gone, 2);
        }
        // The user is told about each row that the server leaves behind.
        match 2 - gone {
            0 => assert!(preview.impacts.is_empty(), "{:?}", preview.impacts),
            left => assert!(preview.impacts[0].starts_with(&format!("{left} row"))),
        }
        println!("older: {older}, {:?}", preview.impacts);
        shop.engine.undo(&change.id).await.unwrap();
        assert_eq!([shop.dump("b").await, shop.dump("c").await], before);
    }
}

/// The first seconds of a preview, before there is a server that could be asked
/// to stop. MySQL's own program for this never ends when its folder is gone.
async fn a_crash_while_the_copy_is_set_up_leaves_nothing(flavor: Flavor) {
    let shop = Shop::new(flavor, SHOP).await;
    let copies = shop.dir.path().join("copies");
    fs::create_dir_all(&copies).unwrap();
    for wait in [100, 400, 900] {
        let folder = TempDir::with_prefix_in("dbguard-copy-", &copies).unwrap();
        let left = folder.path().to_owned();
        let work = tokio::task::spawn_blocking(move || LocalServer::start_in(flavor, folder));
        tokio::time::sleep(Duration::from_millis(wait)).await;
        let problems = shop.engine.remove_leftovers().await.unwrap();
        assert!(problems.is_empty(), "after {wait} ms: {problems:?}");
        #[cfg(unix)]
        {
            let list = std::process::Command::new("ps")
                .args(["-axww", "-o", "command="])
                .output()
                .unwrap();
            let list = String::from_utf8_lossy(&list.stdout).into_owned();
            let name = left.file_name().unwrap().to_string_lossy().into_owned();
            let running = list.lines().find(|line| line.contains(&name));
            assert_eq!(running, None, "after {wait} ms");
        }
        let ended = tokio::time::timeout(Duration::from_secs(5), work).await;
        assert!(ended.is_ok(), "it still runs, after {wait} ms");
        assert!(!left.exists(), "after {wait} ms");
    }
}

macro_rules! on_both {
    ($($name:ident),+ $(,)?) => {
        mod mysql { $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() { super::$name(super::Flavor::Mysql).await; })+ }
        mod mariadb { $(#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn $name() { super::$name(super::Flavor::Mariadb).await; })+ }
    };
}
on_both!(
    preview_reject_apply_once_and_undo,
    unsafe_statements_and_tables_are_blocked,
    undo_never_overwrites_newer_edits,
    values_links_and_defaults_survive_apply_and_undo,
    hidden_triggers_and_crashes_are_handled,
    a_crash_while_the_copy_is_set_up_leaves_nothing,
    links_in_a_circle_are_measured_and_undone,
);
