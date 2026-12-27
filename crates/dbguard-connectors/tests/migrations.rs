//! Changes of the structure, on real servers: raw scripts, and the files that
//! Prisma and Drizzle really wrote (in `tests/projects`).

mod common;

use std::path::{Path, PathBuf};

use common::shop::{connection, engine, login, propose};
use dbguard_connectors::{
    branches::Apis,
    mysql::{self, Flavor},
    postgres,
};
use dbguard_core::{
    Error,
    effect::Action,
    engine::{Engine, Proposal},
    migration,
    model::{Change, DatabaseKind, Rows, Status, Target},
    rules::{Environment, Rules},
};
use mysql_async::prelude::Queryable;
use tempfile::TempDir;

enum Raw {
    Sqlite(PathBuf),
    Postgres(
        tokio_postgres::Client,
        #[allow(dead_code)] postgres::LocalServer,
    ),
    Mysql(
        Box<mysql_async::Conn>,
        #[allow(dead_code)] mysql::LocalServer,
    ),
}

struct World {
    raw: Raw,
    kind: DatabaseKind,
    engine: Engine,
    target: Target,
    _dir: TempDir,
}

const SHOP: &[&str] = &[
    "CREATE TABLE users (id int PRIMARY KEY, name varchar(50), trial varchar(20))",
    "CREATE TABLE orders (id int PRIMARY KEY, user_id int, total int,
       FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE)",
    "INSERT INTO users VALUES (1, 'Ann', 'yes'), (2, 'Bo', NULL), (3, 'Cy', 'no')",
    "INSERT INTO orders VALUES (1, 1, 10), (2, 1, 20), (3, 3, 30), (4, 3, 40)",
];

impl World {
    async fn new(kind: DatabaseKind, setup: &[&str]) -> Self {
        let dir = TempDir::new().unwrap();
        let folder = TempDir::new().unwrap();
        let (raw, target) = match kind {
            DatabaseKind::Sqlite => {
                let path = dir.path().join("shop.db");
                rusqlite::Connection::open(&path).unwrap();
                let target = Target {
                    path: path.to_string_lossy().into_owned(),
                    ..Target::default()
                };
                (Raw::Sqlite(path), target)
            }
            DatabaseKind::Postgres => {
                let start = move || postgres::LocalServer::start_in(folder).unwrap();
                let server = tokio::task::spawn_blocking(start).await.unwrap();
                let target = server.target("postgres");
                let url = format!("host={} user=postgres", target.host);
                let (db, work) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                tokio::spawn(work);
                (Raw::Postgres(db, server), target)
            }
            _ => {
                let flavor = Flavor::of(kind);
                let start = move || mysql::LocalServer::start_in(flavor, folder).unwrap();
                let server = tokio::task::spawn_blocking(start).await.unwrap();
                let target = server.target("shop");
                let options = mysql_async::OptsBuilder::default()
                    .user(Some("root"))
                    .socket(Some(&target.host));
                let mut db = mysql_async::Conn::new(options).await.unwrap();
                // Not the usual sorting: a copy must take it over.
                db.query_drop(
                    "CREATE DATABASE shop CHARACTER SET utf8mb4 COLLATE utf8mb4_unicode_520_ci; USE shop",
                )
                    .await
                    .unwrap();
                (Raw::Mysql(Box::new(db), server), target)
            }
        };
        let engine = engine(&dir, Apis::default());
        let mut world = Self {
            raw,
            kind,
            engine,
            target,
            _dir: dir,
        };
        for sql in setup {
            world.run(sql).await;
        }
        let saved = connection(kind, world.target.clone());
        world
            .engine
            .add_connection(saved, login(None, None))
            .await
            .unwrap();
        world
    }

    async fn run(&mut self, sql: &str) {
        match &mut self.raw {
            Raw::Sqlite(path) => rusqlite::Connection::open(path)
                .unwrap()
                .execute_batch(sql)
                .unwrap(),
            Raw::Postgres(db, _) => db.batch_execute(sql).await.unwrap(),
            Raw::Mysql(db, _) => db.query_drop(sql).await.unwrap(),
        }
    }

    /// One number, or none if the query is an error, such as a missing column.
    async fn number(&mut self, sql: &str) -> Option<i64> {
        match &mut self.raw {
            Raw::Sqlite(path) => rusqlite::Connection::open(path)
                .unwrap()
                .query_row(sql, [], |r| r.get(0))
                .ok(),
            Raw::Postgres(db, _) => db.query_one(sql, &[]).await.ok().map(|r| r.get(0)),
            Raw::Mysql(db, _) => db.query_first(sql).await.ok().flatten(),
        }
    }

    async fn waiting(&self, sql: &str) -> Change {
        let change = propose(&self.engine, sql).await;
        let kind = self.kind;
        assert_eq!(
            change.status,
            Status::Waiting,
            "{kind:?}: {}",
            change.message
        );
        change
    }

    async fn approve(&self, change: &Change) -> Change {
        self.engine.approve(&change.id, false).await.unwrap()
    }

    async fn applied(&self, sql: &str) -> Change {
        let done = self.approve(&self.waiting(sql).await).await;
        let kind = self.kind;
        assert_eq!(done.status, Status::Applied, "{kind:?}: {}", done.message);
        done
    }

    async fn refused_undo(&self, change: &Change, why: &str) {
        let Err(Error::Conflict(message)) = self.engine.undo(&change.id).await else {
            panic!("{:?}: undo was not refused", self.kind);
        };
        assert!(message.contains(why), "{:?}: {message}", self.kind);
        assert_eq!(
            self.engine.change(&change.id).unwrap().status,
            Status::Applied
        );
    }

    fn project(&self, app: &str) -> PathBuf {
        let kind = match self.kind {
            DatabaseKind::Sqlite => "sqlite",
            DatabaseKind::Postgres => "postgresql",
            _ => "mysql",
        };
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/projects")
            .join(kind)
            .join(app)
    }
}

const COLUMNS: &str = "SELECT count(plan) FROM users";
const TABLES: &str = "SELECT count(*) FROM coupons";

async fn adds_and_undoes(kind: DatabaseKind) {
    let mut w = World::new(kind, SHOP).await;
    let script = "ALTER TABLE users ADD COLUMN plan varchar(10) DEFAULT 'free' NOT NULL;
        CREATE TABLE coupons (id int PRIMARY KEY, code varchar(9), user_id int, FOREIGN KEY (user_id) REFERENCES users (id));
        CREATE INDEX by_name ON users (name);";
    let change = w.waiting(script).await;
    assert!(
        change
            .summary
            .starts_with("1 table will be added. 1 column will be added. 1 index"),
        "{}",
        change.summary
    );
    assert_eq!(
        w.number(TABLES).await,
        None,
        "the preview must not touch the real database"
    );
    let done = w.approve(&change).await;
    assert_eq!(done.status, Status::Applied, "{kind:?}: {}", done.message);
    assert_eq!(
        (w.number(COLUMNS).await, w.number(TABLES).await),
        (Some(3), Some(0))
    );
    assert!(w.engine.can_undo(&w.engine.change(&done.id).unwrap()));

    // In use: nothing may be taken away.
    w.run("INSERT INTO coupons VALUES (1, 'A', 1)").await;
    w.refused_undo(&done, "coupons has rows").await;
    w.run("DELETE FROM coupons").await;
    w.run("UPDATE users SET plan = 'pro' WHERE id = 1").await;
    w.refused_undo(&done, "users.plan is in use").await;
    w.run("UPDATE users SET plan = 'free'").await;
    if kind != DatabaseKind::Mysql && kind != DatabaseKind::Mariadb {
        w.run("CREATE INDEX later ON coupons (user_id)").await;
        w.refused_undo(&done, "coupons was changed").await;
        w.run("DROP INDEX later").await;
    }
    let undone = w.engine.undo(&done.id).await.unwrap();
    assert_eq!(
        undone.status,
        Status::Undone,
        "{kind:?}: {}",
        undone.message
    );
    assert_eq!(
        (w.number(COLUMNS).await, w.number(TABLES).await),
        (None, None)
    );
    assert_eq!(w.number("SELECT count(*) FROM orders").await, Some(4));

    // The switch, and rows alone.
    let id = w.engine.connections().unwrap()[0].id.clone();
    let open = w.waiting("CREATE TABLE extra (id int)").await;
    w.engine.set_allow_structure(&id, false).unwrap();
    assert_eq!(w.engine.change(&open.id).unwrap().status, Status::Rejected);
    let off = propose(&w.engine, "DROP TABLE orders").await;
    assert_eq!(off.status, Status::Blocked);
    assert!(off.message.contains("turned off"), "{}", off.message);
}

async fn shows_what_is_lost(kind: DatabaseKind) {
    let mut w = World::new(kind, SHOP).await;
    // A rename loses nothing.
    let done = w
        .applied("ALTER TABLE users RENAME COLUMN name TO full_name")
        .await;
    assert_eq!(done.summary, "1 column will be renamed.", "{kind:?}");
    w.engine.undo(&done.id).await.unwrap();
    assert_eq!(w.number("SELECT count(name) FROM users").await, Some(3));

    let change = w
        .waiting("ALTER TABLE users DROP COLUMN trial; DROP TABLE orders;")
        .await;
    assert!(
        change.summary.starts_with(
            "4 rows will be deleted from orders. 2 values will be deleted from users.trial. \
             1 table will be removed. 1 column will be removed."
        ),
        "{kind:?}: {}",
        change.summary
    );
    let done = w.approve(&change).await;
    assert_eq!(done.status, Status::Applied, "{kind:?}: {}", done.message);
    assert!(!w.engine.can_undo(&w.engine.change(&done.id).unwrap()));
    w.refused_undo(&done, "Use a backup").await;
    assert_eq!(w.number("SELECT count(*) FROM orders").await, None);

    // Rows that a script changes are counted, also through links.
    let mut w = World::new(kind, SHOP).await;
    let change = w
        .waiting("CREATE TABLE extra (id int); DELETE FROM users WHERE id = 1;")
        .await;
    assert!(
        change
            .summary
            .starts_with("2 rows will be deleted from orders. 1 row will be deleted from users."),
        "{kind:?}: {}",
        change.summary
    );
    w.engine.reject(&change.id).unwrap();
    let body = match kind {
        DatabaseKind::Sqlite => {
            "CREATE TRIGGER t AFTER DELETE ON orders BEGIN DELETE FROM users; END"
        }
        DatabaseKind::Postgres => {
            "CREATE FUNCTION f() RETURNS trigger LANGUAGE plpgsql AS 'BEGIN RETURN NULL; END';
             CREATE TRIGGER t AFTER DELETE ON orders FOR EACH ROW EXECUTE FUNCTION f()"
        }
        _ => "CREATE TRIGGER t AFTER DELETE ON orders FOR EACH ROW SET @x = 1",
    };
    w.run(body).await;
    let hidden = propose(
        &w.engine,
        "CREATE TABLE extra (id int); DELETE FROM users WHERE id = 1",
    )
    .await;
    assert_eq!(hidden.status, Status::Blocked);
    assert!(
        hidden.message.contains("has a trigger, t"),
        "{}",
        hidden.message
    );
}

async fn stops_when_the_database_moved(kind: DatabaseKind) {
    let mut w = World::new(kind, SHOP).await;
    let drop = w.waiting("DROP TABLE orders").await;
    w.run("INSERT INTO orders VALUES (5, 1, 50)").await;
    let done = w.approve(&drop).await;
    assert_eq!(done.status, Status::Conflict, "{kind:?}: {}", done.message);
    assert_eq!(w.number("SELECT count(*) FROM orders").await, Some(5));

    // The second step fails only on the real data.
    let two = w
        .waiting("ALTER TABLE users ADD COLUMN plan varchar(10); CREATE UNIQUE INDEX one_name ON users (name)")
        .await;
    w.run("INSERT INTO users VALUES (4, 'Ann', NULL)").await;
    let done = w.approve(&two).await;
    if matches!(kind, DatabaseKind::Mysql | DatabaseKind::Mariadb) {
        assert_eq!(done.status, Status::Partly, "{}", done.message);
        assert!(
            done.message.contains("Steps 1 to 1 of 2 were saved"),
            "{}",
            done.message
        );
        assert_eq!(w.number(COLUMNS).await, Some(0));
    } else {
        assert_eq!(done.status, Status::Failed, "{}", done.message);
        assert_eq!(w.number(COLUMNS).await, None, "nothing may be left behind");
    }
}

async fn runs_files_once(kind: DatabaseKind, app: &str, users: &str) {
    let w = World::new(kind, &[]).await;
    let folder = w.project(app);
    let files = w.engine.pending_migrations("shop", &folder).await.unwrap();
    let change = w.waiting(&files).await;
    let preview = w.engine.change(&change.id).unwrap().preview.unwrap();
    let migration = preview.migration.unwrap();
    let has = |name: &str| {
        let added = |c: &&dbguard_core::effect::StructureChange| c.action == Action::Added;
        migration
            .changes
            .iter()
            .filter(added)
            .any(|c| c.name == name)
    };
    assert!(has(users), "{kind:?} {app}: {:?}", migration.changes);
    assert!(
        migration.reverse.is_some() || kind == DatabaseKind::Sqlite,
        "{kind:?} {app}: {}",
        migration.no_undo
    );
    let done = w.approve(&change).await;
    assert_eq!(
        done.status,
        Status::Applied,
        "{kind:?} {app}: {}",
        done.message
    );

    let again = w.engine.pending_migrations("shop", &folder).await;
    assert!(
        matches!(&again, Err(Error::Blocked(m)) if m.contains("already has all")),
        "{kind:?} {app}: {again:?}"
    );
    let twice = propose(&w.engine, &files).await;
    assert_eq!(twice.status, Status::Blocked, "{kind:?} {app}");

    if migration.reverse.is_some() {
        let undone = w.engine.undo(&done.id).await.unwrap();
        assert_eq!(
            undone.status,
            Status::Undone,
            "{kind:?} {app}: {}",
            undone.message
        );
        assert_eq!(
            w.engine.pending_migrations("shop", &folder).await.unwrap(),
            files
        );
    }
}

/// Everything that every SQL database must do. Separate tests, so that they can
/// run at the same time.
macro_rules! every_database {
    ($($name:ident: $kind:ident),*) => {$(
        mod $name {
            use super::*;
            const KIND: DatabaseKind = DatabaseKind::$kind;

            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn adds_and_undoes() {
                super::adds_and_undoes(KIND).await;
            }
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn shows_what_is_lost() {
                super::shows_what_is_lost(KIND).await;
            }
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn stops_when_the_database_moved() {
                super::stops_when_the_database_moved(KIND).await;
            }
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn runs_prisma_files_once() {
                runs_files_once(KIND, "prisma-app", "User").await;
            }
            #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
            async fn runs_drizzle_files_once() {
                runs_files_once(KIND, "drizzle-app", "users").await;
            }
        }
    )*};
}
every_database!(sqlite: Sqlite, postgresql: Postgres, mysql_server: Mysql, mariadb: Mariadb);

/// SQLite cannot change a column, so tools build the table again.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_rebuilt_sqlite_table_keeps_its_rows() {
    let mut w = World::new(DatabaseKind::Sqlite, SHOP).await;
    let rebuild = |rows: &str| {
        format!(
            "PRAGMA defer_foreign_keys=ON; PRAGMA foreign_keys=OFF;
             CREATE TABLE new_users (id int NOT NULL PRIMARY KEY, name varchar(50) NOT NULL, trial varchar(20));
             INSERT INTO new_users (id, name, trial) SELECT id, name, trial FROM users{rows};
             DROP TABLE users; ALTER TABLE new_users RENAME TO users;
             PRAGMA foreign_keys=ON; PRAGMA defer_foreign_keys=OFF;"
        )
    };
    let broken = propose(&w.engine, &rebuild(" WHERE id > 1")).await;
    assert_eq!(broken.status, Status::Blocked);
    assert!(
        broken.message.contains("no longer exist"),
        "{}",
        broken.message
    );

    let change = w.waiting(&rebuild("")).await;
    assert!(!change.summary.contains("deleted"), "{}", change.summary);
    assert_eq!(w.approve(&change).await.status, Status::Applied);
    assert_eq!(w.number("SELECT count(*) FROM users").await, Some(3));
    assert_eq!(w.number("SELECT count(*) FROM orders").await, Some(4));
}

/// Enums, policies and types, which only PostgreSQL has.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn postgresql_types_and_policies() {
    let mut w = World::new(
        DatabaseKind::Postgres,
        &[
            "CREATE TYPE role AS ENUM ('a', 'b')",
            "CREATE TABLE staff (id int PRIMARY KEY, role role, pay numeric(10,2))",
            "INSERT INTO staff VALUES (1, 'a', 10.55), (2, NULL, 20)",
        ],
    )
    .await;
    let swap = "BEGIN; CREATE TYPE role_new AS ENUM ('a', 'b', 'c');
        ALTER TABLE staff ALTER COLUMN role TYPE role_new USING (role::text::role_new);
        ALTER TYPE role RENAME TO role_old; ALTER TYPE role_new RENAME TO role; DROP TYPE role_old; COMMIT;";
    let change = w.waiting(swap).await;
    assert!(
        change.summary.contains("1 type will be changed"),
        "{}",
        change.summary
    );
    assert_eq!(w.approve(&change).await.status, Status::Applied);

    let cut = w
        .waiting("ALTER TABLE staff ALTER COLUMN pay TYPE int")
        .await;
    assert!(
        cut.summary
            .starts_with("2 values will be converted in staff.pay."),
        "{}",
        cut.summary
    );
    w.engine.reject(&cut.id).unwrap();

    let policy = "ALTER TABLE staff ENABLE ROW LEVEL SECURITY;
        CREATE POLICY own ON staff FOR SELECT USING (id = 1);";
    let done = w.applied(policy).await;
    w.engine.undo(&done.id).await.unwrap();
    assert_eq!(w.number("SELECT count(*) FROM pg_policy").await, Some(0));

    let agent = w
        .engine
        .propose("shop", "DROP TABLE staff; SELECT 1", "test", "")
        .await;
    assert!(matches!(agent, Ok(Proposal::Change(c)) if c.status == Status::Blocked));
}

/// Asks the real programs whether they accept what DBGuard wrote. Needs Node:
///
/// ```text
/// npm install prisma@6 @prisma/engines@6 drizzle-orm postgres mysql2 @libsql/client   # in a new folder
/// TOOLS=/that/folder cargo test -p dbguard-connectors --test migrations -- --ignored
/// ```
macro_rules! real_tools {
    ($($name:ident: $kind:ident $app:literal),*) => {$(
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        #[ignore = "needs Prisma and Drizzle"]
        async fn $name() {
            the_real_tool_accepts_the_records(DatabaseKind::$kind, $app).await;
        }
    )*};
}
real_tools!(
    prisma_accepts_sqlite: Sqlite "prisma-app",
    prisma_accepts_postgresql: Postgres "prisma-app",
    prisma_accepts_mysql: Mysql "prisma-app",
    drizzle_accepts_sqlite: Sqlite "drizzle-app",
    drizzle_accepts_postgresql: Postgres "drizzle-app",
    drizzle_accepts_mysql: Mysql "drizzle-app"
);

async fn the_real_tool_accepts_the_records(kind: DatabaseKind, app: &str) {
    let tools = PathBuf::from(std::env::var_os("TOOLS").expect("set TOOLS"));
    let w = World::new(kind, &[]).await;
    let folder = w.project(app);
    let files = w.engine.pending_migrations("shop", &folder).await.unwrap();
    w.applied(&files).await;
    let t = &w.target;
    let socket = t.host.replace('/', "%2F");
    let url = match kind {
        DatabaseKind::Sqlite => format!("file:{}", t.path),
        DatabaseKind::Postgres => {
            format!("postgresql://postgres@localhost/postgres?host={}", t.host)
        }
        _ => format!("mysql://root@localhost/shop?socket={}", t.host),
    };
    let mut command = tokio::process::Command::new("node");
    command.current_dir(&tools).env("DATABASE_URL", &url);
    if app == "prisma-app" {
        command
            .arg(tools.join("node_modules/prisma/build/index.js"))
            .args(["migrate", "deploy", "--schema"])
            .arg(folder.join("prisma/schema.prisma"))
            .env("CHECKPOINT_DISABLE", "1");
    } else {
        let (setup, driver) = match kind {
            DatabaseKind::Sqlite => (
                format!("(await import('@libsql/client')).createClient({{ url: '{url}' }})"),
                "libsql",
            ),
            DatabaseKind::Postgres => (
                format!(
                    "(await import('postgres')).default({{ host: '{}', user: 'postgres', database: 'postgres', max: 1 }})",
                    t.host
                ),
                "postgres-js",
            ),
            _ => (
                format!(
                    "await (await import('mysql2/promise')).default.createConnection({{ socketPath: '{}', user: 'root', database: 'shop' }})",
                    t.host
                ),
                "mysql2",
            ),
        };
        let script = format!(
            "const client = {setup};
                     const {{ drizzle }} = await import('drizzle-orm/{driver}');
                     const {{ migrate }} = await import('drizzle-orm/{driver}/migrator');
                     await migrate(drizzle(client), {{ migrationsFolder: {:?} }});
                     console.log('No pending migrations to apply.'); process.exit(0);",
            folder.join("drizzle")
        );
        command.args(["--input-type=module", "-e", &script]);
    }
    let output = command.output().await.unwrap();
    let said = String::from_utf8_lossy(&output.stdout).into_owned()
        + &String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && said.contains("No pending migrations"),
        "{kind:?} {app} {socket}: {said}"
    );
}

// ---- Backups and limits ----

impl World {
    /// Counts the rows of `users` in a restored database.
    async fn restored_users(&mut self, name: &str) -> i64 {
        match &mut self.raw {
            Raw::Sqlite(_) => {
                let db = rusqlite::Connection::open(name).unwrap();
                db.query_row("SELECT count(*) FROM users", [], |r| r.get(0))
                    .unwrap()
            }
            Raw::Postgres(..) => {
                let url = format!("host={} user=postgres dbname={name}", self.target.host);
                let (db, work) = tokio_postgres::connect(&url, tokio_postgres::NoTls)
                    .await
                    .unwrap();
                tokio::spawn(work);
                let sql = "SELECT count(*) FROM users";
                db.query_one(sql, &[]).await.unwrap().get(0)
            }
            Raw::Mysql(db, _) => {
                let sql = format!("SELECT count(*) FROM {name}.users");
                db.query_first(sql).await.unwrap().unwrap()
            }
        }
    }

    fn id(&self) -> String {
        self.engine.connections().unwrap()[0].id.clone()
    }

    fn rules(&self, rules: Rules) {
        self.engine.set_rules(&self.id(), None, rules).unwrap();
    }

    async fn read(&self, sql: &str) -> Result<Rows, Error> {
        match self.engine.propose("shop", sql, "test", "").await? {
            Proposal::Rows(rows) => Ok(rows),
            Proposal::Change(change) => panic!("not a read: {}", change.message),
        }
    }
}

async fn backups_can_be_restored(kind: DatabaseKind) {
    let mut w = World::new(kind, SHOP).await;
    w.run("CREATE VIEW names AS SELECT name FROM users").await;
    let made = w.engine.back_up(&w.id(), None).await.unwrap();
    assert_eq!((made.made.tables, made.made.rows), (2, 7), "{kind:?}");
    assert!(made.size > 0 && made.made.note.is_empty(), "{made:?}");
    assert!(made.made.compared, "{kind:?}: every value was compared");
    let folder = w.engine.safety_folder().join("backups");
    let files: Vec<_> = std::fs::read_dir(&folder).unwrap().flatten().collect();
    assert_eq!(files.len(), 1, "only the sealed file");
    let sealed = std::fs::read(files[0].path()).unwrap();
    assert!(!sealed.windows(3).any(|w| w == b"Ann"));

    // A migration that deletes data makes a backup first.
    let users = "SELECT count(*) FROM users";
    let drop = w.waiting("DROP TABLE orders").await;
    let done = w.engine.approve(&drop.id, true).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    let list = w.engine.backups().unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].change_id.as_deref(), Some(drop.id.as_str()));

    w.run("DELETE FROM users").await;
    let name = w.engine.restore_backup(&made.id).await.unwrap();
    assert_eq!(w.restored_users(&name).await, 3, "{kind:?}");
    assert_eq!(w.number(users).await, Some(0), "the real one is untouched");

    let out = w._dir.path().join("out");
    w.engine
        .export_backup(&made.id, out.clone(), None)
        .await
        .unwrap();
    assert!(std::fs::metadata(&out).unwrap().len() > 100);

    let locked = w._dir.path().join("locked");
    let word = Some("a long pass phrase".to_owned());
    w.engine
        .export_backup(&made.id, locked.clone(), word)
        .await
        .unwrap();
    let locked = std::fs::read(&locked).unwrap();
    assert!(locked.starts_with(b"Salted__") && !locked.windows(3).any(|w| w == b"Ann"));
    let short = Some("short".to_owned());
    let refused = w._dir.path().join("refused");
    let sent = w.engine.export_backup(&made.id, refused.clone(), short);
    assert!(sent.await.is_err() && !refused.exists());

    // The newest ones stay, and the one from before the change is not pushed out.
    let mut settings = w.engine.settings().unwrap();
    settings.keep_backups = 2;
    w.engine.save_settings(&settings).unwrap();
    for _ in 0..2 {
        w.engine.back_up(&w.id(), None).await.unwrap();
    }
    let left = w.engine.backups().unwrap();
    assert_eq!(left.len(), 3);
    assert!(left.iter().all(|b| b.id != made.id));
    assert!(left.iter().any(|b| b.id == list[0].id));
    w.engine.remove_backup(&left[0].id).await.unwrap();
    let files = std::fs::read_dir(&folder).unwrap().count();
    assert_eq!(files, 2);
    let copies = std::fs::read_dir(w._dir.path().join("copies"));
    assert_eq!(copies.map_or(0, |c| c.count()), 0, "no copy is left");
}

async fn limits_are_kept(kind: DatabaseKind) {
    let mut w = World::new(kind, SHOP).await;
    w.run("ALTER TABLE users ADD api_key varchar(20)").await;
    w.run("UPDATE users SET api_key = 'k-123'").await;
    let shown = w.read("SELECT * FROM users").await.unwrap();
    let text = serde_json::to_string(&shown).unwrap();
    assert!(text.contains("Ann") && !text.contains("k-123"), "{text}");
    assert!(w.read("SELECT api_key FROM users").await.is_err());

    let change = w.waiting("DELETE FROM users WHERE id = 2").await;
    let sizes = change.preview.unwrap().sizes;
    assert_eq!(sizes.get("users"), Some(&3), "{kind:?}: {sizes:?}");

    w.rules(Rules {
        max_rows: Some(1),
        closed_tables: vec!["orders".into()],
        rows_per_hour: 5,
        must_back_up: true,
        ..Rules::default()
    });
    // `users` pulls `orders` along, which is closed now.
    for (sql, why) in [
        ("DELETE FROM users WHERE id = 1", "closed"),
        ("UPDATE users SET name = 'x'", "limit of 1"),
        ("UPDATE orders SET total = 1 WHERE id = 1", "closed"),
        ("DROP TABLE orders", "closed"),
    ] {
        let change = propose(&w.engine, sql).await;
        assert_eq!(change.status, Status::Blocked, "{kind:?}: {sql}");
        assert!(change.message.contains(why), "{sql}: {}", change.message);
    }
    assert!(w.read("SELECT * FROM orders").await.is_err());
    // 3 rows were read before, so 2 are left in this hour.
    assert_eq!(w.read("SELECT id FROM users").await.unwrap().rows.len(), 2);
    let full = w.read("SELECT id FROM users").await.unwrap_err();
    assert!(full.to_string().contains("last hour"), "{full}");
    let tables = w.engine.schema_for_agent("shop").await.unwrap();
    assert!(tables.iter().all(|t| t.name != "orders"));

    let lossy = "ALTER TABLE users DROP COLUMN trial";
    w.rules(Rules {
        must_back_up: true,
        ..Rules::default()
    });
    let change = w.waiting(lossy).await;
    let refused = w.engine.approve(&change.id, false).await.unwrap_err();
    assert!(refused.to_string().contains("backup"), "{refused}");
    w.rules(Rules {
        block_loss: true,
        ..Rules::default()
    });
    // Stricter rules also count for a change that waits already.
    let late = w.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(late.status, Status::Conflict, "{}", late.message);
    assert_eq!(w.number("SELECT count(trial) FROM users").await, Some(2));
    assert_eq!(propose(&w.engine, lossy).await.status, Status::Blocked);
}

macro_rules! on_each {
    ($($name:ident, $limits:ident: $kind:ident;)*) => {$(
        #[tokio::test]
        async fn $name() {
            backups_can_be_restored(DatabaseKind::$kind).await;
        }
        #[tokio::test]
        async fn $limits() {
            limits_are_kept(DatabaseKind::$kind).await;
        }
    )*};
}
on_each! {
    backups_on_sqlite, limits_on_sqlite: Sqlite;
    backups_on_postgres, limits_on_postgres: Postgres;
    backups_on_mysql, limits_on_mysql: Mysql;
    backups_on_mariadb, limits_on_mariadb: Mariadb;
}

#[tokio::test]
async fn nothing_changes_when_the_backup_fails() {
    let mut w = World::new(DatabaseKind::Sqlite, SHOP).await;
    let change = w.waiting("DROP TABLE orders").await;
    let folder = w.engine.safety_folder().join("backups");
    std::fs::remove_dir_all(&folder).unwrap();
    std::fs::write(&folder, "not a folder").unwrap();
    let done = w.engine.approve(&change.id, true).await.unwrap();
    assert_eq!(done.status, Status::Failed);
    assert!(
        done.message.contains("backup did not work"),
        "{}",
        done.message
    );
    assert_eq!(w.number("SELECT count(*) FROM orders").await, Some(4));
}

#[tokio::test]
async fn warns_about_edited_missing_and_late_files() {
    for app in ["prisma-app", "drizzle-app"] {
        let mut w = World::new(DatabaseKind::Sqlite, &[]).await;
        let project = w._dir.path().join("app");
        let copied = std::process::Command::new("cp")
            .arg("-R")
            .args([w.project(app), project.clone()])
            .status();
        assert!(copied.unwrap().success());
        let files = migration::read_folder(&project).unwrap().migrations;
        let first = send(&w.engine, &project).await;
        assert_eq!(first.preview.as_ref().unwrap().note, "", "{app}");
        assert_eq!(w.approve(&first).await.status, Status::Applied);

        // Another branch: one file was edited, one is gone, and two are new.
        let folder = migration_folder(&project, app);
        let (edited, gone) = (&files[0], files.last().unwrap());
        let sql = "CREATE TABLE later (id int PRIMARY KEY);";
        if app == "prisma-app" {
            let path = |name: &str| folder.join(name).join("migration.sql");
            std::fs::write(path(&edited.name), format!("{}\n-- x", edited.sql)).unwrap();
            std::fs::remove_dir_all(folder.join(&gone.name)).unwrap();
            for (name, sql) in [
                (
                    "00000000000000_old",
                    "CREATE TABLE old (id int PRIMARY KEY);",
                ),
                ("99999999999999_new", sql),
            ] {
                std::fs::create_dir(folder.join(name)).unwrap();
                std::fs::write(path(name), sql).unwrap();
            }
        } else {
            let path = |name: &str| folder.join(format!("{name}.sql"));
            std::fs::write(path(&edited.name), format!("{}\n-- x", edited.sql)).unwrap();
            let other = "INSERT INTO __drizzle_migrations (hash, created_at) VALUES ('x', 7)";
            w.run(other).await;
            for name in ["old", "new"] {
                std::fs::write(path(name), sql).unwrap();
            }
            let entry = |when: i64, tag: &str| serde_json::json!({ "when": when, "tag": tag });
            let list = serde_json::json!({ "entries": [
                entry(5, "old"),
                entry(edited.when, &edited.name),
                entry(9_999_999_999_999, "new"),
            ]});
            std::fs::write(folder.join("meta/_journal.json"), list.to_string()).unwrap();
        }
        std::fs::create_dir(project.join(".git")).unwrap();
        std::fs::write(project.join(".git/HEAD"), "ref: refs/heads/try-it\n").unwrap();
        w.engine
            .set_rules(&w.id(), Some(Environment::Production), Rules::default())
            .unwrap();
        let second = send(&w.engine, &project).await;
        assert_eq!(second.status, Status::Waiting, "{app}: {}", second.message);
        let note = second.preview.unwrap().note;
        for part in [
            "Edited after",
            "does not have",
            "Older than",
            "branch try-it",
        ] {
            assert!(note.contains(part), "{app}, {part}: {note}");
        }
    }
}

async fn send(engine: &Engine, project: &Path) -> Change {
    let text = engine.pending_migrations("shop", project).await.unwrap();
    propose(engine, &text).await
}

fn migration_folder(project: &Path, app: &str) -> PathBuf {
    let places = match app {
        "prisma-app" => ["prisma/migrations", "migrations"],
        _ => ["drizzle", "."],
    };
    let found = places.iter().map(|p| project.join(p)).find(|p| p.is_dir());
    found.unwrap()
}
