//! The safety list on a real online PostgreSQL service, for an EMPTY test
//! project only: everything that it finds there at the end is its own and is
//! deleted. It refuses a database that already has a table. Needs `psql`.
//!
//! ```text
//! LIVE_URL='postgresql://...' LIVE_PROJECT=... LIVE_KEY=... \
//!   cargo test -p dbguard-connectors --test online_live -- --ignored --nocapture
//! ```
//!
//! The project and the key are for Neon only.

mod common;

use std::{
    path::Path,
    process::Command,
    sync::Arc,
    time::{Duration, Instant},
};

use common::shop::{connection, engine, login, propose};
use dbguard_connectors::branches::Apis;
use dbguard_core::{
    Error, address,
    engine::{Engine, Proposal},
    model::{Change, DatabaseKind, Service, Status},
};
use tempfile::TempDir;

const SHOP: &str = "
    CREATE TABLE customers (id int PRIMARY KEY, name text, active bool NOT NULL);
    CREATE TABLE orders (id int GENERATED ALWAYS AS IDENTITY PRIMARY KEY, total numeric(10,2),
      customer_id int REFERENCES customers ON DELETE CASCADE);
    INSERT INTO customers SELECT i, 'Customer ' || i, i % 4 <> 0 FROM generate_series(1, 100) i;
    INSERT INTO orders (total, customer_id) SELECT 50, id FROM customers WHERE id % 8 = 0;";
const DELETE: &str = "DELETE FROM customers WHERE NOT active";
/// Changes with any value in the two tables.
const PRINT: &str = "SELECT (SELECT md5(string_agg(c::text, ',' ORDER BY id)) FROM customers c)
    || (SELECT coalesce(md5(string_agg(o::text, ',' ORDER BY id)), '-') FROM orders o)";
const TABLES: &str = "SELECT count(*) FROM pg_class c JOIN pg_namespace n ON n.oid = relnamespace
    WHERE relkind IN ('r', 'p', 'v') AND nspname IN ('public', 'drizzle')";
const EMPTY: &str = "DO $$ DECLARE t record; BEGIN
    DROP SCHEMA IF EXISTS drizzle CASCADE;
    FOR t IN SELECT c.oid::regclass AS name, relkind FROM pg_class c
      WHERE relnamespace = 'public'::regnamespace AND relkind IN ('r', 'p') LOOP
      EXECUTE format('DROP TABLE IF EXISTS %s CASCADE', t.name); END LOOP;
    FOR t IN SELECT oid::regprocedure AS name FROM pg_proc
      WHERE pronamespace = 'public'::regnamespace LOOP
      EXECUTE format('DROP FUNCTION %s CASCADE', t.name); END LOOP;
    FOR t IN SELECT oid::regtype AS name FROM pg_type
      WHERE typnamespace = 'public'::regnamespace AND typtype = 'e' LOOP
      EXECUTE format('DROP TYPE %s CASCADE', t.name); END LOOP; END $$";

struct Live {
    parts: address::Address,
    engine: Arc<Engine>,
    dir: TempDir,
    started: Instant,
}

impl Live {
    /// The user's own connection, beside DBGuard.
    fn sql(&self, sql: &str) -> String {
        self.sql_in(&self.parts.target.database, sql)
    }

    fn sql_in(&self, database: &str, sql: &str) -> String {
        let t = &self.parts.target;
        let done = Command::new("psql")
            .args(["-XAtq", "-v", "ON_ERROR_STOP=1", "-c", sql])
            .env("PGHOST", &t.host)
            .env("PGPORT", t.port.to_string())
            .env("PGUSER", &t.user)
            .env("PGDATABASE", database)
            .env("PGPASSWORD", self.parts.password.as_deref().unwrap())
            .env("PGSSLMODE", "require")
            .env("PGOPTIONS", "-c client_min_messages=warning")
            .output()
            .unwrap();
        let why = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{sql}: {why}");
        String::from_utf8(done.stdout).unwrap().trim().to_owned()
    }

    fn fresh(&self, sql: &str) {
        self.sql(EMPTY);
        if !sql.is_empty() {
            self.sql(sql);
        }
    }

    fn passed(&mut self, what: &str) {
        println!("ok  {:>5.1}s  {what}", self.started.elapsed().as_secs_f32());
        self.started = Instant::now();
    }

    /// The copies that Neon still has.
    async fn branches(&self, project: &str, key: &str) -> Vec<String> {
        let url = format!("{}/projects/{project}/branches", Apis::default().neon);
        let asked = reqwest::Client::new().get(url).bearer_auth(key).send();
        let text = asked.await.unwrap().text().await.unwrap();
        let answer: serde_json::Value = serde_json::from_str(&text).unwrap();
        let names = answer["branches"].as_array().unwrap().iter();
        let names = names.map(|b| b["name"].as_str().unwrap().to_owned());
        names.filter(|n| n.starts_with("dbguard")).collect()
    }

    async fn waiting(&self, sql: &str) -> Change {
        let change = propose(&self.engine, sql).await;
        assert_eq!(change.status, Status::Waiting, "{sql}: {}", change.message);
        change
    }

    async fn applied(&self, sql: &str) -> Change {
        let id = self.waiting(sql).await.id;
        let done = self.engine.approve(&id, false).await.unwrap();
        assert_eq!(done.status, Status::Applied, "{sql}: {}", done.message);
        done
    }

    async fn undone(&self, change: &Change) {
        let undone = self.engine.undo(&change.id).await.unwrap();
        assert_eq!(undone.status, Status::Undone, "{}", undone.message);
    }

    /// A usual Supabase table: its key is a user, and policies protect it.
    async fn supabase_users(&self) {
        self.fresh(
            "INSERT INTO auth.users (id) VALUES ('00000000-0000-4000-8000-00000000d6d1');
             CREATE TABLE profiles (id uuid PRIMARY KEY REFERENCES auth.users ON DELETE CASCADE,
               nick text DEFAULT 'new');
             ALTER TABLE profiles ENABLE ROW LEVEL SECURITY;
             CREATE POLICY own ON profiles FOR ALL TO authenticated USING (auth.uid() = id);
             INSERT INTO profiles SELECT id, 'Asha' FROM auth.users;",
        );
        let print = "SELECT string_agg(p::text, ',') FROM profiles p";
        let before = self.sql(print);
        for sql in [
            "UPDATE profiles SET nick = 'Ben'",
            "DELETE FROM profiles WHERE nick = 'Asha'",
            "ALTER TABLE profiles ADD COLUMN age int; CREATE INDEX by_nick ON profiles (nick);",
        ] {
            let done = self.applied(sql).await;
            println!("    {}", done.summary);
            self.undone(&done).await;
            assert_eq!(self.sql(print), before, "{sql}");
        }
        let users = propose(&self.engine, "DELETE FROM auth.users").await;
        println!("    auth.users: {:?}: {}", users.status, users.message);
        assert_eq!(users.status, Status::Blocked);
        assert!(users.message.contains("only the public schema"));
        self.sql("DELETE FROM auth.users WHERE id = '00000000-0000-4000-8000-00000000d6d1'");
    }

    async fn blocked(&self, sql: &str, why: &str) {
        let change = propose(&self.engine, sql).await;
        assert_eq!(change.status, Status::Blocked, "{sql}");
        assert!(change.message.contains(why), "{sql}: {}", change.message);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs an empty online test project"]
async fn the_safety_list_on_a_real_service() {
    let given = |name| std::env::var(name).ok();
    let parts = address::parse(&given("LIVE_URL").expect("set LIVE_URL")).unwrap();
    let dir = TempDir::new().unwrap();
    let mut live = Live {
        engine: Arc::new(engine(&dir, Apis::default())),
        parts,
        dir,
        started: Instant::now(),
    };
    println!("service: {:?}", live.parts.provider);
    assert_eq!(live.sql(TABLES), "0", "this database is not empty");
    let key = given("LIVE_KEY");
    let neon = live.parts.target.service == Service::Neon;
    let service = given("LIVE_PROJECT").zip(key.clone()).filter(|_| neon);

    if neon {
        let bad = connection(DatabaseKind::Postgres, live.parts.target.clone());
        let wrong = login(live.parts.password.as_deref(), Some("napi_wrong"));
        let refused = live.engine.add_connection(bad, wrong).await;
        println!("    wrong key: {}", refused.expect_err("a wrong key"));
    }
    if live.parts.target.service == Service::Supabase {
        let mut pooled = connection(DatabaseKind::Postgres, live.parts.target.clone());
        pooled.target.port = 6543;
        let keys = login(live.parts.password.as_deref(), None);
        let refused = live.engine.add_connection(pooled, keys).await;
        println!("    6543: {}", refused.expect_err("the wrong pooler"));
    }
    // Without the project, which DBGuard then looks up by the host.
    let new = connection(DatabaseKind::Postgres, live.parts.target.clone());
    let keys = login(live.parts.password.as_deref(), key.as_deref());
    live.engine.add_connection(new, keys).await.unwrap();
    let id = live.engine.connections().unwrap()[0].id.clone();
    println!("    {}", live.engine.connection_works(&id).await.unwrap());
    live.passed("connect, and refuse a wrong key");

    live.fresh(SHOP);
    let before = live.sql(PRINT);
    let change = live.waiting(DELETE).await;
    assert_eq!(
        change.summary,
        "25 rows will be deleted from customers. 12 rows will also be deleted from orders."
    );
    assert_eq!(live.sql(PRINT), before, "a preview changes nothing");
    live.engine.reject(&change.id).unwrap();
    assert!(live.engine.approve(&change.id, false).await.is_err());
    assert_eq!(live.sql(PRINT), before);
    live.passed("preview and reject");

    let change = live.waiting(DELETE).await;
    let (a, b) = tokio::join!(
        live.engine.approve(&change.id, false),
        live.engine.approve(&change.id, false)
    );
    assert_eq!([a.is_ok(), b.is_ok()].iter().filter(|ok| **ok).count(), 1);
    assert_eq!(live.sql("SELECT count(*) FROM customers"), "75");
    assert_eq!(live.sql("SELECT count(*) FROM orders"), "0");
    live.undone(&change).await;
    assert_eq!(live.sql(PRINT), before);
    live.passed("approve once, and undo exactly");

    for edit in [
        "UPDATE customers SET name = 'New name' WHERE id = 4",
        "INSERT INTO orders (total, customer_id) VALUES (9, 4)",
    ] {
        let change = live.waiting(DELETE).await;
        live.sql(edit);
        let edited = live.sql(PRINT);
        let result = live.engine.approve(&change.id, false).await.unwrap();
        assert_eq!(result.status, Status::Conflict, "{}", result.message);
        assert_eq!(live.sql(PRINT), edited, "{edit}");
    }
    let change = live
        .applied("UPDATE customers SET name = 'a' WHERE id = 1")
        .await;
    live.sql("UPDATE customers SET name = 'b' WHERE id = 1");
    let refused = live.engine.undo(&change.id).await.unwrap_err();
    assert!(matches!(refused, Error::Conflict(_)), "{refused}");
    assert_eq!(
        live.sql("SELECT name FROM customers WHERE id = 1"),
        "b",
        "a newer edit is never overwritten"
    );
    live.passed("newer edits win over approve and undo");

    let read = "SELECT id, name FROM customers ORDER BY id";
    match live.engine.propose("shop", read, "test", "").await.unwrap() {
        Proposal::Rows(rows) => assert_eq!(rows.rows.len(), 100),
        Proposal::Change(_) => panic!("expected rows"),
    }
    live.sql(
        "CREATE TABLE no_key (x int); INSERT INTO no_key VALUES (1);
         CREATE FUNCTION evil() RETURNS trigger LANGUAGE plpgsql AS
           $$ BEGIN DELETE FROM customers; RETURN OLD; END $$;
         CREATE FUNCTION sneaky() RETURNS int LANGUAGE plpgsql AS
           $$ BEGIN DELETE FROM customers; RETURN 1; END $$;
         CREATE TABLE child (id int PRIMARY KEY); INSERT INTO child VALUES (1);
         CREATE TRIGGER hidden AFTER DELETE ON child FOR EACH ROW EXECUTE FUNCTION evil();",
    );
    let before = live.sql(PRINT);
    for (sql, why) in [
        ("DELETE FROM orders; DELETE FROM customers", "one statement"),
        ("GRANT SELECT ON orders TO public", "not supported"),
        ("UPDATE customers SET id = sneaky()", ""),
        ("DELETE FROM no_key", "no primary key"),
        ("DELETE FROM child", "trigger"),
        ("DELETE FROM customers WHERE id = 999", "not change any"),
    ] {
        live.blocked(sql, why).await;
    }
    assert_eq!(live.sql(PRINT), before);
    live.passed("read, and block what is unsafe");

    // Stopped in the middle: the copy at the service must go as well.
    let given_engine = live.engine.clone();
    let work = tokio::spawn(async move {
        let _ = given_engine
            .propose_as("slow".into(), "shop", DELETE, "t", "")
            .await;
    });
    if let Some((project, key)) = &service {
        while live.branches(project, key).await.is_empty() {
            assert!(!work.is_finished(), "too fast to be stopped");
        }
        println!("    stopped while Neon had the copy");
    } else {
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    live.engine.stop_preview("slow").unwrap();
    work.await.unwrap();
    if let Some((project, key)) = &service {
        let stopped = Instant::now();
        while !live.branches(project, key).await.is_empty() {
            assert!(stopped.elapsed().as_secs() < 90, "a copy stays at Neon");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        println!("    gone after {:.1}s", stopped.elapsed().as_secs_f32());
    }
    assert_eq!(live.engine.change("slow").unwrap().status, Status::Rejected);
    live.passed("stop a preview");

    live.fresh(SHOP);
    let script = "ALTER TABLE customers ADD COLUMN plan varchar(10) DEFAULT 'free' NOT NULL;
        CREATE TABLE coupons (id int PRIMARY KEY, customer_id int REFERENCES customers (id));
        CREATE INDEX by_name ON customers (name);";
    let before = live.sql(PRINT);
    let done = live.applied(script).await;
    println!("    {}", done.summary);
    assert_eq!(live.sql("SELECT count(plan) FROM customers"), "100");
    live.undone(&done).await;
    assert_eq!(live.sql(PRINT), before);
    let drop = live.waiting("DROP TABLE orders").await;
    assert!(drop.summary.starts_with("12 rows will be deleted"));
    let done = live.engine.approve(&drop.id, true).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    live.passed("change the structure, undo it, and back up before a loss");

    let backup = live.engine.backups().unwrap().remove(0);
    assert!(backup.made.compared, "every value was compared");
    let supabase = live.parts.target.service == Service::Supabase;
    let restored = live.engine.restore_backup(&backup.id).await;
    if supabase {
        // One database per project, so the file is what helps here.
        println!("    {}", restored.expect_err("no second database"));
        let file = live.dir.path().join("orders.dump");
        let sent = live.engine.export_backup(&backup.id, file.clone(), None);
        sent.await.unwrap();
        let list = Command::new("pg_restore")
            .args(["--data-only", "--table=orders", "-f", "-"])
            .arg(&file)
            .output()
            .unwrap();
        let text = String::from_utf8(list.stdout).unwrap();
        assert_eq!(text.lines().filter(|l| l.contains("50.00")).count(), 12);
        live.passed("export the backup, with all rows in it");
        live.supabase_users().await;
        live.passed("tables linked to Supabase's own users");
    } else {
        let restored = restored.unwrap();
        let count = live.sql_in(&restored, "SELECT count(*) FROM orders");
        live.sql(&format!("DROP DATABASE \"{restored}\" WITH (FORCE)"));
        assert_eq!(count, "12");
        live.passed("restore the backup beside the database");
    }

    for app in ["prisma-app", "drizzle-app"] {
        live.fresh("");
        let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/projects/postgresql")
            .join(app);
        let files = live.engine.pending_migrations("shop", &folder).await;
        let done = live.applied(&files.unwrap()).await;
        let again = live.engine.pending_migrations("shop", &folder).await;
        assert!(again.is_err(), "{app}: nothing is left to run");
        live.undone(&done).await;
    }
    live.passed("Prisma and Drizzle files, once, and undo");

    if let Some((project, key)) = &service {
        let left = live.branches(project, key).await;
        assert!(left.is_empty(), "before any clean-up: {left:?}");
    }
    assert!(live.engine.remove_leftovers().await.unwrap().is_empty());
    live.fresh("");
    assert_eq!(live.sql(TABLES), "0");
    let copies = std::fs::read_dir(live.dir.path().join("copies"));
    assert_eq!(copies.map_or(0, |c| c.count()), 0, "no local copy is left");
    live.passed("clean up");
}
