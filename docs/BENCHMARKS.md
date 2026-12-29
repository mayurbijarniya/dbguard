# Benchmarks

Measured on 28 December 2026 on a MacBook Air M1 with 8 GB of memory. Every number here is a real
result, also the slow ones. The goals were set before measuring.

| | Result |
|---|---|
| Preview of a change in 1,000,000 rows, SQLite | **0.16 s**, or 0.21 s through the app and an agent |
| Preview of a change in 1,000,000 rows, PostgreSQL | **3.5 s** |
| Most memory the app used, window included | **244 MB**, with 5,000,000 rows in SQLite |
| Linked changes shown exactly | **350 of 350** cases |
| Undo brought back the exact data | **449 of 449** cases |
| Newer edits by others noticed and kept | **730 of 730** cases |

## How long a preview takes

DBGuard copies the database, runs the change on the copy, compares every row that it can touch, and
deletes the copy. The change deletes 10 customers, which changes 100 rows in four tables.

### SQLite

| Rows | Database size | Goal | Median | P95 | First, cold cache | Runs |
|---|---|---|---|---|---|---|
| 1,000 | 0.1 MB | under 100 ms | **6.2 ms** | 6.6 ms | 7.3 ms | 30 |
| 10,000 | 0.6 MB | under 300 ms | **8.1 ms** | 8.6 ms | 9.1 ms | 30 |
| 100,000 | 5.4 MB | under 1 s | **23 ms** | 24 ms | 25 ms | 30 |
| 1,000,000 | 59 MB | under 5 s | **162 ms** | 163 ms | 161 ms | 30 |
| 5,000,000 | 298 MB | under 20 s | **758 ms** | 1.10 s | 771 ms | 12 |

Nearly all of it is the copy:

| Rows | Copy alone | Whole preview | Apply | Undo |
|---|---|---|---|---|
| 1,000 | 0.7 ms | 6.2 ms | 8.3 ms | 4.3 ms |
| 10,000 | 1.8 ms | 8.1 ms | 8.2 ms | 7.8 ms |
| 100,000 | 16 ms | 23 ms | 8.1 ms | 44 ms |
| 1,000,000 | 152 ms | 162 ms | 8.5 ms | 492 ms |
| 5,000,000 | 742 ms | 758 ms | 9.0 ms | 2.54 s |

Undo takes longer in a large SQLite file, because DBGuard checks every link in the database before and
after it.

### Every database

Median / P95. The same rows and the same change, except in MongoDB, which has no links that delete:
there the change is 10 documents.

| Database | 1,000 rows | 10,000 rows | 100,000 rows | 1,000,000 rows |
|---|---|---|---|---|
| SQLite 3.55.0 | 6.2 ms / 6.6 ms | 8.1 ms / 8.6 ms | 23 ms / 24 ms | 162 ms / 163 ms |
| PostgreSQL 18.7 | 1.09 s / 1.10 s | 1.14 s / 1.15 s | 1.34 s / 1.35 s | 3.49 s / 3.50 s |
| MySQL 26.10.0 | 2.83 s / 2.89 s | 2.98 s / 3.00 s | 4.00 s / 4.03 s | 14.56 s / 18.27 s |
| MariaDB 13.1.2 | 5.24 s / 5.34 s | 5.83 s / 6.31 s | 6.02 s / 7.35 s | 17.35 s / 17.61 s |
| MongoDB 9.0.9 | 379 ms / 394 ms | 390 ms / 402 ms | 547 ms / 560 ms | 2.16 s / 2.27 s |
| SQL Server 15.0.2000.1574 | 5.10 s / 8.10 s | 40.77 s / 41.03 s | not measured | not measured |

- PostgreSQL, MySQL, MariaDB and MongoDB get a private server for each preview. Starting it takes most of
  the time in a small database.
- SQL Server ran as Azure SQL Edge in a container, the only kind that runs on this Mac. There, one
  call of SQL Server's own `HASHBYTES` took about a millisecond, and DBGuard needs it for every row. These
  two numbers say little about a normal SQL Server. Larger sizes were left out for the same reason.

### Saving and undoing

Median / P95, in the largest size that was measured.

| Database | Rows | Apply | Undo |
|---|---|---|---|
| SQLite | 1,000,000 | 8.5 ms / 10.0 ms | 492 ms / 495 ms |
| PostgreSQL | 1,000,000 | 22 ms / 26 ms | 14 ms / 15 ms |
| MySQL | 1,000,000 | 18 ms / 24 ms | 13 ms / 19 ms |
| MariaDB | 1,000,000 | 62 ms / 64 ms | 40 ms / 40 ms |
| MongoDB | 1,000,000 | 16 ms / 17 ms | 8.5 ms / 10 ms |
| SQL Server | 10,000 | 64 ms / 96 ms | 72 ms / 100 ms |

### When more rows change

100,000 rows in the database. DBGuard allows up to 10,000 changed rows in one table.

| Database | 10 rows change | 100 | 1,000 | 10,000 |
|---|---|---|---|---|
| SQLite | 22 ms | 22 ms | 27 ms | 81 ms |
| PostgreSQL | 1.34 s | 1.34 s | 1.36 s | 1.47 s |
| MySQL | 3.81 s | 4.10 s | 5.84 s | 12.55 s |
| MariaDB | 6.04 s | 6.03 s | 6.37 s | 6.38 s |

## What it needs

| The app | Goal | Memory, window included | Time an agent waits |
|---|---|---|---|
| Idle, three databases connected | under 100 MB | 88 MB |  |
| Preview of 100,000 rows | under 250 MB | 241 MB | 74 ms |
| Preview of 1,000,000 rows | under 500 MB | 243 MB | 215 ms |
| Preview of 5,000,000 rows | under 1 GB | 244 MB | 913 ms |

The time is measured from the agent's request until the change waits for approval. It is the median of 6
or 7 previews in the finished Mac app.

One preview without the app's window. The memory includes the private database server:

| Database | Rows | Memory at the peak | Disk for the copy | Database size |
|---|---|---|---|---|
| SQLite | 1,000,000 | 9.5 MB | 59 MB | 59 MB |
| PostgreSQL | 1,000,000 | 126 MB | 190 MB | 109 MB |
| MySQL | 1,000,000 | 372 MB | 258 MB | 72 MB |
| MariaDB | 1,000,000 | 201 MB | 216 MB | 72 MB |
| MongoDB | 1,000,000 | 165 MB | 36 MB | 105 MB |
| SQL Server | 10,000 | 4.8 MB (*) | on the server | 3.0 MB |

(*) SQL Server makes the copy itself, so its memory is not included.

## Is the preview right?

Each case has random rows in ten linked tables. The database first runs the statement alone, without
DBGuard. The preview must then show exactly those rows, each with its old and new values: no more and no
fewer. A second check works out by itself which rows the links should reach.

|  | SQLite | PostgreSQL | MySQL | MariaDB | MongoDB | SQL Server | All |
|---|---|---|---|---|---|---|---|
| Only the named table | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | - | 10 of 10 | **70 of 70** |
| One level of `CASCADE` | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | - | 10 of 10 | **70 of 70** |
| Three levels of `CASCADE` | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | - | 10 of 10 | **70 of 70** |
| `SET NULL` | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | - | 10 of 10 | **70 of 70** |
| `CASCADE` and `SET NULL` together | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | - | 10 of 10 | **70 of 70** |
| Links that will lead nowhere | - | - | - | - | 10 of 10 | - | **10 of 10** |
| Unsafe statements blocked | 11 of 11 | 11 of 11 | 11 of 11 | 11 of 11 | 6 of 6 | 11 of 11 | **61 of 61** |

The second check found an error in MySQL 26.10: in 5 of its 25 cases, MySQL itself left rows whose parent
was deleted. It happens with links over four tables and MySQL's new way of following them
(`innodb_native_foreign_keys=OFF`, the default). DBGuard showed what MySQL really did, and warned about
the rows left behind in all 5.

## Does the data stay safe?

|  | SQLite | PostgreSQL | MySQL | MariaDB | MongoDB | SQL Server | All |
|---|---|---|---|---|---|---|---|
| Undo of a `DELETE` | 155 of 155 | 42 of 42 | 20 of 20 | 20 of 20 | 10 of 10 | 42 of 42 | **289 of 289** |
| Undo of an `UPDATE` | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | 10 of 10 | 10 of 10 | **80 of 80** |
| Undo of an `INSERT` | 40 of 40 | 10 of 10 | 5 of 5 | 5 of 5 | 10 of 10 | 10 of 10 | **80 of 80** |
| Approving did what was shown | 235 of 235 | 62 of 62 | 30 of 30 | 30 of 30 | 30 of 30 | 62 of 62 | **449 of 449** |
| A preview changed nothing | 280 of 280 | 70 of 70 | 35 of 35 | 35 of 35 | 30 of 30 | 70 of 70 | **520 of 520** |
| A rejection changed nothing | 45 of 45 | 8 of 8 | 5 of 5 | 5 of 5 | 10 of 10 | 8 of 8 | **81 of 81** |
| A failed preview changed nothing | 4 of 4 | 4 of 4 | 4 of 4 | 4 of 4 | 1 of 1 | 4 of 4 | **21 of 21** |
| Newer edit found before approving | 200 of 200 | 50 of 50 | 25 of 25 | 25 of 25 | 20 of 20 | 50 of 50 | **370 of 370** |
| Newer edit found before undoing | 200 of 200 | 50 of 50 | 25 of 25 | 25 of 25 | 10 of 10 | 50 of 50 | **360 of 360** |

Previews were also interrupted, in five databases with 100,000 rows, at five moments each:

| | Result |
|---|---|
| Stopped by the user, or done just before | 25 of 25 left the data unchanged |
| DBGuard killed in the middle | 25 of 25 left the data unchanged |
| Copies and servers gone after the next start | 25 of 25 |

## How it was measured

- **Computer:** MacBook Air (MacBookAir10,1), Apple M1 with 8 cores, 8 GB, macOS 27.3.1. On battery with
  Low Power Mode on and everyday programs open, so a plugged-in Mac should be faster.
- **DBGuard:** 0.1.0 with the changes listed under "Unreleased" in the [changelog](../CHANGELOG.md), as a
  release build. The databases run on the same computer, so there is no network in these times.
- **Data:** a made-up shop. 10% of the rows are customers, 40% orders, 40% items and 10% reviews. Rows are
  short, about 60 bytes with their indexes. Wide rows take longer, because the time follows the size
  of the database more than the number of rows.
- **Runs:** at least 5 and at most 30 for each size, for about 40 seconds. With fewer than 20 runs, the
  P95 is the slowest one. One run before them does not count.
- **Cold:** the SQLite file was removed from the system's memory first. Median of 3.
- **Memory:** the footprint that Activity Monitor shows, of every process that belongs to it, read every
  few milliseconds. The highest total counts.
- **Raw results:** [benchmarks.json](benchmarks.json), with every single run.

Run it yourself. It makes its own databases and deletes them, and never touches yours:

```sh
./scripts/benchmark.sh              # SQLite, PostgreSQL, MySQL and MariaDB
./scripts/benchmark.sh sqlite       # only one
```

The code is in [examples/benchmark](../crates/dbguard-connectors/examples/benchmark). The numbers of the
finished app were taken by a small script of their own, which is not part of it.
