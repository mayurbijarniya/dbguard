//! Online services, tested without an account. The services' APIs are played by
//! a small local server, and a "branch" is a second local database server. This
//! proves DBGuard's side only: the real services still need a real test.

mod common;

use std::sync::{Arc, Mutex};

use common::shop::{connection, engine, login, propose};
use dbguard_connectors::{
    branches::Apis,
    mysql::{Flavor, LocalServer as MysqlServer},
    postgres::LocalServer as PostgresServer,
};
use dbguard_core::model::{DatabaseKind, Service, Status, Target};
use mysql_async::prelude::Queryable;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_postgres::{Client, NoTls};

const KEY: &str = "secret-api-key";

/// What the fake service was asked, and which branches exist.
#[derive(Default)]
struct Seen {
    calls: Vec<String>,
    branches: Vec<String>,
    refuse_delete: bool,
    refuse_expiry: bool,
}

/// Answers each request with `answer(method, path, body)`.
async fn fake_api(
    key: &'static str,
    answer: impl Fn(&str, &str, Value) -> (u16, Value) + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let answer = Arc::new(answer);
    tokio::spawn(async move {
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let answer = answer.clone();
            tokio::spawn(async move {
                let mut data = Vec::new();
                loop {
                    let mut part = [0; 4096];
                    let n = stream.read(&mut part).await.unwrap();
                    data.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&data);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let head = head.to_lowercase();
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "))
                            .map_or(0, |n| n.parse().unwrap());
                        if body.len() >= length {
                            break;
                        }
                    }
                    if n == 0 {
                        return;
                    }
                }
                let text = String::from_utf8(data).unwrap();
                let (head, body) = text.split_once("\r\n\r\n").unwrap();
                let mut words = head.split(' ');
                let (method, path) = (words.next().unwrap(), words.next().unwrap());
                let allowed = head
                    .lines()
                    .any(|l| l.to_lowercase().starts_with("authorization:") && l.ends_with(key));
                let (status, value) = if allowed {
                    answer(method, path, serde_json::from_str(body).unwrap_or_default())
                } else {
                    (401, json!({}))
                };
                let body = if status == 204 {
                    String::new()
                } else {
                    value.to_string()
                };
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                stream.write_all(reply.as_bytes()).await.unwrap();
            });
        }
    });
    address
}

async fn postgres(sql: &str) -> (PostgresServer, Client, String) {
    let folder = TempDir::new().unwrap();
    let server = tokio::task::spawn_blocking(|| PostgresServer::start_in(folder))
        .await
        .unwrap()
        .unwrap();
    let host = server.target("postgres").host;
    let (db, connection) = tokio_postgres::connect(&format!("host={host} user=postgres"), NoTls)
        .await
        .unwrap();
    tokio::spawn(connection);
    db.batch_execute(sql).await.unwrap();
    (server, db, host)
}

async fn count(db: &Client, table: &str) -> i64 {
    db.query_one(&format!("SELECT count(*) FROM {table}"), &[])
        .await
        .unwrap()
        .get(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neon_previews_on_a_branch_and_deletes_it() {
    const SQL: &str = "CREATE TABLE customers (id int PRIMARY KEY, active bool NOT NULL);
        INSERT INTO customers SELECT i, i % 4 <> 0 FROM generate_series(1, 100) i";
    let ((_real, db, host), (_branch, branch_db, branch_host)) =
        tokio::join!(postgres(SQL), postgres(SQL));
    let seen = Arc::new(Mutex::new(Seen::default()));
    let (log, real_host) = (seen.clone(), host.clone());
    let neon = fake_api(KEY, move |method, path, body| {
        let mut seen = log.lock().unwrap();
        seen.calls.push(format!("{method} {path}"));
        match (method, path.split('?').next().unwrap()) {
            // As the real one answers a personal key.
            ("GET", "/projects") if !path.contains("org_id=org-1") => {
                (400, json!({ "message": "org_id is required" }))
            }
            ("GET", "/users/me/organizations") => {
                (200, json!({ "organizations": [{ "id": "org-1" }] }))
            }
            ("GET", "/projects") => (
                200,
                json!({ "projects": [{ "id": "other-1" }, { "id": "shop-1" }] }),
            ),
            ("GET", "/projects/other-1/endpoints") => (
                200,
                json!({ "endpoints": [{ "host": "elsewhere", "branch_id": "br-main" }] }),
            ),
            ("GET", "/projects/shop-1/endpoints") => (
                200,
                json!({ "endpoints": [{ "host": "other", "branch_id": "br-other" },
                                      { "host": real_host, "branch_id": "br-main" }] }),
            ),
            ("POST", "/projects/shop-1/branches")
                if seen.refuse_expiry && !body["branch"]["expires_at"].is_null() =>
            {
                (
                    400,
                    json!({ "message": "branch expiration is not available" }),
                )
            }
            ("POST", "/projects/shop-1/branches") => {
                let end = body["branch"]["expires_at"].as_str().unwrap_or_default();
                assert!(seen.refuse_expiry || end.ends_with('Z'), "{body}");
                assert_eq!(body["branch"]["parent_id"], "br-main");
                assert_eq!(body["endpoints"][0]["type"], "read_write");
                seen.branches
                    .push(body["branch"]["name"].as_str().unwrap().into());
                (
                    201,
                    json!({ "branch": { "id": "br-copy" }, "endpoints": [{ "host": branch_host }],
                            "operations": [{ "id": "op-1" }] }),
                )
            }
            ("GET", "/projects/shop-1/operations/op-1") => {
                let first = !seen.calls[..seen.calls.len() - 1]
                    .iter()
                    .any(|c| c.contains("op-1"));
                let status = if first { "running" } else { "finished" };
                (200, json!({ "operation": { "status": status } }))
            }
            ("DELETE", "/projects/shop-1/branches/br-copy") => {
                if seen.refuse_delete {
                    return (500, json!({ "message": "try later" }));
                }
                seen.branches.clear();
                (200, json!({}))
            }
            ("GET", "/projects/shop-1/branches") => {
                let mut list = vec![json!({ "id": "br-user", "name": "dbguard-preview-other-1" })];
                list.extend(
                    seen.branches
                        .iter()
                        .map(|name| json!({ "id": "br-copy", "name": name })),
                );
                (200, json!({ "branches": list }))
            }
            _ => panic!("unexpected call: {method} {path}"),
        }
    })
    .await;

    let dir = TempDir::new().unwrap();
    let engine = engine(
        &dir,
        Apis {
            neon,
            ..Apis::default()
        },
    );
    let target = Target {
        host,
        port: 5432,
        database: "postgres".into(),
        user: "postgres".into(),
        service: Service::Neon,
        ..Target::default()
    };
    let shop = connection(DatabaseKind::Postgres, target);
    engine
        .add_connection(shop, login(Some("pw"), Some(KEY)))
        .await
        .unwrap();

    let delete = "DELETE FROM customers WHERE NOT active";
    let change = propose(&engine, delete).await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    assert_eq!(change.summary, "25 rows will be deleted from customers.");
    assert_eq!(count(&branch_db, "customers").await, 75);
    assert_eq!(count(&db, "customers").await, 100);
    assert!(seen.lock().unwrap().branches.is_empty());
    engine.approve(&change.id, false).await.unwrap();
    assert_eq!(count(&db, "customers").await, 75);
    engine.undo(&change.id).await.unwrap();
    assert_eq!(count(&db, "customers").await, 100);

    // The branch is deleted after a failed preview too. This account's plan
    // cannot give branches an end.
    seen.lock().unwrap().refuse_expiry = true;
    let change = propose(&engine, "DELETE FROM customers WHERE id / 0 = 1").await;
    assert_eq!(change.status, Status::Blocked);
    assert!(seen.lock().unwrap().branches.is_empty());

    // A branch that cannot be deleted is reported, then removed at the next start.
    seen.lock().unwrap().refuse_delete = true;
    let change = propose(&engine, "DELETE FROM customers WHERE id = 1").await;
    let note = change.preview.unwrap().note;
    assert!(note.contains("could not be deleted"), "{note}");
    assert_eq!(seen.lock().unwrap().branches.len(), 1);
    seen.lock().unwrap().refuse_delete = false;
    assert!(engine.remove_leftovers().await.unwrap().is_empty());
    let seen = seen.lock().unwrap();
    assert!(seen.branches.is_empty());
    assert!(!seen.calls.iter().any(|c| c.contains("br-user")));

    // The key is only in the keychain.
    for file in std::fs::read_dir(dir.path()).unwrap().flatten() {
        if file.path().is_file() {
            let bytes = std::fs::read(file.path()).unwrap();
            assert!(!bytes.windows(KEY.len()).any(|w| w == KEY.as_bytes()));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_wrong_key_is_refused() {
    let (_server, db, host) =
        postgres("CREATE TABLE t (id int PRIMARY KEY); INSERT INTO t VALUES (1)").await;
    let neon = fake_api(KEY, |_, _, _| (200, json!({}))).await;
    let dir = TempDir::new().unwrap();
    let engine = engine(
        &dir,
        Apis {
            neon,
            ..Apis::default()
        },
    );
    let target = Target {
        host,
        port: 5432,
        database: "postgres".into(),
        user: "postgres".into(),
        service: Service::Neon,
        project: "shop-1".into(),
        ..Target::default()
    };
    let shop = connection(DatabaseKind::Postgres, target);
    let add = engine.add_connection(shop, login(None, Some("wrong-key")));
    let why = add.await.unwrap_err().to_string();
    assert!(why.contains("did not accept the API key"), "{why}");
    assert!(!why.contains("wrong-key"));
    assert_eq!(count(&db, "t").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planetscale_previews_on_a_seeded_branch() {
    async fn mysql(sql: &str) -> (MysqlServer, mysql_async::Conn, String) {
        let folder = TempDir::new().unwrap();
        let server = tokio::task::spawn_blocking(|| MysqlServer::start_in(Flavor::Mysql, folder))
            .await
            .unwrap()
            .unwrap();
        let host = server.target("shop").host;
        let options = mysql_async::OptsBuilder::default()
            .user(Some("root"))
            .socket(Some(host.clone()));
        let mut db = mysql_async::Conn::new(options).await.unwrap();
        db.query_drop("CREATE DATABASE shop; USE shop")
            .await
            .unwrap();
        db.query_drop(sql).await.unwrap();
        (server, db, host)
    }
    const SQL: &str = "CREATE TABLE customers (id int PRIMARY KEY, name varchar(9));
        INSERT INTO customers VALUES (1, 'a'), (2, 'b')";
    let ((_real, mut db, host), (_branch, mut branch_db, branch_host)) =
        tokio::join!(mysql(SQL), mysql(SQL));
    branch_db
        .query_drop("CREATE USER visitor IDENTIFIED BY 'temp-pass'; GRANT ALL ON shop.* TO visitor")
        .await
        .unwrap();
    let seen = Arc::new(Mutex::new(Seen::default()));
    let log = seen.clone();
    let planetscale = fake_api("id:token", move |method, path, body| {
        let mut seen = log.lock().unwrap();
        let path = path.split('?').next().unwrap();
        let path = path
            .strip_prefix("/organizations/acme/databases/shop/branches")
            .unwrap();
        let copy = seen.branches.first().cloned().unwrap_or_default();
        match (method, path) {
            ("GET", "/main/backups") => (
                200,
                json!({ "data": [{ "state": "running", "completed_at": null },
                                 { "state": "success", "completed_at": "2026-01-02T03:04:05Z" }] }),
            ),
            ("POST", "") => {
                assert_eq!(body["seed_data"], "last_successful_backup");
                assert_eq!(body["parent_branch"], "main");
                seen.branches.push(body["name"].as_str().unwrap().into());
                (201, json!({ "ready": false }))
            }
            ("GET", p) if p == format!("/{copy}") => (200, json!({ "ready": true })),
            ("POST", p) if p == format!("/{copy}/passwords") => (
                201,
                json!({ "access_host_url": branch_host, "username": "visitor", "plain_text": "temp-pass" }),
            ),
            ("DELETE", p) if p == format!("/{copy}") => {
                seen.branches.clear();
                (204, json!({}))
            }
            _ => panic!("unexpected call: {method} {path}"),
        }
    })
    .await;

    let dir = TempDir::new().unwrap();
    let engine = engine(
        &dir,
        Apis {
            planetscale,
            ..Apis::default()
        },
    );
    let target = Target {
        host,
        port: 3306,
        database: "shop".into(),
        user: "root".into(),
        service: Service::Planetscale,
        project: "acme/main".into(),
        ..Target::default()
    };
    let shop = connection(DatabaseKind::Mysql, target);
    engine
        .add_connection(shop, login(None, Some("id:token")))
        .await
        .unwrap();
    let change = propose(&engine, "DELETE FROM customers WHERE id = 1").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    assert!(
        change
            .preview
            .unwrap()
            .note
            .contains("2026-01-02T03:04:05Z")
    );
    assert!(seen.lock().unwrap().branches.is_empty());
    engine.approve(&change.id, false).await.unwrap();
    let left: Option<i64> = db
        .query_first("SELECT count(*) FROM customers")
        .await
        .unwrap();
    assert_eq!(left, Some(1));

    // The backup is older than the real data, so it still has row 1.
    branch_db
        .query_drop("REPLACE INTO customers VALUES (1, 'a')")
        .await
        .unwrap();
    let change = propose(&engine, "DELETE FROM customers WHERE id = 1").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let change = engine.approve(&change.id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn supabase_copies_only_the_public_schema() {
    let (_server, db, host) = postgres(
        "CREATE SCHEMA auth; CREATE SCHEMA extensions; CREATE SCHEMA supabase_functions;
         CREATE EXTENSION \"uuid-ossp\" SCHEMA extensions;
         CREATE TYPE auth.secret AS ENUM ('x');
         CREATE TABLE auth.users (id uuid PRIMARY KEY, email text, s auth.secret);
         INSERT INTO auth.users SELECT extensions.uuid_generate_v4(), 'person' || i || '@example.com'
           FROM generate_series(1, 5) i;
         CREATE FUNCTION auth.uid() RETURNS uuid LANGUAGE sql STABLE AS 'SELECT NULL::uuid';
         CREATE FUNCTION supabase_functions.http_request() RETURNS trigger LANGUAGE plpgsql
           AS 'BEGIN RAISE EXCEPTION ''the webhook ran''; END';
         CREATE TABLE profiles (id uuid PRIMARY KEY REFERENCES auth.users ON DELETE CASCADE,
           made uuid DEFAULT extensions.uuid_generate_v4(), by_user uuid DEFAULT auth.uid(), name text);
         INSERT INTO profiles SELECT id, id, id, email FROM auth.users;
         CREATE TABLE posts (id int PRIMARY KEY, profile uuid REFERENCES profiles ON DELETE CASCADE);
         INSERT INTO posts SELECT row_number() OVER (), id FROM profiles;
         ALTER TABLE profiles ENABLE ROW LEVEL SECURITY;
         CREATE POLICY own ON profiles USING (auth.uid() = id);
         CREATE VIEW people AS SELECT p.name, u.email FROM profiles p JOIN auth.users u USING (id);
         CREATE TABLE hooked (id int PRIMARY KEY);
         INSERT INTO hooked VALUES (1);
         CREATE TRIGGER hook AFTER DELETE ON hooked FOR EACH ROW
           EXECUTE FUNCTION supabase_functions.http_request();
         CREATE TABLE notes (id int PRIMARY KEY, owner uuid REFERENCES auth.users);
         COMMENT ON TABLE posts IS 'posts';",
    )
    .await;
    let dir = TempDir::new().unwrap();
    let engine = engine(&dir, Apis::default());
    let target = Target {
        host,
        port: 5432,
        database: "postgres".into(),
        user: "postgres".into(),
        service: Service::Supabase,
        ..Target::default()
    };
    engine
        .add_connection(
            connection(DatabaseKind::Postgres, target),
            login(None, None),
        )
        .await
        .unwrap();

    let change = propose(&engine, "DELETE FROM profiles WHERE name LIKE 'person1%'").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    assert_eq!(
        change.summary,
        "1 row will be deleted from profiles. 1 row will also be deleted from posts."
    );
    let applied = engine.approve(&change.id, false).await.unwrap();
    assert_eq!(applied.status, Status::Applied, "{}", applied.message);
    assert_eq!(count(&db, "posts").await, 4);
    engine.undo(&change.id).await.unwrap();
    assert_eq!(count(&db, "posts").await, 5);
    assert_eq!(count(&db, "auth.users").await, 5);

    let change = propose(&engine, "DELETE FROM hooked").await;
    assert_eq!(change.status, Status::Blocked);
    assert!(change.message.contains("trigger"), "{}", change.message);
    // Only the ids of auth.users are in the copy, and that is enough.
    let id: String = db
        .query_one("SELECT min(id::text) FROM auth.users", &[])
        .await
        .unwrap()
        .get(0);
    let change = propose(&engine, &format!("INSERT INTO notes VALUES (1, '{id}')")).await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let unknown = "INSERT INTO notes VALUES (1, '00000000-0000-0000-0000-000000000000')";
    let change = propose(&engine, unknown).await;
    assert_eq!(change.status, Status::Blocked);
    assert!(change.message.contains("foreign key"), "{}", change.message);

    // The copy lacks the other schemas, and that must not stand in the way of an undo.
    let script =
        "ALTER TABLE notes ADD COLUMN text varchar(20); CREATE INDEX by_name ON profiles (name)";
    let change = propose(&engine, script).await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let applied = engine.approve(&change.id, false).await.unwrap();
    assert_eq!(applied.status, Status::Applied, "{}", applied.message);
    let undone = engine.undo(&change.id).await.unwrap();
    assert_eq!(undone.status, Status::Undone, "{}", undone.message);
}
