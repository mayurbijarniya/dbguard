//! Several people and agents at once, crashes, full disks and lost keychains.

mod common;

use std::{fs, path::PathBuf, sync::Arc, time::Duration};

use common::{
    MemorySecrets,
    shop::{connection, login, propose},
};
use dbguard_connectors::Connectors;
use dbguard_core::{
    Error, Result,
    connector::Secrets,
    engine::{Engine, Proposal},
    model::{DatabaseKind, Status, Target},
    rules::Rules,
    safety::Safety,
    store::{Search, Store},
};
use rusqlite::Connection as Db;
use tempfile::TempDir;

const DELETE: &str = "DELETE FROM customers WHERE active = 0";

struct Shop {
    dir: TempDir,
    secrets: Arc<MemorySecrets>,
    engine: Arc<Engine>,
}

impl Shop {
    async fn new() -> Self {
        Self::with(include_str!("shop.sql")).await
    }

    async fn with(sql: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("shop.db");
        Db::open(&path).unwrap().execute_batch(sql).unwrap();
        let secrets = Arc::<MemorySecrets>::default();
        let engine = Self::open(&dir, dir.path().join("copies"), secrets.clone()).unwrap();
        let target = Target {
            path: path.to_string_lossy().into_owned(),
            ..Target::default()
        };
        let saved = connection(DatabaseKind::Sqlite, target);
        engine
            .add_connection(saved, login(None, None))
            .await
            .unwrap();
        Self {
            dir,
            secrets,
            engine: Arc::new(engine),
        }
    }

    fn open(dir: &TempDir, copies: PathBuf, secrets: Arc<dyn Secrets>) -> Result<Engine> {
        let own = dir.path().join("own");
        fs::create_dir_all(&own).unwrap();
        let safety = Safety::new(dir.path().join("safety"), false);
        let apis = Default::default();
        Engine::new(
            Store::open_with(&own.join("dbguard.db"), safety)?,
            Arc::new(Connectors { copies, apis }),
            secrets,
            Some(Duration::from_secs(300)),
        )
    }

    /// Like closing DBGuard, however suddenly, and opening it again.
    fn restart(&mut self) {
        let copies = self.dir.path().join("copies");
        self.engine = Arc::new(Self::open(&self.dir, copies, self.secrets.clone()).unwrap());
    }

    fn id(&self) -> String {
        self.engine.connections().unwrap()[0].id.clone()
    }

    fn number(&self, sql: &str) -> i64 {
        let db = Db::open(self.dir.path().join("shop.db")).unwrap();
        db.query_row(sql, [], |r| r.get(0)).unwrap()
    }

    fn customers(&self) -> i64 {
        self.number("SELECT count(*) FROM customers")
    }

    fn rules(&self, rules: Rules) {
        self.engine.set_rules(&self.id(), None, rules).unwrap();
    }

    async fn read(&self, sql: &str) -> Result<usize> {
        match self.engine.propose("shop", sql, "test", "").await? {
            Proposal::Rows(rows) => Ok(rows.rows.len()),
            Proposal::Change(change) => Err(Error::Blocked(change.message)),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_approvals_at_once_save_once() {
    let shop = Shop::new().await;
    let id = propose(&shop.engine, "UPDATE customers SET active = active + 1")
        .await
        .id;
    let before = shop.number("SELECT sum(active) FROM customers");
    let tries: Vec<_> = (0..4)
        .map(|_| {
            let (engine, id) = (shop.engine.clone(), id.clone());
            tokio::spawn(async move { engine.approve(&id, false).await })
        })
        .collect();
    let mut saved = 0;
    for one in tries {
        match one.await.unwrap() {
            Ok(change) => {
                assert_eq!(change.status, Status::Applied, "{}", change.message);
                saved += 1;
            }
            Err(e) => assert!(e.to_string().contains("no longer waiting"), "{e}"),
        }
    }
    assert_eq!(saved, 1);
    let after = shop.number("SELECT sum(active) FROM customers");
    assert_eq!(after, before + 100);
}

#[tokio::test(flavor = "multi_thread")]
async fn several_agents_can_ask_at_once() {
    let shop = Shop::new().await;
    let ask = |who: &'static str, sql: &'static str| {
        let engine = shop.engine.clone();
        tokio::spawn(async move {
            match engine.propose("shop", sql, who, "").await.unwrap() {
                Proposal::Change(change) => *change,
                Proposal::Rows(_) => panic!("not a read"),
            }
        })
    };
    let one = ask("Codex", DELETE);
    let same = ask("Claude", DELETE);
    let other = ask("Cursor", "UPDATE customers SET name = 'x' WHERE id = 1");
    let (one, same, other) = (
        one.await.unwrap(),
        same.await.unwrap(),
        other.await.unwrap(),
    );
    for change in [&one, &same, &other] {
        assert_eq!(change.status, Status::Waiting, "{}", change.message);
    }
    let done = |change: String| {
        let engine = shop.engine.clone();
        tokio::spawn(async move { engine.approve(&change, false).await.unwrap().status })
    };
    let (a, b, c) = (done(one.id), done(same.id), done(other.id));
    let mut ends = [a.await.unwrap(), b.await.unwrap()].map(Status::as_str);
    ends.sort_unstable();
    assert_eq!(ends, ["APPLIED", "CONFLICT"], "the rows are gone already");
    assert_eq!(c.await.unwrap(), Status::Applied, "it is about other rows");
    assert_eq!(shop.customers(), 75);
}

#[tokio::test]
async fn deleting_rows_can_need_a_backup() {
    let shop = Shop::new().await;
    shop.rules(Rules {
        must_back_up: true,
        ..Rules::default()
    });
    let id = propose(&shop.engine, DELETE).await.id;
    let refused = shop.engine.approve(&id, false).await.unwrap_err();
    assert!(refused.to_string().contains("needs a backup"), "{refused}");
    assert_eq!(shop.engine.change(&id).unwrap().status, Status::Waiting);
    assert_eq!(shop.customers(), 100);

    let done = shop.engine.approve(&id, true).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    let made = shop.engine.backups().unwrap();
    assert_eq!(made[0].change_id.as_deref(), Some(id.as_str()));
    assert!(made[0].made.compared);
    let restored = shop.engine.restore_backup(&made[0].id).await.unwrap();
    let old = Db::open(&restored).unwrap();
    let sum = "SELECT sum(id * 7 + length(name)) || '-' || count(*) FROM customers";
    let sum: String = old.query_row(sum, [], |r| r.get(0)).unwrap();
    assert!(sum.ends_with("-100"));
    assert_eq!(shop.customers(), 75, "the real one keeps its state");

    // Changes that delete nothing need none.
    let id = propose(&shop.engine, "UPDATE customers SET name = 'x' WHERE id = 1")
        .await
        .id;
    let done = shop.engine.approve(&id, false).await.unwrap();
    assert_eq!(done.status, Status::Applied);
}

#[tokio::test]
async fn closing_the_app_does_not_reset_the_hourly_limit() {
    let mut shop = Shop::new().await;
    let id = shop.id();
    shop.engine.set_allow_reads(&id, true).unwrap();
    shop.rules(Rules {
        rows_per_hour: 60,
        ..Rules::default()
    });
    let sql = "SELECT id FROM customers LIMIT 50";
    assert_eq!(shop.read(sql).await.unwrap(), 50);
    shop.restart();
    // Fewer rows or none are fine, but never 50 again.
    let more = shop.read(sql).await.unwrap_or(0);
    assert!(more <= 10, "{more}");
    assert!(shop.read(sql).await.is_err());
}

#[tokio::test]
async fn patterns_hide_columns() {
    let shop = Shop::with(
        "CREATE TABLE users (id INTEGER PRIMARY KEY, name TEXT, work_email TEXT, email_old TEXT);
         INSERT INTO users VALUES (1, 'Ann', 'a@x.example', 'b@x.example');",
    )
    .await;
    shop.rules(Rules {
        hidden_columns: vec!["*email*".into()],
        ..Rules::default()
    });
    let sql = "SELECT * FROM users";
    let Proposal::Rows(rows) = shop.engine.propose("shop", sql, "t", "").await.unwrap() else {
        panic!("not a read")
    };
    let text = serde_json::to_string(&rows).unwrap();
    assert!(
        text.contains("Ann") && !text.contains("x.example"),
        "{text}"
    );
    assert!(shop.read("SELECT work_email FROM users").await.is_err());
}

#[tokio::test]
async fn the_whole_history_can_be_searched() {
    let shop = Shop::new().await;
    for i in 1..=12 {
        let sql = format!("UPDATE customers SET name = 'N{i}' WHERE id = {i}");
        let id = propose(&shop.engine, &sql).await.id;
        if i % 2 == 0 {
            shop.engine.reject(&id).unwrap();
        }
    }
    let find = |text: &str, status: &[Status], limit| {
        let wanted = Search {
            text: text.into(),
            status: status.to_vec(),
            limit,
            ..Search::default()
        };
        let found = shop.engine.search(&wanted).unwrap();
        (found.total, found.changes.len())
    };
    assert_eq!(find("", &[], 5), (12, 5));
    assert_eq!(find("", &[Status::Rejected], 100), (6, 6));
    assert_eq!(find("n12", &[], 100), (1, 1), "in any case of letters");
    assert_eq!(find("%", &[], 100), (0, 0), "a sign is only a sign");
    assert_eq!(find("' OR 1=1 --", &[], 100), (0, 0));
    let found = shop.engine.search(&Search::default()).unwrap();
    assert_eq!(found.databases, ["shop"]);
    assert_eq!(found.agents, ["test"]);
}

#[tokio::test]
async fn planned_backups_are_made_when_due() {
    let shop = Shop::new().await;
    shop.engine.back_up_due().await.unwrap();
    assert!(shop.engine.backups().unwrap().is_empty(), "off at first");
    shop.rules(Rules {
        back_up_days: Some(1),
        ..Rules::default()
    });
    for _ in 0..3 {
        shop.engine.back_up_due().await.unwrap();
    }
    assert_eq!(shop.engine.backups().unwrap().len(), 1, "one a day");

    // A database that is gone is told once, and not tried every minute.
    let first = shop.engine.backups().unwrap()[0].id.clone();
    shop.engine.remove_backup(&first).await.unwrap();
    fs::remove_file(shop.dir.path().join("shop.db")).unwrap();
    for _ in 0..3 {
        shop.engine.back_up_due().await.unwrap();
    }
    let told = shop.engine.notices();
    let told: Vec<_> = told.iter().filter(|n| n.contains("planned")).collect();
    assert_eq!(told.len(), 1, "{told:?}");
}

#[tokio::test]
async fn a_damaged_backup_is_never_restored() {
    let shop = Shop::new().await;
    let made = shop.engine.back_up(&shop.id(), None).await.unwrap();
    let folder = shop.engine.safety_folder().join("backups");
    let file = fs::read_dir(folder).unwrap().next().unwrap().unwrap();
    let mut bytes = fs::read(file.path()).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    fs::remove_file(file.path()).unwrap();
    fs::write(file.path(), &bytes).unwrap();
    assert!(shop.engine.restore_backup(&made.id).await.is_err());
    let out = shop.dir.path().join("out.db");
    let sent = shop.engine.export_backup(&made.id, out.clone(), None);
    assert!(sent.await.is_err());
    assert!(!out.exists(), "nothing half-written stays");
    let beside = fs::read_dir(shop.dir.path()).unwrap().flatten();
    let beside: Vec<_> = beside.map(|f| f.file_name()).collect();
    assert!(
        !beside
            .iter()
            .any(|f| f.to_string_lossy().contains("restored")),
        "{beside:?}"
    );
}

/// The power can go at any moment. Each step is written down before it starts,
/// so the next start knows what may have happened.
#[tokio::test(flavor = "multi_thread")]
async fn a_crash_at_any_moment_is_told_truly() {
    for wait in [0, 1, 2, 4, 8, 16, 32, 64] {
        let mut shop = Shop::new().await;
        let id = propose(&shop.engine, DELETE).await.id;
        let (engine, given) = (shop.engine.clone(), id.clone());
        let work = tokio::spawn(async move { engine.approve(&given, true).await });
        tokio::time::sleep(Duration::from_millis(wait)).await;
        work.abort();
        let _ = work.await;
        // What was handed to the database may still end, as with a real server.
        tokio::time::sleep(Duration::from_millis(300)).await;
        shop.restart();
        let mut change = shop.engine.change(&id).unwrap();
        assert_ne!(change.status, Status::Applying, "after {wait} ms");
        if change.status == Status::Unknown {
            change = shop.engine.resolve_unknown(&id).await.unwrap();
        }
        let left = match change.status {
            Status::Applied => 75,
            Status::Waiting | Status::Failed | Status::Expired => 100,
            other => panic!("{other:?} after {wait} ms: {}", change.message),
        };
        assert_eq!(
            shop.customers(),
            left,
            "{:?} after {wait} ms",
            change.status
        );
        if change.status == Status::Applied {
            shop.engine.undo(&id).await.unwrap();
            assert_eq!(shop.customers(), 100);
        }
        shop.engine.remove_leftovers().await.unwrap();
        let copies = fs::read_dir(shop.dir.path().join("copies"));
        assert_eq!(copies.map_or(0, |c| c.count()), 0, "after {wait} ms");
    }
}

#[tokio::test]
async fn links_in_a_circle_and_over_many_levels() {
    let shop = Shop::with(
        "CREATE TABLE a (id INTEGER PRIMARY KEY, c_id INTEGER REFERENCES c(id) ON DELETE CASCADE);
         CREATE TABLE b (id INTEGER PRIMARY KEY, a_id INTEGER REFERENCES a(id) ON DELETE CASCADE);
         CREATE TABLE c (id INTEGER PRIMARY KEY, b_id INTEGER REFERENCES b(id) ON DELETE CASCADE);
         CREATE TABLE d (id INTEGER PRIMARY KEY, c_id INTEGER REFERENCES c(id) ON DELETE SET NULL);
         INSERT INTO a VALUES (1, NULL), (2, NULL); INSERT INTO b VALUES (1, 1), (2, 2);
         INSERT INTO c VALUES (1, 1), (2, 2);       INSERT INTO d VALUES (1, 1), (2, 2);
         UPDATE a SET c_id = id;",
    )
    .await;
    let change = propose(&shop.engine, "DELETE FROM a WHERE id = 1").await;
    assert_eq!(change.status, Status::Waiting, "{}", change.message);
    let mut seen: Vec<_> = change.preview.as_ref().unwrap().tables.iter().collect();
    seen.sort_by_key(|t| &t.table);
    let seen: Vec<_> = seen.iter().map(|t| (&*t.table, t.counts())).collect();
    let gone = (0, 0, 1);
    assert_eq!(
        seen,
        [("a", gone), ("b", gone), ("c", gone), ("d", (0, 1, 0))]
    );
    let done = shop.engine.approve(&change.id, false).await.unwrap();
    assert_eq!(done.status, Status::Applied, "{}", done.message);
    assert_eq!(shop.number("SELECT count(*) FROM c"), 1);
    shop.engine.undo(&change.id).await.unwrap();
    for table in ["a", "b", "c"] {
        assert_eq!(shop.number(&format!("SELECT count(*) FROM {table}")), 2);
    }
    assert_eq!(shop.number("SELECT c_id FROM d WHERE id = 1"), 1);
    assert_eq!(shop.number("SELECT c_id FROM a WHERE id = 1"), 1);
}

struct NoKeychain;

impl Secrets for NoKeychain {
    fn get(&self, _: &str) -> Result<Option<String>> {
        Err(Error::Storage("The keychain is locked.".into()))
    }
    fn set(&self, _: &str, _: &str) -> Result<()> {
        Err(Error::Storage("The keychain is locked.".into()))
    }
    fn remove(&self, _: &str) -> Result<()> {
        Err(Error::Storage("The keychain is locked.".into()))
    }
}

#[tokio::test]
async fn a_locked_keychain_loses_nothing() {
    let mut shop = Shop::new().await;
    let id = propose(&shop.engine, DELETE).await.id;
    shop.engine.approve(&id, true).await.unwrap();
    let copies = shop.dir.path().join("copies");
    let Err(why) = Shop::open(&shop.dir, copies, Arc::new(NoKeychain)) else {
        panic!("it must not start with a new, empty key")
    };
    assert!(why.to_string().contains("keychain"), "{why}");

    // Once it is open again, everything is still there.
    shop.restart();
    assert_eq!(shop.engine.backups().unwrap().len(), 1);
    shop.engine.undo(&id).await.unwrap();
    assert_eq!(shop.customers(), 100);
}

/// A small disk of its own, so that a full one can be tried without filling
/// the real one.
#[cfg(target_os = "macos")]
struct Disk {
    place: PathBuf,
    _dir: TempDir,
}

#[cfg(target_os = "macos")]
impl Disk {
    fn new(megabytes: u32) -> Self {
        let dir = TempDir::new().unwrap();
        let (image, place) = (dir.path().join("small.dmg"), dir.path().join("disk"));
        let run = |args: &[&str]| {
            let done = std::process::Command::new("hdiutil").args(args).output();
            let done = done.unwrap();
            let why = String::from_utf8_lossy(&done.stderr).into_owned();
            assert!(done.status.success(), "{why}");
        };
        let (image, size) = (image.to_str().unwrap(), format!("{megabytes}m"));
        run(&[
            "create", "-size", &size, "-fs", "HFS+", "-layout", "NONE", image,
        ]);
        let at = place.to_str().unwrap();
        run(&["attach", "-nobrowse", "-mountpoint", at, image]);
        Self { place, _dir: dir }
    }
}

#[cfg(target_os = "macos")]
impl Drop for Disk {
    fn drop(&mut self) {
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-force", "-quiet"])
            .arg(&self.place)
            .status();
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_full_disk_stops_before_any_harm() {
    let disk = Disk::new(4);
    let mut shop = Shop::new().await;
    let db = Db::open(shop.dir.path().join("shop.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE big (id INTEGER PRIMARY KEY, data BLOB);
         WITH RECURSIVE n(id) AS (SELECT 1 UNION ALL SELECT id + 1 FROM n WHERE id < 100)
         INSERT INTO big SELECT id, randomblob(100000) FROM n;",
    )
    .unwrap();
    let made = shop.engine.back_up(&shop.id(), None).await.unwrap();
    for word in [None, Some("a long pass phrase".to_owned())] {
        let out = disk.place.join("backup");
        let sent = shop.engine.export_backup(&made.id, out.clone(), word);
        assert!(sent.await.is_err());
        assert!(!out.exists(), "half a backup looks like a whole one");
    }

    let copies = disk.place.join("copies");
    shop.engine = Arc::new(Shop::open(&shop.dir, copies, shop.secrets.clone()).unwrap());
    let change = propose(&shop.engine, DELETE).await;
    assert_eq!(change.status, Status::Blocked);
    assert!(change.message.contains("free space"), "{}", change.message);

    // A backup is written to the safety copies, so that disk counts.
    let safety = Safety::new(disk.place.join("safety"), false);
    let apis = Default::default();
    let copies = shop.dir.path().join("copies");
    let engine = Engine::new(
        Store::open_with(&shop.dir.path().join("second.db"), safety).unwrap(),
        Arc::new(Connectors { copies, apis }),
        Arc::<MemorySecrets>::default(),
        None,
    )
    .unwrap();
    let mut same = shop.engine.connections().unwrap().remove(0);
    same.id.clear();
    let same = engine
        .add_connection(same, login(None, None))
        .await
        .unwrap();
    let refused = engine.back_up(&same.id, None).await.unwrap_err();
    assert!(refused.to_string().contains("free space"), "{refused}");
    assert!(engine.backups().unwrap().is_empty());
    assert_eq!(shop.customers(), 100);
}
