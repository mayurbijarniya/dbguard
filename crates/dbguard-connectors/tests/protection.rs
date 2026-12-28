//! What happens when an agent deletes or edits DBGuard's own files.

mod common;

use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use common::{
    MemorySecrets,
    shop::{connection, login, propose},
};
use dbguard_connectors::Connectors;
use dbguard_core::{
    Result,
    check::Checked,
    connector::{
        ApprovedChange, Capabilities, Connector, ConnectorFactory, Login, RealState, SaveUndo,
    },
    engine::{Engine, Proposal},
    model::{ChangeSet, Connection, DatabaseKind, Rows, Settings, Status, Table, Target},
    safety::Safety,
    store::Store,
};
use rusqlite::{Connection as Db, params};
use tempfile::TempDir;

const DELETE: &str = "DELETE FROM customers WHERE active = 0";

struct Shop {
    dir: TempDir,
    secrets: Arc<MemorySecrets>,
    engine: Option<Engine>,
}

impl Shop {
    async fn new() -> Self {
        let mut shop = Self {
            dir: TempDir::new().unwrap(),
            secrets: Arc::default(),
            engine: None,
        };
        Db::open(shop.path("shop.db"))
            .unwrap()
            .execute_batch(include_str!("shop.sql"))
            .unwrap();
        shop.start();
        shop.engine()
            .add_connection(shop.saved("shop.db"), login(None, None))
            .await
            .unwrap();
        shop
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn saved(&self, file: &str) -> Connection {
        let path = self.path(file).to_string_lossy().into_owned();
        connection(
            DatabaseKind::Sqlite,
            Target {
                path,
                ..Target::default()
            },
        )
    }

    /// Closes DBGuard if it is open, and opens it again.
    fn start(&mut self) {
        self.engine = None;
        fs::create_dir_all(self.path("own")).unwrap();
        self.engine = Some(
            Engine::new(
                Store::open_with(
                    &self.path("own/dbguard.db"),
                    Safety::new(self.path("safety"), false),
                )
                .unwrap(),
                Arc::new(Connectors {
                    copies: self.path("copies"),
                    apis: Default::default(),
                }),
                self.secrets.clone(),
                Some(Duration::from_secs(300)),
            )
            .unwrap(),
        );
    }

    fn engine(&self) -> &Engine {
        self.engine.as_ref().unwrap()
    }

    fn customers(&self) -> i64 {
        Db::open(self.path("shop.db"))
            .unwrap()
            .query_row("SELECT count(*) FROM customers", [], |r| r.get(0))
            .unwrap()
    }

    /// Does what an agent could do to DBGuard's own file.
    fn tamper(&self, sql: &str) {
        let db = Db::open(self.path("own/dbguard.db")).unwrap();
        assert!(db.execute(sql, []).unwrap() > 0, "{sql}");
    }
}

#[tokio::test]
async fn deleted_history_comes_back_and_can_still_be_undone() {
    let mut shop = Shop::new().await;
    let before = shop.customers();
    let id = propose(shop.engine(), DELETE).await.id;
    shop.engine().approve(&id, false).await.unwrap();
    assert!(shop.customers() < before);

    shop.engine = None;
    fs::remove_dir_all(shop.path("own")).unwrap();
    fs::remove_dir_all(shop.path("copies")).ok();
    shop.start();

    assert_eq!(shop.engine().connections().unwrap().len(), 1);
    assert_eq!(shop.engine().notices().len(), 2);
    assert_eq!(shop.engine().change(&id).unwrap().status, Status::Unknown);
    let checked = shop.engine().resolve_unknown(&id).await.unwrap();
    assert_eq!(checked.status, Status::Applied);
    shop.engine().undo(&id).await.unwrap();
    assert_eq!(shop.customers(), before);

    // Nothing is restored twice.
    shop.start();
    assert_eq!(shop.engine().change(&id).unwrap().status, Status::Undone);
    assert!(shop.engine().notices().is_empty());
}

/// Windows does not let anyone delete a file that is open.
#[cfg(not(windows))]
#[tokio::test]
async fn deleted_file_is_written_again_while_running() {
    let mut shop = Shop::new().await;
    let before = shop.customers();
    let id = propose(shop.engine(), DELETE).await.id;
    shop.engine().repair().unwrap();
    assert!(shop.engine().notices().is_empty());

    fs::remove_dir_all(shop.path("own")).unwrap();
    shop.engine().repair().unwrap();
    assert_eq!(shop.engine().notices().len(), 1);
    assert_eq!(
        shop.engine().approve(&id, false).await.unwrap().status,
        Status::Applied
    );
    shop.start();
    shop.engine().undo(&id).await.unwrap();
    assert_eq!(shop.customers(), before);
}

#[tokio::test]
async fn edited_records_are_never_used() {
    let mut shop = Shop::new().await;
    let before = shop.customers();

    // Another statement in the place of the one that was previewed.
    let id = propose(shop.engine(), DELETE).await.id;
    shop.tamper("UPDATE changes SET statement = 'DELETE FROM customers'");
    assert!(shop.engine().approve(&id, false).await.is_err());
    assert_eq!(shop.customers(), before);
    shop.engine().clear_history().unwrap();
    shop.tamper("DELETE FROM changes");

    // More time to approve than DBGuard gave.
    let id = propose(shop.engine(), DELETE).await.id;
    shop.tamper("UPDATE changes SET expires_at = 1");
    let _ = shop.engine().change(&id);
    shop.tamper("UPDATE changes SET status = 'WAITING', expires_at = 99999999999999");
    let real_limit = shop.engine().change(&id).unwrap().expires_at.unwrap();
    assert!(real_limit < 99999999999999);

    // The rows of one change in the place of another's.
    let other = propose(shop.engine(), "DELETE FROM customers WHERE id = 1")
        .await
        .id;
    {
        let db = Db::open(shop.path("own/dbguard.db")).unwrap();
        db.execute(
            "UPDATE changes SET preview = (SELECT preview FROM changes WHERE id = ?1) WHERE id = ?2",
            params![id, other],
        )
        .unwrap();
    }
    assert!(shop.engine().approve(&other, false).await.is_err());
    assert_eq!(shop.customers(), before);

    // A saved address that would send the password somewhere else.
    shop.tamper("UPDATE connections SET sealed = x'00'");
    assert!(shop.engine().connection_works("shop").await.is_err());
    shop.start();
    assert!(shop.engine().connection_works("shop").await.is_ok());
    assert!(shop.engine().notices()[0].contains("edited"));

    // Without its settings, DBGuard is stricter and not looser.
    fs::remove_dir_all(shop.path("safety")).unwrap();
    shop.tamper("DELETE FROM settings");
    assert!(shop.engine().settings().unwrap().ask_who);
}

#[tokio::test]
async fn deleting_the_copy_during_a_preview_harms_nothing() {
    let shop = Shop::new().await;
    let before = shop.customers();
    let copies = shop.path("copies");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let vandal = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = fs::remove_dir_all(&copies);
            }
        })
    };
    for _ in 0..30 {
        match shop.engine().propose("shop", DELETE, "test", "").await {
            Ok(Proposal::Change(c)) if c.status == Status::Waiting => {
                assert_eq!(c.preview.unwrap().tables[0].rows.len(), 25);
                shop.engine().reject(&c.id).unwrap();
            }
            Ok(Proposal::Change(c)) => assert_eq!(c.status, Status::Blocked, "{}", c.message),
            Ok(Proposal::Rows(_)) => panic!("expected a change"),
            Err(e) => panic!("{e}"),
        }
        assert_eq!(shop.customers(), before);
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    vandal.join().unwrap();
    assert_eq!(propose(shop.engine(), DELETE).await.status, Status::Waiting);
}

#[tokio::test]
async fn damaged_file_is_set_aside() {
    let mut shop = Shop::new().await;
    shop.engine = None;
    fs::write(
        shop.path("own/dbguard.db"),
        "not a database at all".repeat(100),
    )
    .unwrap();
    let _ = fs::remove_file(shop.path("own/dbguard.db-wal"));
    shop.start();
    assert_eq!(shop.engine().connections().unwrap().len(), 1);
    let kept = fs::read_dir(shop.path("own")).unwrap().flatten();
    assert!(
        kept.into_iter()
            .any(|f| f.file_name().to_string_lossy().contains("unreadable"))
    );

    // A lost key means that nothing can be read, which must be said.
    shop.secrets = Arc::default();
    shop.start();
    assert!(shop.engine().connections().unwrap().is_empty());
    assert!(shop.engine().notices().iter().any(|n| n.contains("key")));
}

#[tokio::test]
async fn pausing_editing_and_limits() {
    let shop = Shop::new().await;
    let engine = shop.engine();
    let id = engine.connections().unwrap()[0].id.clone();

    // A new address makes older previews worthless.
    fs::copy(shop.path("shop.db"), shop.path("second.db")).unwrap();
    let waiting = propose(engine, DELETE).await.id;
    let second = shop.saved("second.db").target;
    let missing = shop.saved("missing.db").target;
    let same = login(None, None);
    assert!(
        engine
            .update_connection(&id, "shop", missing, same.clone())
            .await
            .is_err()
    );
    assert_eq!(engine.change(&waiting).unwrap().status, Status::Waiting);
    engine
        .update_connection(&id, "shop", second, same)
        .await
        .unwrap();
    assert_eq!(engine.change(&waiting).unwrap().status, Status::Rejected);
    assert!(engine.approve(&waiting, false).await.is_err());

    for i in 1..=20 {
        propose(engine, &format!("DELETE FROM customers WHERE id = {i}")).await;
    }
    let refused = engine.propose("shop", DELETE, "test", "").await;
    assert!(
        refused
            .err()
            .unwrap()
            .to_string()
            .contains("already waiting")
    );

    let paused = Settings {
        paused: true,
        ..engine.settings().unwrap()
    };
    engine.save_settings(&paused).unwrap();
    for sql in [DELETE, "SELECT * FROM customers"] {
        let refused = engine.propose("shop", sql, "test", "").await;
        assert!(refused.err().unwrap().to_string().contains("paused"));
    }
    assert!(engine.schema_for_agent("shop").await.is_err());
    assert!(engine.schema("shop").await.is_ok());

    let removed = engine.changes(1).unwrap()[0].id.clone();
    engine.remove_connection(&id).await.unwrap();
    assert_eq!(engine.change(&removed).unwrap().status, Status::Rejected);
    let tidy = Settings {
        paused: false,
        keep_days: Some(1),
        ..paused
    };
    engine.save_settings(&tidy).unwrap();
    assert_eq!(engine.changes(100).unwrap().len(), 21); // all from today
}

#[tokio::test]
async fn saved_files_hold_no_rows_or_addresses() {
    let shop = Shop::new().await;
    let id = propose(shop.engine(), DELETE).await.id;
    shop.engine().approve(&id, false).await.unwrap();
    for folder in ["own", "safety"] {
        for file in fs::read_dir(shop.path(folder)).unwrap().flatten() {
            if file.path().is_dir() {
                continue; // the backups, which have a test of their own
            }
            let bytes = fs::read(file.path()).unwrap();
            for secret in ["shop.db", "Customer 4"] {
                let found = bytes.windows(secret.len()).any(|w| w == secret.as_bytes());
                assert!(!found, "{secret} is readable in {:?}", file.path());
            }
        }
    }
}

#[cfg(target_os = "macos")]
#[test]
fn locked_copies_survive_rm() {
    let dir = TempDir::new().unwrap();
    let folder = dir.path().join("safety");
    let vault = dbguard_core::vault::Vault::open(&MemorySecrets::default()).unwrap();
    let safety = Safety::new(folder.clone(), true);
    safety.save(&vault, "undo-1", &"first").unwrap();
    safety.save(&vault, "undo-1", &"second").unwrap(); // DBGuard itself can
    let status = std::process::Command::new("rm")
        .arg("-rf")
        .arg(&folder)
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(!status.success());
    let saved: Option<String> = safety.load(&vault, "undo-1");
    assert_eq!(saved.as_deref(), Some("second"));
    safety.remove("undo-1").unwrap();
    assert!(safety.names().is_empty());
}

/// A database whose preview never answers when the change names `stuck`.
struct Stuck {
    real: Box<dyn Connector>,
    cleaned: Arc<AtomicBool>,
}

#[async_trait::async_trait]
impl Connector for Stuck {
    fn capabilities(&self) -> Capabilities {
        self.real.capabilities()
    }
    fn check(&self, statement: &str) -> Result<Checked> {
        self.real.check(statement)
    }
    async fn test(&self) -> Result<String> {
        self.real.test().await
    }
    async fn read_schema(&self) -> Result<Vec<Table>> {
        self.real.read_schema().await
    }
    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows> {
        self.real.read_rows(query, limit).await
    }
    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        if change.sql().contains("stuck") {
            std::future::pending::<()>().await;
        }
        self.real.preview(change).await
    }
    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        self.real.apply(change, save_undo).await
    }
    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        self.real.undo(applied).await
    }
    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        self.real.real_state(applied).await
    }
    async fn remove_leftovers(&self) -> Result<()> {
        self.cleaned.store(true, Ordering::Relaxed);
        self.real.remove_leftovers().await
    }
}

struct Stucks(Connectors, Arc<AtomicBool>);

impl ConnectorFactory for Stucks {
    fn open(&self, connection: &Connection, login: Login) -> Result<Box<dyn Connector>> {
        Ok(Box::new(Stuck {
            real: self.0.open(connection, login)?,
            cleaned: self.1.clone(),
        }))
    }
}

#[tokio::test]
async fn a_preview_that_never_ends_does_not_block_the_next_one() {
    let shop = Shop::new().await;
    let cleaned = Arc::new(AtomicBool::new(false));
    let connectors = Connectors {
        copies: shop.path("copies"),
        apis: Default::default(),
    };
    fs::create_dir_all(shop.path("second")).unwrap();
    let engine = Engine::new(
        Store::open_with(
            &shop.path("second/dbguard.db"),
            Safety::new(shop.path("second-safety"), false),
        )
        .unwrap(),
        Arc::new(Stucks(connectors, cleaned.clone())),
        shop.secrets.clone(),
        Some(Duration::from_secs(300)),
    )
    .unwrap()
    .with_preview_time(Duration::from_secs(2));
    engine
        .add_connection(shop.saved("shop.db"), login(None, None))
        .await
        .unwrap();

    let stuck = "DELETE FROM customers WHERE name = 'stuck'";
    let (first, second) = tokio::join!(propose(&engine, stuck), propose(&engine, DELETE));
    assert_eq!(first.status, Status::Blocked);
    assert!(first.message.contains("too long"), "{}", first.message);
    assert!(cleaned.load(Ordering::Relaxed));
    assert_eq!(second.status, Status::Waiting, "{}", second.message);
}

#[tokio::test]
async fn the_user_can_stop_a_preview() {
    let shop = Shop::new().await;
    let cleaned = Arc::new(AtomicBool::new(false));
    let connectors = Connectors {
        copies: shop.path("copies"),
        apis: Default::default(),
    };
    fs::create_dir_all(shop.path("third")).unwrap();
    let store = Store::open(&shop.path("third/dbguard.db")).unwrap();
    let factory = Arc::new(Stucks(connectors, cleaned.clone()));
    let time = Some(Duration::from_secs(300));
    let engine = Arc::new(Engine::new(store, factory, shop.secrets.clone(), time).unwrap());
    engine
        .add_connection(shop.saved("shop.db"), login(None, None))
        .await
        .unwrap();
    let send = |id: &'static str| {
        let engine = engine.clone();
        tokio::spawn(async move {
            let sql = "DELETE FROM customers WHERE name = 'stuck'";
            let _ = engine.propose_as(id.into(), "shop", sql, "test", "").await;
        })
    };
    // One is running, and the other waits for its turn.
    let running = send("one");
    while engine
        .change("one")
        .map_or(true, |c| c.status != Status::Previewing)
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let waiting = send("two");
    while engine.stop_preview("two").is_err() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    waiting.await.unwrap();
    engine.stop_preview("one").unwrap();
    running.await.unwrap();
    for id in ["one", "two"] {
        let change = engine.change(id).unwrap();
        assert_eq!(change.status, Status::Rejected);
        assert!(change.message.contains("stopped"), "{}", change.message);
    }
    assert!(cleaned.load(Ordering::Relaxed));
    assert!(engine.stop_preview("one").is_err(), "it is finished");
    assert_eq!(propose(&engine, DELETE).await.status, Status::Waiting);
}
