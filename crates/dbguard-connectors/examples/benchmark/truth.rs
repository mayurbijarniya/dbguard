//! Is what DBGuard shows true, and does it bring everything back?
//!
//! The rows are random. What each change must do is worked out here, by plain
//! code that knows nothing of DBGuard or the database, and then compared.

use std::collections::{BTreeMap, BTreeSet};

use bson::doc;
use dbguard_core::{
    engine::Engine,
    model::{Change, ChangeSet, DatabaseKind, Status, Value},
};
use serde_json::{Value as Json, json};

use crate::{
    databases::{Database, Res},
    propose, sql_kind,
};

/// Numbers that look random and are the same in every run.
pub struct Dice(u64);

impl Dice {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5DEE_CE66)
    }
    pub fn below(&mut self, limit: i64) -> i64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % limit as u64) as i64
    }
}

/// `child.link` points to `parent.id`.
struct Link {
    child: &'static str,
    parent: &'static str,
    cascade: bool,
}

const fn link(child: &'static str, parent: &'static str, cascade: bool) -> Link {
    Link {
        child,
        parent,
        cascade,
    }
}

const TABLES: [&str; 10] = ["a", "b", "c", "e", "p", "q", "m", "n", "o", "s"];
const LINKS: [Link; 7] = [
    // Deletions that travel three levels down.
    link("b", "a", true),
    link("c", "b", true),
    link("e", "c", true),
    // A link that becomes empty.
    link("q", "p", false),
    // Both at once.
    link("n", "m", true),
    link("o", "n", true),
    link("s", "n", false),
];

/// The groups on the page, the table that is deleted from in each, and how many
/// tables must change. Rows that would not reach them all are made again.
const GROUPS: [(&str, &str, usize); 5] = [
    ("direct", "e", 1),
    ("one_level", "c", 2),
    ("many_levels", "a", 4),
    ("set_null", "p", 2),
    ("mixed", "m", 4),
];

/// id, link, number
type Row = (i64, Option<i64>, i64);
type World = BTreeMap<&'static str, BTreeMap<i64, Row>>;
/// For each table, for each row, what it was and what it becomes.
type Expected = BTreeMap<&'static str, BTreeMap<i64, (Option<Row>, Option<Row>)>>;

fn make(dice: &mut Dice) -> World {
    let mut world = World::new();
    for table in TABLES {
        let parent = LINKS.iter().find(|l| l.child == table).map(|l| l.parent);
        let parents: Vec<i64> = parent.map_or(vec![], |p| world[p].keys().copied().collect());
        let mut rows = BTreeMap::new();
        for id in 1..=12 + dice.below(30) {
            let to = (!parents.is_empty() && dice.below(7) > 0)
                .then(|| parents[dice.below(parents.len() as i64) as usize]);
            rows.insert(id, (id, to, dice.below(100)));
        }
        world.insert(table, rows);
    }
    world
}

/// Deletes these rows and follows every link until nothing more changes.
fn expect(world: &World, table: &'static str, gone: BTreeSet<i64>) -> Expected {
    let mut effect = Expected::new();
    let mut next = vec![(table, gone)];
    while let Some((table, gone)) = next.pop() {
        for id in &gone {
            let was = Some(world[table][id]);
            effect.entry(table).or_default().insert(*id, (was, None));
        }
        for link in LINKS.iter().filter(|l| l.parent == table) {
            let reached = world[link.child].values();
            let reached = reached.filter(|row| row.1.is_some_and(|to| gone.contains(&to)));
            if link.cascade {
                let ids: BTreeSet<i64> = reached.map(|row| row.0).collect();
                if !ids.is_empty() {
                    next.push((link.child, ids));
                }
            } else {
                for row in reached {
                    let after = (row.0, None, row.2);
                    let rows = effect.entry(link.child).or_default();
                    rows.insert(row.0, (Some(*row), Some(after)));
                }
            }
        }
    }
    effect
}

fn after(world: &World, effect: &Expected) -> World {
    let mut world = world.clone();
    for (table, rows) in effect {
        for (id, (_, now)) in rows {
            let table = world.get_mut(table).expect("a known table");
            match now {
                Some(row) => table.insert(*id, *row),
                None => table.remove(id),
            };
        }
    }
    world
}

/// What changed from one state to the other.
fn between(was: &World, now: &World) -> Expected {
    let mut effect = Expected::new();
    for table in TABLES {
        let ids: BTreeSet<_> = was[table].keys().chain(now[table].keys()).collect();
        for id in ids {
            let row = (was[table].get(id).copied(), now[table].get(id).copied());
            if row.0 != row.1 {
                effect.entry(table).or_default().insert(*id, row);
            }
        }
    }
    effect
}

fn read_row(row: &[Value]) -> Option<Row> {
    let number = |v: &Value| match v {
        Value::Int(n) | Value::Text(n) => n.parse().ok(),
        _ => None,
    };
    let link = match row.get(1)? {
        Value::Null => None,
        v => Some(number(v)?),
    };
    Some((number(&row[0])?, link, number(row.get(2)?)?))
}

/// Whether the preview shows exactly these rows, no more and no fewer.
fn shows(preview: &ChangeSet, target: &str, expected: &Expected) -> bool {
    preview.tables.len() == expected.len()
        && preview.tables.iter().all(|shown| {
            let Some(rows) = expected.get(shown.table.trim_start_matches("public.")) else {
                return false;
            };
            let named = shown.table.trim_start_matches("public.") == target;
            let found: BTreeMap<_, _> = shown
                .net()
                .into_values()
                .filter_map(|net| {
                    let was = net.initial.as_deref().map(read_row);
                    let now = net.last.as_deref().map(read_row);
                    // A value that cannot be read is a failure, not an absence.
                    let (was, now) = (
                        was.map_or(Some(None), |r| r.map(Some))?,
                        now.map_or(Some(None), |r| r.map(Some))?,
                    );
                    Some((was.or(now)?.0, (was, now)))
                })
                .collect();
            shown.linked != named && shown.net().len() == rows.len() && found == *rows
        })
}

async fn fill(db: &mut Database, world: &World) -> Res<()> {
    for table in TABLES.iter().rev() {
        db.run(&format!("DELETE FROM {table}")).await?;
    }
    for table in TABLES {
        let rows: Vec<String> = world[table].values().map(text_of).collect();
        db.run(&format!("INSERT INTO {table} VALUES {}", rows.join(", ")))
            .await?;
    }
    Ok(())
}

fn text_of((id, link, v): &Row) -> String {
    let link = link.map_or("NULL".into(), |l| l.to_string());
    format!("({id}, {link}, {v})")
}

async fn read(db: &mut Database) -> Res<World> {
    let mut world = World::new();
    for table in TABLES {
        let sql = format!(
            "SELECT CONCAT(CAST(id AS char(12)), ',', COALESCE(CAST(link AS char(12)), 'none'), ',',
               CAST(v AS char(12))) FROM {table}"
        );
        let mut rows = BTreeMap::new();
        for line in db.texts(&sql).await? {
            let mut parts = line.split(',').map(|p| p.trim().parse::<i64>());
            let mut part = || parts.next().ok_or("too short");
            let row = (part()??, part()?.ok(), part()??);
            rows.insert(row.0, row);
        }
        world.insert(table, rows);
    }
    Ok(world)
}

/// Counts how many cases passed in each group, and keeps what failed.
#[derive(Default)]
pub struct Score {
    groups: BTreeMap<String, (u32, u32)>,
    failures: Vec<String>,
}

impl Score {
    fn add(&mut self, group: &str, passed: bool, what: impl Fn() -> String) {
        let count = self.groups.entry(group.to_owned()).or_default();
        count.1 += 1;
        if passed {
            count.0 += 1;
        } else {
            self.failures.push(format!("{group}: {}", what()));
        }
    }

    pub fn json(&self) -> Json {
        let groups: BTreeMap<_, _> = self
            .groups
            .iter()
            .map(|(group, (passed, cases))| (group, json!({ "passed": passed, "cases": cases })))
            .collect();
        json!({ "groups": groups, "failures": self.failures })
    }
}

fn told(change: &Change) -> String {
    format!(
        "{} -> {:?} {}",
        change.statement, change.status, change.message
    )
}

pub async fn check(db: &mut Database, engine: &Engine, cases: u64) -> Res<Score> {
    if db.is_mongo() {
        return check_mongo(db, engine, cases).await;
    }
    let mut score = Score::default();
    for table in TABLES {
        let foreign = LINKS.iter().find(|l| l.child == table).map(|l| {
            let action = if l.cascade { "CASCADE" } else { "SET NULL" };
            format!(
                ", FOREIGN KEY (link) REFERENCES {} (id) ON DELETE {action}",
                l.parent
            )
        });
        let foreign = foreign.unwrap_or_default();
        db.run(&format!(
            "CREATE TABLE {table} (id int PRIMARY KEY, link int, v int NOT NULL{foreign})"
        ))
        .await?;
    }
    for (g, (group, table, reach)) in GROUPS.into_iter().enumerate() {
        for case in 0..cases {
            let mut dice = Dice::new(1000 * g as u64 + case);
            deletion(db, engine, &mut score, (group, table, reach), &mut dice).await?;
        }
    }
    for case in 0..cases {
        let mut dice = Dice::new(90_000 + case);
        edits(db, engine, &mut score, &mut dice).await?;
        conflicts(db, engine, &mut score, &mut dice).await?;
    }
    refusals(db, engine, &mut score).await?;
    Ok(score)
}

async fn deletion(
    db: &mut Database,
    engine: &Engine,
    score: &mut Score,
    (group, table, reach): (&str, &'static str, usize),
    dice: &mut Dice,
) -> Res<()> {
    let (world, limit, effect) = loop {
        let world = make(dice);
        // At least one row goes.
        let some = world[table].values().nth(dice.below(12) as usize);
        let limit = some.expect("a row").2 + dice.below(20);
        let gone = world[table].values().filter(|r| r.2 <= limit);
        let effect = expect(&world, table, gone.map(|r| r.0).collect());
        if effect.len() == reach {
            break (world, limit, effect);
        }
    };
    fill(db, &world).await?;
    let sql = format!("DELETE FROM {table} WHERE v <= {limit}");

    // The database does it alone first, and what it did counts. MySQL has an error
    // that leaves some linked rows behind.
    db.run(&sql).await?;
    let real = read(db).await?;
    let by_the_rules = real == after(&world, &effect);
    score.add("database_follows_its_own_links", by_the_rules, || {
        sql.clone()
    });
    let effect = between(&world, &real);
    fill(db, &world).await?;

    let change = propose(engine, &sql).await?;
    let shown = change.preview.as_ref();
    let right = change.status == Status::Waiting && shown.is_some_and(|p| shows(p, table, &effect));
    if !by_the_rules {
        let warned = shown.is_some_and(|p| !p.impacts.is_empty());
        score.add("rows_left_behind_are_told", warned, || told(&change));
    }
    score.add(&format!("cascade_{group}"), right, || told(&change));
    let same = read(db).await? == world;
    score.add("preview_changes_nothing", same, || told(&change));
    if change.status != Status::Waiting {
        return Ok(());
    }
    if dice.below(4) == 0 {
        engine.reject(&change.id)?;
        let same = read(db).await? == world;
        score.add("rejected_changes_nothing", same, || told(&change));
        return Ok(());
    }
    let done = engine.approve(&change.id, false).await?;
    let same = done.status == Status::Applied && read(db).await? == after(&world, &effect);
    score.add("approved_does_what_was_shown", same, || told(&done));
    back(db, engine, score, "undo_delete", &done, &world).await
}

async fn back(
    db: &mut Database,
    engine: &Engine,
    score: &mut Score,
    group: &str,
    done: &Change,
    world: &World,
) -> Res<()> {
    let undone = engine.undo(&done.id).await;
    let same = undone.is_ok_and(|c| c.status == Status::Undone) && read(db).await? == *world;
    score.add(group, same, || told(done));
    Ok(())
}

async fn edits(db: &mut Database, engine: &Engine, score: &mut Score, dice: &mut Dice) -> Res<()> {
    let world = make(dice);
    fill(db, &world).await?;
    let limit = world["b"][&1].2 + dice.below(20);
    let plus = 1 + dice.below(50);
    let mut effect = Expected::new();
    for row in world["b"].values().filter(|r| r.2 <= limit) {
        let now = (row.0, row.1, row.2 + plus);
        let rows = effect.entry("b").or_default();
        rows.insert(row.0, (Some(*row), Some(now)));
    }
    let update = format!("UPDATE b SET v = v + {plus} WHERE v <= {limit}");

    let mut added = Expected::new();
    let parents: Vec<i64> = world["a"].keys().copied().collect();
    for id in 0..1 + dice.below(8) {
        let to = parents[dice.below(parents.len() as i64) as usize];
        let row = (500 + id, Some(to), dice.below(100));
        let rows = added.entry("b").or_default();
        rows.insert(row.0, (None, Some(row)));
    }
    let rows: Vec<String> = added["b"]
        .values()
        .filter_map(|r| r.1.as_ref().map(text_of))
        .collect();
    let insert = format!("INSERT INTO b (id, link, v) VALUES {}", rows.join(", "));

    for (sql, effect, group) in [
        (update, effect, "undo_update"),
        (insert, added, "undo_insert"),
    ] {
        let change = propose(engine, &sql).await?;
        let shown = change.preview.as_ref();
        let right = shown.is_some_and(|p| shows(p, "b", &effect));
        score.add("preview_of_edits", right, || told(&change));
        let same = read(db).await? == world;
        score.add("preview_changes_nothing", same, || told(&change));
        let done = engine.approve(&change.id, false).await?;
        let same = read(db).await? == after(&world, &effect);
        score.add("approved_does_what_was_shown", same, || told(&done));
        back(db, engine, score, group, &done, &world).await?;
    }
    Ok(())
}

/// Another program changes the same rows at a bad moment.
async fn conflicts(
    db: &mut Database,
    engine: &Engine,
    score: &mut Score,
    dice: &mut Dice,
) -> Res<()> {
    let delete = "DELETE FROM a WHERE id = 1";
    let update = "UPDATE a SET v = 777 WHERE id = 1";
    for (sql, between) in [
        (delete, "UPDATE a SET v = v + 1000 WHERE id = 1"),
        (delete, "INSERT INTO b (id, link, v) VALUES (900, 1, 5)"),
        (delete, "UPDATE b SET v = v + 1000 WHERE id = 901"),
        (update, "UPDATE a SET v = v + 1000 WHERE id = 1"),
        (update, "DELETE FROM a WHERE id = 1"),
    ] {
        let mut world = make(dice);
        let child = (901, Some(1), 3);
        world.get_mut("b").expect("b").insert(901, child);
        fill(db, &world).await?;
        let change = propose(engine, sql).await?;
        db.run(between).await?;
        let now = read(db).await?;
        let done = engine.approve(&change.id, false).await?;
        let right = done.status == Status::Conflict && read(db).await? == now;
        score.add("conflict_before_approval", right, || {
            format!("{between}; {}", told(&done))
        });
    }
    let insert = "INSERT INTO a (id, v) VALUES (800, 1)";
    for (sql, later) in [
        (delete, "INSERT INTO a (id, v) VALUES (1, 5)"),
        (update, "UPDATE a SET v = 778 WHERE id = 1"),
        (update, "DELETE FROM a WHERE id = 1"),
        (insert, "UPDATE a SET v = 2 WHERE id = 800"),
        (insert, "INSERT INTO b (id, link, v) VALUES (900, 800, 5)"),
    ] {
        let world = make(dice);
        fill(db, &world).await?;
        let change = propose(engine, sql).await?;
        let done = engine.approve(&change.id, false).await?;
        db.run(later).await?;
        let now = read(db).await?;
        let undone = engine.undo(&done.id).await;
        let right = done.status == Status::Applied && undone.is_err() && read(db).await? == now;
        score.add("conflict_before_undo", right, || {
            format!("{later}; {}", told(&done))
        });
    }
    Ok(())
}

/// What DBGuard must not even try, and what the database itself refuses.
async fn refusals(db: &mut Database, engine: &Engine, score: &mut Score) -> Res<()> {
    let world = make(&mut Dice::new(7));
    fill(db, &world).await?;
    for sql in [
        "CREATE TABLE no_key (id int, v int)",
        "INSERT INTO no_key VALUES (1, 1)",
        "CREATE TABLE watched (id int PRIMARY KEY, v int)",
        "INSERT INTO watched VALUES (1, 1)",
        match db.kind {
            DatabaseKind::Sqlite => {
                "CREATE TRIGGER hidden AFTER DELETE ON watched BEGIN DELETE FROM no_key; END"
            }
            DatabaseKind::Postgres => {
                "CREATE FUNCTION hide() RETURNS trigger LANGUAGE plpgsql AS
                   $$ BEGIN DELETE FROM no_key; RETURN NULL; END $$;
                 CREATE TRIGGER hidden AFTER DELETE ON watched EXECUTE FUNCTION hide()"
            }
            DatabaseKind::Sqlserver => {
                "CREATE TRIGGER hidden ON watched AFTER DELETE AS DELETE FROM no_key"
            }
            _ => "CREATE TRIGGER hidden AFTER DELETE ON watched FOR EACH ROW DELETE FROM no_key",
        },
        "CREATE VIEW seen AS SELECT id, v FROM a",
    ] {
        db.run(sql).await?;
    }
    let mut statements = vec![
        "DELETE FROM a; DELETE FROM b",
        "DELETE FROM no_key",
        "DELETE FROM watched",
        "DELETE FROM seen",
        "DELETE FROM nothing_like_this",
        "GRANT SELECT ON a TO someone",
        "DELETE FROM a WHERE id = 99999",
        "DELETE FROM a WHERE",
        "COMMIT",
    ];
    statements.extend(match sql_kind(db.kind) {
        "sqlite" => ["PRAGMA foreign_keys = OFF", "ATTACH 'other.db' AS other"],
        "postgres" => [
            "UPDATE a SET v = pg_sleep(1)::text::int",
            "COPY a TO PROGRAM 'cat'",
        ],
        "sqlserver" => ["EXEC sp_who", "DELETE FROM a WHERE id = 1 DROP TABLE b"],
        _ => ["UPDATE a SET v = sleep(1)", "DELETE FROM mysql.user"],
    });
    // The database refuses these while the preview runs on the copy.
    let failing = [
        "INSERT INTO a (id, v) VALUES (1, 1)",
        "UPDATE a SET v = NULL WHERE id = 1",
        "INSERT INTO b (id, link, v) VALUES (999, 99999, 1)",
        "UPDATE b SET link = 99999 WHERE id = 1",
    ];
    let unsafe_ones = statements.iter().map(|s| ("unsafe_blocked", *s));
    for (group, sql) in unsafe_ones.chain(failing.map(|s| ("failed_preview_changes_nothing", s))) {
        let change = propose(engine, sql).await?;
        let right = change.status == Status::Blocked && read(db).await? == world;
        score.add(group, right, || told(&change));
    }
    Ok(())
}

/// MongoDB records no links. DBGuard shows how many documents would point to
/// nothing, from links that the user described.
async fn check_mongo(db: &mut Database, engine: &Engine, cases: u64) -> Res<Score> {
    let mut score = Score::default();
    for case in 0..cases {
        let mut dice = Dice::new(50_000 + case);
        let customers: Vec<_> = (1..=12 + dice.below(30))
            .map(|i| doc! { "_id": i, "v": dice.below(100) })
            .collect();
        let orders: Vec<_> = (1..=12 + dice.below(60))
            .map(|i| doc! { "_id": i, "customer_id": 1 + dice.below(customers.len() as i64) })
            .collect();
        let shop = db.mongo().clone();
        for (name, all) in [("customers", &customers), ("orders", &orders)] {
            let collection = shop.collection::<bson::Document>(name);
            collection.delete_many(doc! {}).await?;
            collection.insert_many(all).await?;
        }
        let state = async |db: &mut Database| -> Res<_> {
            Ok([db.dump("customers").await?, db.dump("orders").await?])
        };
        let world = state(db).await?;
        let limit = customers[0].get_i64("v")? + dice.below(20);
        let reached: BTreeSet<i64> = customers
            .iter()
            .filter(|c| c.get_i64("v").is_ok_and(|v| v <= limit))
            .filter_map(|c| c.get_i64("_id").ok())
            .collect();
        let lost = orders
            .iter()
            .filter(|o| o.get_i64("customer_id").is_ok_and(|c| reached.contains(&c)))
            .count();
        let filter = json!({ "v": { "$lte": limit } });
        let request = |operation: &str, more: Json| {
            let mut all = json!({ "collection": "customers", "operation": operation });
            all.as_object_mut()
                .expect("an object")
                .extend(more.as_object().cloned().unwrap_or_default());
            all.to_string()
        };
        let delete = request("deleteMany", json!({ "filter": filter }));
        let update = request(
            "updateMany",
            json!({ "filter": filter, "update": { "$inc": { "v": 3 } } }),
        );
        let new: Vec<_> = (0..1 + dice.below(8))
            .map(|i| json!({ "_id": 500 + i, "v": i }))
            .collect();
        let added = new.len();
        let insert = request("insertMany", json!({ "documents": new }));
        for (group, statement, rows) in [
            ("undo_delete", &delete, reached.len()),
            ("undo_update", &update, reached.len()),
            ("undo_insert", &insert, added),
        ] {
            let change = propose(engine, statement).await?;
            let preview = change.preview.clone().unwrap_or_default();
            let right = preview.tables.len() == 1 && preview.tables[0].net().len() == rows;
            score.add("preview_of_edits", right, || told(&change));
            if group == "undo_delete" {
                let counted = match lost {
                    0 => preview.impacts.is_empty(),
                    n => {
                        preview.impacts.len() == 1
                            && preview.impacts[0].starts_with(&format!("{n} document"))
                    }
                };
                score.add("broken_links_counted", counted, || {
                    format!("{lost} but {:?}", preview.impacts)
                });
            }
            let same = state(db).await? == world;
            score.add("preview_changes_nothing", same, || told(&change));
            if group == "undo_delete" {
                engine.reject(&change.id)?;
                let same = state(db).await? == world;
                score.add("rejected_changes_nothing", same, || told(&change));
            }
            let change = match group {
                "undo_delete" => propose(engine, statement).await?,
                _ => change,
            };
            let done = engine.approve(&change.id, false).await?;
            let moved = done.status == Status::Applied && state(db).await? != world;
            score.add("approved_does_what_was_shown", moved, || told(&done));
            let undone = engine.undo(&done.id).await;
            let same = undone.is_ok() && state(db).await? == world;
            score.add(group, same, || told(&done));
        }
        let collection = shop.collection::<bson::Document>("customers");
        let first = doc! { "_id": 1_i64 };
        let edit = || doc! { "$inc": { "v": 1000_i64 } };
        for statement in [&delete, &update] {
            let change = propose(engine, statement).await?;
            collection.update_one(first.clone(), edit()).await?;
            let now = state(db).await?;
            let done = engine.approve(&change.id, false).await?;
            let right = done.status == Status::Conflict && state(db).await? == now;
            score.add("conflict_before_approval", right, || told(&done));
            let back = doc! { "$inc": { "v": -1000_i64 } };
            collection.update_one(first.clone(), back).await?;
        }
        let change = propose(engine, &update).await?;
        engine.approve(&change.id, false).await?;
        collection.update_one(first, edit()).await?;
        let now = state(db).await?;
        let right = engine.undo(&change.id).await.is_err() && state(db).await? == now;
        score.add("conflict_before_undo", right, || told(&change));
    }
    let before = db.dump("customers").await?;
    for request in [
        json!({ "collection": "customers", "operation": "drop" }),
        json!({ "collection": "customers", "operation": "aggregate", "pipeline": [{ "$out": "x" }] }),
        json!({ "collection": "customers", "operation": "deleteMany", "filter": { "$where": "1" } }),
        json!({ "collection": "customers", "operation": "deleteMany" }),
        json!({ "collection": "customers", "operation": "deleteMany", "filter": { "_id": 99999 } }),
        json!({ "collection": "nothing", "operation": "deleteMany", "filter": { "_id": 1 } }),
    ] {
        let change = propose(engine, &request.to_string()).await?;
        let right = change.status == Status::Blocked && db.dump("customers").await? == before;
        score.add("unsafe_blocked", right, || told(&change));
    }
    let twice = json!({ "collection": "customers", "operation": "insertMany",
                        "documents": [{ "_id": 1, "v": 1 }] });
    let change = propose(engine, &twice.to_string()).await?;
    let right = change.status == Status::Blocked && db.dump("customers").await? == before;
    score.add("failed_preview_changes_nothing", right, || told(&change));
    Ok(score)
}
