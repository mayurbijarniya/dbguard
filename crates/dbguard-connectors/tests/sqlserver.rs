//! The whole safety list, run on a real SQL Server.
//!
//! SQL Server does not run on a Mac, so these tests need one in a container:
//!
//! ```text
//! container run -d --name dbguard-mssql -m 2g -p 127.0.0.1:14333:1433 \
//!   -e ACCEPT_EULA=1 -e MSSQL_SA_PASSWORD='Test-pass-123' \
//!   mcr.microsoft.com/azure-sql-edge:latest
//! cargo test -p dbguard-connectors --test sqlserver -- --ignored
//! ```

mod common;

use common::shop::{connection, engine, login, propose};
use dbguard_connectors::branches::Apis;
use dbguard_core::{
    Error,
    engine::{Engine, Proposal},
    model::{Change, DatabaseKind, Status, Target},
};
use tempfile::TempDir;
use tiberius::{AuthMethod, Client, Config, EncryptionLevel};
use tokio::{net::TcpStream, sync::Mutex};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

const PASSWORD: &str = "Test-pass-123";
const PORT: u16 = 14333;
const DELETE_INACTIVE: &str = "DELETE FROM customers WHERE active = 0";
const SHOP: &str = "
    CREATE TABLE customers (id int PRIMARY KEY, name nvarchar(50), active bit NOT NULL);
    CREATE TABLE orders (id int IDENTITY PRIMARY KEY, total decimal(10,2),
      customer_id int REFERENCES customers ON DELETE CASCADE);
    WITH n AS (SELECT 1 i UNION ALL SELECT i + 1 FROM n WHERE i < 100)
      INSERT INTO customers SELECT i, CONCAT('Customer ', i), IIF(i % 4 = 0, 0, 1) FROM n;
    INSERT INTO orders (total, customer_id) SELECT 50, id FROM customers WHERE id % 8 = 0;";

type Db = Client<Compat<TcpStream>>;

async fn connect(database: &str) -> Db {
    let mut config = Config::new();
    config.host("127.0.0.1");
    config.port(PORT);
    config.database(database);
    config.encryption(EncryptionLevel::NotSupported);
    config.authentication(AuthMethod::sql_server("sa", PASSWORD));
    let stream = TcpStream::connect(("127.0.0.1", PORT)).await.unwrap();
    Client::connect(config, stream.compat_write())
        .await
        .unwrap()
}

struct Shop {
    db: Mutex<Db>,
    engine: Engine,
    name: String,
    _dir: TempDir,
}

impl Shop {
    /// `name` keeps the tests' databases apart on the one server.
    async fn new(name: &str, sql: &str) -> Self {
        let name = format!("shop_{name}");
        let mut admin = connect("master").await;
        for sql in [
            format!("DROP DATABASE IF EXISTS {name}"),
            format!("CREATE DATABASE {name}"),
        ] {
            admin
                .simple_query(sql)
                .await
                .unwrap()
                .into_results()
                .await
                .unwrap();
        }
        let (engine, _dir) = Self::add(&name, "sa", PASSWORD).await;
        let shop = Self {
            db: Mutex::new(connect(&name).await),
            engine,
            _dir,
            name,
        };
        shop.run(sql).await;
        shop
    }

    async fn add(name: &str, user: &str, password: &str) -> (Engine, TempDir) {
        let dir = TempDir::new().unwrap();
        let engine = engine(&dir, Apis::default());
        let target = Target {
            host: "127.0.0.1".into(),
            port: PORT,
            database: name.into(),
            user: user.into(),
            ..Target::default()
        };
        engine
            .add_connection(
                connection(DatabaseKind::Sqlserver, target),
                login(Some(password), None),
            )
            .await
            .unwrap();
        (engine, dir)
    }

    async fn run(&self, sql: &str) {
        let mut db = self.db.lock().await;
        db.simple_query(sql)
            .await
            .unwrap()
            .into_results()
            .await
            .unwrap();
    }

    async fn dump(&self, table: &str) -> String {
        let sql = format!(
            "SELECT CAST((SELECT * FROM {table} ORDER BY 1 FOR XML RAW, BINARY BASE64) AS nvarchar(max))"
        );
        let mut db = self.db.lock().await;
        let row = db
            .simple_query(sql)
            .await
            .unwrap()
            .into_row()
            .await
            .unwrap();
        row.unwrap()
            .get::<&str, _>(0)
            .unwrap_or_default()
            .to_owned()
    }

    async fn everything(&self) -> [String; 2] {
        [self.dump("customers").await, self.dump("orders").await]
    }

    async fn waiting(&self, sql: &str) -> Change {
        let change = propose(&self.engine, sql).await;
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
        let change = propose(&self.engine, sql).await;
        assert_eq!(change.status, Status::Blocked, "{sql}");
        assert!(change.message.contains(why), "{sql}: {}", change.message);
    }

    /// No copy, and no backup file that still holds this database.
    async fn end(self) {
        let mut admin = connect("master").await;
        let copies = format!(
            "SELECT COUNT(*) FROM msdb.dbo.backupset s
             JOIN msdb.dbo.backupmediafamily f ON f.media_set_id = s.media_set_id
             WHERE s.database_name = '{}' AND NOT EXISTS (
               SELECT 1 FROM msdb.dbo.backupset n
               JOIN msdb.dbo.backupmediafamily g ON g.media_set_id = n.media_set_id
               WHERE g.physical_device_name = f.physical_device_name
                 AND n.database_name = 'model' AND n.backup_set_id > s.backup_set_id)",
            self.name
        );
        let row = admin.simple_query(copies).await.unwrap().into_row().await;
        assert_eq!(
            row.unwrap().unwrap().get::<i32, _>(0),
            Some(0),
            "a backup is left"
        );
        self.run("USE master").await;
        let drop = format!("DROP DATABASE {}", self.name);
        admin
            .simple_query(drop)
            .await
            .unwrap()
            .into_results()
            .await
            .unwrap();
    }
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn preview_reject_apply_once_and_undo() {
    let shop = Shop::new("basic", SHOP).await;
    let before = shop.everything().await;
    let change = shop.waiting(DELETE_INACTIVE).await;
    assert_eq!(
        change.summary,
        "25 rows will be deleted from customers. 12 rows will also be deleted from orders."
    );
    assert_eq!(shop.everything().await, before);
    shop.engine.reject(&change.id).unwrap();
    assert!(shop.engine.approve(&change.id, false).await.is_err());
    assert_eq!(shop.everything().await, before);

    let id = shop.waiting(DELETE_INACTIVE).await.id;
    let (one, two) = tokio::join!(
        shop.engine.approve(&id, false),
        shop.engine.approve(&id, false)
    );
    assert!(one.is_ok() != two.is_ok());
    assert_ne!(shop.everything().await, before);
    let undone = shop.engine.undo(&id).await.unwrap();
    assert_eq!(undone.status, Status::Undone);
    assert_eq!(shop.everything().await, before);

    let insert = "INSERT INTO orders (total, customer_id) VALUES (1.5, 1), (2.5, 2)";
    let id = shop.applied(insert).await.id;
    shop.engine.undo(&id).await.unwrap();
    assert_eq!(shop.everything().await, before);

    let read = "SELECT id, name FROM customers ORDER BY id DESC";
    let Ok(Proposal::Rows(rows)) = shop.engine.propose("shop", read, "test", "").await else {
        panic!("expected rows")
    };
    assert_eq!((rows.rows.len(), rows.truncated), (100, false));
    assert_eq!(rows.columns, ["id", "name"]);
    let schema = shop.engine.schema("shop").await.unwrap();
    assert_eq!(schema[1].links[0].references_table, "customers");
    shop.end().await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn newer_edits_are_never_overwritten() {
    let shop = Shop::new("newer", SHOP).await;
    let id = shop
        .waiting("UPDATE customers SET name = 'a' WHERE id = 1")
        .await
        .id;
    shop.run("UPDATE customers SET name = 'someone else' WHERE id = 1")
        .await;
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict);

    let id = shop.waiting(DELETE_INACTIVE).await.id;
    shop.run("INSERT INTO orders (total, customer_id) VALUES (1, 4)")
        .await;
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict);

    let id = shop
        .applied("UPDATE customers SET name = 'b' WHERE id = 2")
        .await
        .id;
    shop.run("UPDATE customers SET name = 'newer' WHERE id = 2")
        .await;
    assert!(matches!(
        shop.engine.undo(&id).await,
        Err(Error::Conflict(_))
    ));
    assert!(shop.dump("customers").await.contains("newer"));

    let id = shop
        .applied("INSERT INTO customers VALUES (500, N'New', 1)")
        .await
        .id;
    shop.run("INSERT INTO orders (total, customer_id) VALUES (9, 500)")
        .await;
    let before = shop.everything().await;
    let refused = shop.engine.undo(&id).await.unwrap_err().to_string();
    assert!(refused.contains("depend"), "{refused}");
    assert_eq!(shop.everything().await, before);

    // Another program holds the row.
    let id = shop
        .waiting("UPDATE customers SET name = 'c' WHERE id = 3")
        .await
        .id;
    shop.run("BEGIN TRAN; UPDATE customers SET name = 'busy' WHERE id = 3")
        .await;
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Failed, "{}", change.message);
    shop.run("ROLLBACK").await;
    shop.end().await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn values_and_links_survive_apply_and_undo() {
    let shop = Shop::new("values", "CREATE SCHEMA odd;").await;
    shop.run(
        "CREATE TABLE odd.[a ]]b] (k bigint IDENTITY, k2 varbinary(9), [n ame] nvarchar(max), c char(5),
           v varchar(20) COLLATE Cyrillic_General_CI_AS, d decimal(38, 10), m money, f float, r real,
           dt datetime, dt2 datetime2(7), sd smalldatetime, dto datetimeoffset(3), da date, t time(7),
           g uniqueidentifier, b bit, tiny tinyint, twice AS k * 2, PRIMARY KEY (k, k2));
         INSERT INTO odd.[a ]]b] VALUES
          (0x00FF, N'héllo 👋' + NCHAR(10), 'ab', N'Привет', 1234567890123456789012345678.0123456789, -922337203685477.5808,
           0.1, 1.17e-38, '2026-01-02T03:04:05.007', '0001-01-01T00:00:00.0000001', '2026-01-02T03:04:00',
           '2026-01-02T03:04:05.123+05:30', '9999-12-31', '23:59:59.9999999', NEWID(), 1, 255),
          (0x, NULL, NULL, NULL, NULL, NULL, 1.7976931348623157e308, -3.4e38, '1753-01-01', NULL, NULL,
           NULL, NULL, NULL, NULL, NULL, NULL),
          (0x01, N'', '', '', 0, 0, -0.0, 0, NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0);
         CREATE TABLE tree (id int PRIMARY KEY, up int REFERENCES tree, made datetime DEFAULT GETDATE(), u uniqueidentifier DEFAULT NEWID());
         INSERT INTO tree (id, up) VALUES (1, 2), (2, 1), (3, 3);
         CREATE TABLE leaf (id int PRIMARY KEY, a int REFERENCES tree ON DELETE SET NULL, x int DEFAULT 7);
         INSERT INTO leaf VALUES (1, 1, 1), (2, 2, 2), (3, 3, 3)",
    )
    .await;
    let odd = shop.dump("odd.[a ]]b]").await;
    let (tree, leaf) = (shop.dump("tree").await, shop.dump("leaf").await);
    for sql in [
        "DELETE FROM odd.[a ]]b]",
        "UPDATE odd.[a ]]b] SET [n ame] = N'ß', v = N'Да', f = f / 3, dt2 = SYSDATETIME(), b = 0 WHERE f IS NOT NULL AND k <> 2",
        "UPDATE odd.[a ]]b] SET d = NULL, g = NULL, k2 = k2 WHERE 1 = 0 OR k = 1",
    ] {
        if sql.contains("k2 = k2") {
            shop.blocked(sql, "identifies the row").await;
            continue;
        }
        let id = shop.applied(sql).await.id;
        assert_ne!(shop.dump("odd.[a ]]b]").await, odd, "{sql}");
        shop.engine.undo(&id).await.unwrap();
        assert_eq!(shop.dump("odd.[a ]]b]").await, odd, "{sql}");
    }

    let change = shop.applied("DELETE FROM tree").await;
    assert_eq!(
        change.summary,
        "3 rows will be deleted from tree. 3 rows will also be changed in leaf."
    );
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!(shop.dump("tree").await, tree);
    assert_eq!(shop.dump("leaf").await, leaf);

    // Defaults that differ each time do not cause a conflict.
    let id = shop.applied("INSERT INTO tree (id) VALUES (10)").await.id;
    shop.engine.undo(&id).await.unwrap();
    assert_eq!(shop.dump("tree").await, tree);
    shop.end().await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn unsafe_statements_and_tables_are_blocked() {
    let shop = Shop::new("unsafe", SHOP).await;
    for sql in [
        "CREATE TABLE no_key (id int); INSERT INTO no_key VALUES (1);
         CREATE TABLE hooked (id int PRIMARY KEY); INSERT INTO hooked VALUES (1);
         CREATE TABLE parent (id int PRIMARY KEY); INSERT INTO parent VALUES (1);
         CREATE TABLE child (id int PRIMARY KEY, p int REFERENCES parent ON DELETE CASCADE);
         INSERT INTO child VALUES (1, 1);
         CREATE TABLE versioned (id int PRIMARY KEY, v rowversion); INSERT INTO versioned (id) VALUES (1);",
        "CREATE TRIGGER t1 ON hooked AFTER DELETE AS DELETE FROM no_key",
        "CREATE TRIGGER t2 ON child AFTER DELETE AS DELETE FROM no_key",
        "CREATE VIEW some_view AS SELECT id FROM customers",
    ] {
        shop.run(sql).await;
    }
    let before = shop.everything().await;
    for (sql, why) in [
        ("DELETE FROM no_key", "primary key"),
        ("DELETE FROM hooked", "trigger"),
        ("DELETE FROM parent", "trigger"),
        ("DELETE FROM versioned", "cannot restore exactly"),
        ("DELETE FROM some_view", "no normal table"),
        ("DELETE FROM nothing", "no normal table"),
        ("DELETE FROM master.dbo.spt_values", "this database"),
        (
            "DELETE FROM customers WHERE id = 1; DELETE FROM orders",
            "one statement",
        ),
        ("DELETE FROM customers WHERE id = 1 DROP TABLE orders", ""),
        ("DELETE FROM customers COMMIT", "AS"),
        ("EXEC sp_who", "not supported in a migration"),
        ("UPDATE customers SET active = NULL WHERE id = 1", "NULL"),
        ("INSERT INTO customers VALUES (1, 'x', 1)", "duplicate key"),
        (
            "UPDATE customers SET name = 'x' WHERE id = 9999",
            "would not change",
        ),
    ] {
        shop.blocked(sql, why).await;
    }
    assert_eq!(shop.everything().await, before);

    // A user who may not see triggers.
    shop.run(
        "IF SUSER_ID('dbguard_limited') IS NULL
           CREATE LOGIN dbguard_limited WITH PASSWORD = 'Other-pass-123';
         CREATE USER limited FOR LOGIN dbguard_limited;
         GRANT SELECT, DELETE ON hooked TO limited",
    )
    .await;
    let (limited, _dir) = Shop::add(&shop.name, "dbguard_limited", "Other-pass-123").await;
    let change = propose(&limited, "DELETE FROM hooked").await;
    assert_eq!(change.status, Status::Blocked);
    assert!(
        change.message.contains("VIEW DEFINITION"),
        "{}",
        change.message
    );
    shop.end().await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn leftover_copies_are_removed_after_a_crash() {
    let shop = Shop::new("crash", SHOP).await;
    let id = shop.engine.connections().unwrap()[0].id.replace('-', "");
    let copy = format!("dbguard_preview_{}_crashed", &id[..12]);
    shop.run(&format!("CREATE DATABASE {copy}")).await;
    shop.run("CREATE DATABASE dbguard_preview_someoneelse_1")
        .await;
    shop.run(&format!(
        "DECLARE @file nvarchar(4000) = CONCAT(CAST(SERVERPROPERTY('InstanceDefaultBackupPath') AS nvarchar(4000)), '/{copy}.bak');
         BACKUP DATABASE {} TO DISK = @file WITH COPY_ONLY, INIT, FORMAT",
        shop.name
    ))
    .await;
    assert_eq!(
        shop.engine.remove_leftovers().await.unwrap(),
        Vec::<String>::new()
    );
    let mut admin = connect("master").await;
    let left =
        "SELECT name FROM sys.databases WHERE name IN (@P1, 'dbguard_preview_someoneelse_1')";
    let rows = admin
        .query(left, &[&copy])
        .await
        .unwrap()
        .into_first_result()
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].get::<&str, _>(0),
        Some("dbguard_preview_someoneelse_1")
    );
    shop.run("DROP DATABASE dbguard_preview_someoneelse_1")
        .await;
    shop.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a SQL Server in a container"]
async fn migrations_are_previewed_saved_and_undone() {
    let shop = Shop::new("migrations", SHOP).await;
    let add = "ALTER TABLE customers ADD plan_name nvarchar(10) NOT NULL CONSTRAINT df_plan DEFAULT 'free';
        ALTER TABLE customers ADD points int NOT NULL DEFAULT 0 CHECK (points >= 0);
        CREATE TABLE coupons (id int NOT NULL PRIMARY KEY, customer_id int REFERENCES customers (id));
        CREATE INDEX by_name ON customers (name);";
    let change = propose(&shop.engine, add).await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let done = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    assert_eq!(shop.engine.schema("shop").await.unwrap().len(), 3);
    let undone = shop.engine.undo(&done.id).await.unwrap();
    assert_eq!(undone.status, Status::Undone, "{}", undone.message);
    assert_eq!(shop.engine.schema("shop").await.unwrap().len(), 2);

    let change = propose(
        &shop.engine,
        "DROP TABLE orders; ALTER TABLE customers DROP COLUMN name",
    )
    .await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    assert!(
        change.summary.starts_with(
            "12 rows will be deleted from orders. 100 values will be deleted from customers.name."
        ),
        "{}",
        change.summary
    );
    shop.run("INSERT INTO orders (total, customer_id) VALUES (1, 1)")
        .await;
    let done = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(done.status, Status::Conflict, "{}", done.message);
    assert_eq!(shop.engine.schema("shop").await.unwrap().len(), 2);
    shop.end().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs a SQL Server in a container"]
async fn prisma_files_run_once() {
    let shop = Shop::new("prisma", "SELECT 1").await;
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/projects/sqlserver/prisma-app");
    let files = shop
        .engine
        .pending_migrations("shop", &folder)
        .await
        .unwrap();
    let change = propose(&shop.engine, &files).await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let done = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    assert!(
        shop.engine
            .pending_migrations("shop", &folder)
            .await
            .is_err()
    );
    let undone = shop.engine.undo(&done.id).await.unwrap();
    assert_eq!(undone.status, Status::Undone, "{}", undone.message);
    shop.end().await;
}

#[tokio::test]
#[ignore = "needs a SQL Server"]
async fn backups_can_be_restored() {
    let shop = Shop::new("backups", SHOP).await;
    let id = shop.engine.connections().unwrap()[0].id.clone();
    let made = shop.engine.back_up(&id, None).await.unwrap();
    assert_eq!((made.made.tables, made.made.rows), (2, 112));
    assert!(made.made.server_file.is_some() && made.made.note.contains("not encrypted"));

    let drop = shop.waiting("DROP TABLE orders").await;
    let done = shop.engine.approve(&drop.id, true).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    assert_eq!(shop.engine.backups().unwrap().len(), 2);

    let name = shop.engine.restore_backup(&made.id).await.unwrap();
    let mut admin = connect("master").await;
    let sql = format!("SELECT COUNT(*) FROM [{name}].dbo.orders");
    let row = admin.simple_query(sql).await.unwrap().into_row().await;
    assert_eq!(row.unwrap().unwrap().get::<i32, _>(0), Some(12));
    admin
        .simple_query(format!("DROP DATABASE [{name}]"))
        .await
        .unwrap()
        .into_results()
        .await
        .unwrap();
    let out = shop._dir.path().join("out");
    assert!(
        shop.engine
            .export_backup(&made.id, out, None)
            .await
            .is_err()
    );

    let shown = shop
        .waiting("DELETE FROM customers WHERE id = 1")
        .await
        .preview
        .unwrap();
    assert_eq!(shown.sizes.get("customers"), Some(&100));
    for backup in shop.engine.backups().unwrap() {
        shop.engine.remove_backup(&backup.id).await.unwrap();
    }
    shop.end().await; // also checks that no backup file has data
}
