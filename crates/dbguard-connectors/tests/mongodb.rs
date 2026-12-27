//! The whole safety list, run on a real MongoDB replica set.
//! `mongod` must be installed or on the PATH. Each test starts its own server
//! and deletes it afterwards.

mod common;

use std::{
    fs,
    net::TcpListener,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::Duration,
};

use bson::{Bson, Document, RawDocumentBuf, doc, oid::ObjectId};
use common::{
    MemorySecrets,
    network::{certificate, only_mine},
};
use dbguard_connectors::Connectors;
use dbguard_core::{
    Error,
    connector::Login,
    engine::{Engine, Proposal},
    model::{Change, Connection, DatabaseKind, Status, Target, UserLink, Value},
    store::Store,
};
use futures_util::TryStreamExt;
use mongodb::{Client, Database};
use serde_json::json;
use tempfile::TempDir;

const PASSWORD: &str = "pass-word: 123/@";

struct Server {
    process: Child,
    port: u16,
    folder: TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

fn mongod() -> &'static str {
    let brew = "/opt/homebrew/opt/mongodb-community/bin/mongod";
    if fs::exists(brew).unwrap() {
        brew
    } else {
        "mongod"
    }
}

impl Server {
    /// With `replica`, a replica set of one member that asks for a password.
    async fn start(replica: bool) -> (Self, Database) {
        let folder = TempDir::new().unwrap();
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut command = Command::new(mongod());
        command
            .arg("--dbpath")
            .arg(folder.path())
            .args(["--bind_ip", "127.0.0.1", "--nounixsocket"])
            .args(["--wiredTigerCacheSizeGB", "0.25", "--oplogSize", "64"])
            .args(["--port", &port.to_string()]);
        if replica {
            let key = folder.path().join("key");
            fs::write(&key, "dGVzdGtleQ==").unwrap();
            only_mine(&key);
            command.args(["--replSet", "rs"]).arg("--keyFile").arg(&key);
            // Encrypted connections must also show a certificate.
            certificate(folder.path(), "db", "DNS:another-name");
            certificate(folder.path(), "client", "DNS:client");
            let both = ["db.pem", "db.key"].map(|f| fs::read(folder.path().join(f)).unwrap());
            fs::write(folder.path().join("db-both"), both.concat()).unwrap();
            command
                .args(["--tlsMode", "allowTLS", "--tlsCertificateKeyFile"])
                .arg(folder.path().join("db-both"))
                .arg("--tlsCAFile")
                .arg(folder.path().join("ca.pem"));
        }
        let process = command
            .stdout(Stdio::null())
            .spawn()
            .expect("mongod is needed for this test");
        let server = Self {
            process,
            port,
            folder,
        };
        let address = format!("mongodb://127.0.0.1:{port}/?directConnection=true");
        let client = Client::with_uri_str(&address).await.unwrap();
        let admin = client.database("admin");
        if !replica {
            admin.run_command(doc! { "ping": 1 }).await.unwrap();
            return (server, client.database("shop"));
        }
        let members = [doc! { "_id": 0, "host": format!("127.0.0.1:{port}") }];
        let set = doc! { "replSetInitiate": { "_id": "rs", "members": &members[..] } };
        admin.run_command(set).await.unwrap();
        let user = doc! { "createUser": "owner", "pwd": PASSWORD, "roles": ["root"] };
        for _ in 0..100 {
            if admin.run_command(user.clone()).await.is_ok() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let mut options = mongodb::options::ClientOptions::parse(&address)
            .await
            .unwrap();
        options.credential = Some(
            mongodb::options::Credential::builder()
                .username("owner".to_owned())
                .password(PASSWORD.to_owned())
                .build(),
        );
        let client = Client::with_options(options).unwrap();
        (server, client.database("shop"))
    }

    fn connection(&self, user: &str) -> Connection {
        Connection {
            id: String::new(),
            name: "shop".into(),
            kind: DatabaseKind::Mongodb,
            target: Target {
                host: "127.0.0.1".into(),
                port: self.port,
                database: "shop".into(),
                user: user.into(),
                links: vec![UserLink {
                    table: "orders".into(),
                    column: "customerId".into(),
                    parent: "customers".into(),
                    parent_column: "_id".into(),
                }],
                ..Target::default()
            },
            allow_reads: true,
            allow_structure: true,
            environment: None,
            rules: Default::default(),
        }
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

fn login(password: &str) -> Login {
    Login {
        password: Some(password.into()),
        token: None,
    }
}

struct Shop {
    db: Database,
    engine: Engine,
    dir: TempDir,
    server: Server,
}

impl Shop {
    async fn new() -> Self {
        let (server, db) = Server::start(true).await;
        let customers = (1..=100)
            .map(|i| doc! { "_id": i, "name": format!("Customer {i}"), "active": i % 4 != 0 });
        let orders = (1..=100)
            .filter(|i| i % 8 == 0)
            .map(|i| doc! { "total": 50.5, "customerId": i });
        db.collection("customers")
            .insert_many(customers)
            .await
            .unwrap();
        db.collection("orders").insert_many(orders).await.unwrap();
        let dir = TempDir::new().unwrap();
        let engine = engine(&dir);
        engine
            .add_connection(server.connection("owner"), login(PASSWORD))
            .await
            .unwrap();
        Self {
            db,
            engine,
            dir,
            server,
        }
    }

    /// Every stored byte.
    async fn dump(&self, collection: &str) -> Vec<RawDocumentBuf> {
        self.db
            .collection::<RawDocumentBuf>(collection)
            .find(doc! {})
            .sort(doc! { "_id": 1 })
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap()
    }

    async fn propose(&self, request: serde_json::Value) -> Change {
        let text = request.to_string();
        match self.engine.propose("shop", &text, "test", "").await {
            Ok(Proposal::Change(change)) => *change,
            Ok(Proposal::Rows(_)) => panic!("expected a change"),
            Err(e) => panic!("{text}: {e}"),
        }
    }

    async fn waiting(&self, request: serde_json::Value) -> Change {
        let change = self.propose(request).await;
        assert_eq!(change.status, Status::Waiting, "{}", change.message);
        change
    }

    async fn applied(&self, request: serde_json::Value) -> Change {
        let id = self.waiting(request).await.id;
        let change = self.engine.approve(&id, false).await.unwrap();
        assert_eq!(change.status, Status::Applied, "{}", change.message);
        change
    }

    async fn blocked(&self, request: serde_json::Value, why: &str) {
        let change = self.propose(request.clone()).await;
        assert_eq!(change.status, Status::Blocked, "{request}");
        assert!(
            change.message.contains(why),
            "{request}: {}",
            change.message
        );
    }

    fn no_copies_left(&self) {
        let copies = self.dir.path().join("copies");
        let left = fs::read_dir(copies).map_or(0, Iterator::count);
        assert_eq!(left, 0);
    }
}

fn delete_inactive() -> serde_json::Value {
    json!({ "collection": "customers", "operation": "deleteMany", "filter": { "active": false } })
}

fn set(id: i32, name: &str) -> serde_json::Value {
    json!({ "collection": "customers", "operation": "updateOne",
            "filter": { "_id": id }, "update": { "$set": { "name": name } } })
}

#[tokio::test]
async fn preview_reject_apply_once_and_undo() {
    let shop = Shop::new().await;
    let before = [shop.dump("customers").await, shop.dump("orders").await];

    let change = shop.waiting(delete_inactive()).await;
    assert_eq!(change.summary, "25 rows will be deleted from customers.");
    let preview = change.preview.unwrap();
    assert_eq!(preview.impacts.len(), 1);
    assert!(preview.impacts[0].starts_with("12 documents in orders will point to nothing"));
    assert_eq!(shop.dump("customers").await, before[0]);
    shop.no_copies_left();

    let rejected = shop.engine.reject(&change.id).unwrap();
    assert_eq!(rejected.status, Status::Rejected);
    assert!(shop.engine.approve(&change.id, false).await.is_err());
    assert_eq!(shop.dump("customers").await, before[0]);

    let id = shop.waiting(delete_inactive()).await.id;
    let (one, two) = tokio::join!(
        shop.engine.approve(&id, false),
        shop.engine.approve(&id, false)
    );
    assert!(one.is_ok() != two.is_ok());
    assert_eq!(shop.dump("customers").await.len(), 75);
    assert_eq!(shop.dump("orders").await, before[1]);

    let undone = shop.engine.undo(&id).await.unwrap();
    assert_eq!(undone.status, Status::Undone);
    assert_eq!(shop.dump("customers").await, before[0]);
    assert!(shop.engine.undo(&id).await.is_err());

    // An agent may leave the _id out. The user approves the one they saw.
    let new = json!({ "collection": "customers", "operation": "insertMany",
                      "documents": [{ "name": "New" }, { "name": "Newer" }] });
    let change = shop.waiting(new).await;
    let row = change.preview.as_ref().unwrap().tables[0].rows[0].clone();
    shop.engine.approve(&change.id, false).await.unwrap();
    let Value::Text(id) = &row.after.unwrap()[0] else {
        panic!("expected an id")
    };
    let id = ObjectId::parse_str(id).unwrap();
    let customers = shop.db.collection::<Document>("customers");
    let found = customers.find_one(doc! { "_id": id }).await.unwrap();
    assert_eq!(found.unwrap().get_str("name").unwrap(), "New");
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!(shop.dump("customers").await, before[0]);

    // Reading.
    let find = json!({ "collection": "customers", "operation": "find", "sort": { "_id": -1 } });
    let rows = shop
        .engine
        .propose("shop", &find.to_string(), "test", "")
        .await;
    let Ok(Proposal::Rows(rows)) = rows else {
        panic!("expected rows")
    };
    assert_eq!((rows.rows.len(), rows.truncated), (100, false));
    assert_eq!(rows.rows[0][0], Value::Int("100".into()));
    let schema = shop.engine.schema("shop").await.unwrap();
    assert_eq!(schema.len(), 2);
    assert_eq!(schema[1].links[0].references_table, "customers");
}

#[tokio::test]
async fn newer_edits_are_never_overwritten() {
    let shop = Shop::new().await;
    let customers = shop.db.collection::<Document>("customers");
    let edit = |id: i32, name: &str| {
        let work = customers.update_one(doc! { "_id": id }, doc! { "$set": { "name": name } });
        async move { work.await.unwrap() }
    };

    // Changed between the preview and the approval.
    let id = shop.waiting(set(1, "a")).await.id;
    edit(1, "someone else").await;
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict);

    // One more order points to a deleted customer than the user was told.
    let id = shop.waiting(delete_inactive()).await.id;
    let orders = shop.db.collection::<Document>("orders");
    orders.insert_one(doc! { "customerId": 8 }).await.unwrap();
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict);
    assert_eq!(shop.dump("customers").await.len(), 100);

    // Another program is in the middle of changing the same document.
    let id = shop.waiting(set(2, "b")).await.id;
    let mut session = shop.db.client().start_session().await.unwrap();
    session.start_transaction().await.unwrap();
    customers
        .update_one(doc! { "_id": 2 }, doc! { "$set": { "x": 1 } })
        .session(&mut session)
        .await
        .unwrap();
    let change = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(change.status, Status::Conflict, "{}", change.message);
    session.abort_transaction().await.unwrap();

    // Changed after the approval.
    let id = shop.applied(set(3, "c")).await.id;
    edit(3, "newer").await;
    assert!(matches!(
        shop.engine.undo(&id).await,
        Err(Error::Conflict(_))
    ));
    let three = customers.find_one(doc! { "_id": 3 }).await.unwrap();
    assert_eq!(three.unwrap().get_str("name").unwrap(), "newer");

    // A newer document points to the one that undo would remove.
    let new =
        json!({ "collection": "customers", "operation": "insertOne", "document": { "_id": 500 } });
    let id = shop.applied(new).await.id;
    orders.insert_one(doc! { "customerId": 500 }).await.unwrap();
    let refused = shop.engine.undo(&id).await.unwrap_err().to_string();
    assert!(refused.contains("depend"), "{refused}");
    shop.no_copies_left();
}

#[tokio::test]
async fn every_type_survives_apply_and_undo() {
    let shop = Shop::new().await;
    let odd = doc! {
        "_id": { "b": 1, "a": 2_i64 },
        "z": i64::MAX, "a": 0.1, "nan": f64::NAN, "minus": -0.0, "null": Bson::Null,
        "decimal": Bson::Decimal128("1.10".parse().unwrap()),
        "when": bson::DateTime::from_millis(-1), "oid": ObjectId::new(),
        "bytes": bson::Binary { subtype: bson::spec::BinarySubtype::Generic, bytes: vec![0, 255] },
        "uuid": bson::Uuid::new(), "re": bson::Regex { pattern: "a".try_into().unwrap(), options: "i".try_into().unwrap() },
        "list": [1, 2_i64, "x", [Bson::Null]], "emoji": "héllo 👋\n", "deep": { "y": 1, "x": { "k": true } },
        "stamp": bson::Timestamp { time: 5, increment: 1 }, "low": Bson::MinKey,
    };
    let things = shop.db.collection::<Document>("things");
    things.insert_one(odd).await.unwrap();
    things
        .insert_one(doc! { "_id": "1", "n": 1 })
        .await
        .unwrap();
    things.insert_one(doc! { "_id": 1, "n": 1 }).await.unwrap();
    let before = shop.dump("things").await;

    for (operation, extra) in [
        ("deleteMany", json!({})),
        (
            "updateMany",
            json!({ "$rename": { "z": "last" }, "$unset": { "null": "" }, "$set": { "deep.x.k": { "$numberLong": "9223372036854775807" } } }),
        ),
        (
            "updateMany",
            json!({ "$push": { "list": { "$each": [{ "$date": "2026-01-01T00:00:00Z" }] } } }),
        ),
    ] {
        let mut request = json!({ "collection": "things", "operation": operation, "filter": {} });
        if operation == "updateMany" {
            request["update"] = extra;
            request["filter"] = json!({ "list": { "$exists": true } });
        }
        let id = shop.applied(request).await.id;
        assert_ne!(shop.dump("things").await, before);
        shop.engine.undo(&id).await.unwrap();
        assert_eq!(shop.dump("things").await, before);
    }
}

#[tokio::test]
async fn unsafe_requests_and_servers_are_blocked() {
    let shop = Shop::new().await;
    let db = &shop.db;
    db.create_collection("logs")
        .capped(true)
        .size(4096)
        .await
        .unwrap();
    db.create_collection("view")
        .view_on("customers".to_owned())
        .pipeline([])
        .await
        .unwrap();
    db.create_collection("strict")
        .validator(doc! { "n": { "$type": "int" } })
        .await
        .unwrap();
    let unique = mongodb::IndexModel::builder()
        .keys(doc! { "email": 1 })
        .options(
            mongodb::options::IndexOptions::builder()
                .unique(true)
                .sparse(true)
                .build(),
        )
        .build();
    let customers = db.collection::<Document>("customers");
    customers.create_index(unique).await.unwrap();
    db.collection::<Document>("strict")
        .insert_one(doc! { "n": 1 })
        .await
        .unwrap();
    let before = shop.dump("customers").await;

    let everything = |collection: &str| json!({ "collection": collection, "operation": "deleteMany", "filter": {} });
    shop.blocked(everything("logs"), "not a normal collection")
        .await;
    shop.blocked(everything("view"), "not a normal collection")
        .await;
    shop.blocked(everything("nothing"), "no collection").await;
    shop.blocked(set(12345, "x"), "would not change any").await;
    shop.blocked(
        json!({ "collection": "strict", "operation": "updateMany", "filter": {}, "update": { "$set": { "n": "x" } } }),
        "validation",
    )
    .await;
    shop.blocked(
        json!({ "collection": "customers", "operation": "updateMany", "filter": {}, "update": { "$set": { "email": "same" } } }),
        "duplicate key",
    )
    .await;
    shop.blocked(
        json!({ "collection": "customers", "operation": "deleteOne", "filter": { "active": false } }),
        "more than one",
    )
    .await;
    shop.blocked(
        json!({ "collection": "customers", "operation": "deleteMany", "filter": { "$where": "true" } }),
        "$where",
    )
    .await;
    assert_eq!(shop.dump("customers").await, before);
    shop.no_copies_left();

    let dir = TempDir::new().unwrap();
    let other = engine(&dir);
    let wrong = other
        .add_connection(shop.server.connection("owner"), login("wrong"))
        .await;
    assert!(wrong.is_err_and(|e| !e.to_string().contains("wrong")));
    let (alone, _db) = Server::start(false).await;
    let refused = other
        .add_connection(alone.connection(""), Login::default())
        .await;
    assert!(refused.is_err_and(|e| e.to_string().contains("replica set")));
    let mut far = shop.server.connection("owner");
    far.target.host = "db.example.com".into();
    let refused = other.add_connection(far, login(PASSWORD)).await;
    assert!(refused.is_err_and(|e| e.to_string().contains("encryption")));

    // The password is only in the keychain.
    for file in fs::read_dir(shop.dir.path()).unwrap().flatten() {
        if file.path().is_file() {
            let bytes = fs::read(file.path()).unwrap();
            let secret = PASSWORD.as_bytes();
            assert!(!bytes.windows(secret.len()).any(|w| w == secret));
        }
    }
}

#[tokio::test]
async fn leftover_copies_are_removed_after_a_crash() {
    let shop = Shop::new().await;
    let copy = shop.dir.path().join("copies/dbguard-copy-crashed");
    let data = copy.join("data");
    fs::create_dir_all(&data).unwrap();
    let mut process = Command::new(mongod())
        .arg("--dbpath")
        .arg(&data)
        .arg("--pidfilepath")
        .arg(copy.join("server.pid"))
        .args(["--port", "0", "--bind_ip", "127.0.0.1", "--nounixsocket"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if fs::read_to_string(copy.join("server.pid")).is_ok_and(|p| !p.is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(process.try_wait().unwrap().is_none());
    assert!(shop.engine.remove_leftovers().await.unwrap().is_empty());
    process.wait().unwrap();
    shop.no_copies_left();
}

/// As with a private address of Atlas or a gateway: the certificate is for
/// another name, and the server asks for one from DBGuard too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn works_encrypted_with_client_certificates() {
    let shop = Shop::new().await;
    let path = |name: &str| shop.server.folder.path().join(name).display().to_string();
    let mut secure = shop.server.connection("owner");
    secure.name = "secure".into();
    secure.target.tls = true;
    secure.target.ca_file = path("ca.pem");
    secure.target.ca_only = true;
    secure.target.client_cert = path("client.pem");
    secure.target.client_key = path("client.key");

    let mut strict = secure.clone();
    strict.target.ca_only = false;
    let mut silent = secure.clone();
    silent.target.client_cert = String::new();
    silent.target.client_key = String::new();
    let mut stranger = secure.clone();
    stranger.target.ca_file = String::new();
    for wrong in [strict, silent, stranger] {
        let target = format!("{:?}", wrong.target);
        let add = shop.engine.add_connection(wrong, login(PASSWORD)).await;
        assert!(add.is_err(), "{target}");
    }

    shop.engine
        .add_connection(secure, login(PASSWORD))
        .await
        .unwrap();
    let before = shop.dump("customers").await;
    let text = delete_inactive().to_string();
    let change = match shop.engine.propose("secure", &text, "test", "").await {
        Ok(Proposal::Change(change)) => *change,
        other => panic!("{:?}", other.err()),
    };
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let change = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(change.status, Status::Applied, "{}", change.message);
    assert_eq!(shop.dump("customers").await.len(), 75);
    shop.engine.undo(&change.id).await.unwrap();
    assert_eq!(shop.dump("customers").await, before);
    shop.no_copies_left();
}
