//! PostgreSQL connector.
//!
//! The preview runs on a private, throwaway PostgreSQL server that listens only
//! on a socket in a private folder. The preview and the real change use the same
//! [`measure`] code. It reads the affected rows before and after, then compares
//! its result with PostgreSQL's own row counters for the transaction. A change
//! that was not measured makes the counts differ, and everything is rolled back.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::{Child, Stdio},
    time::Duration,
};

use crate::backup::{Contents, Counts, verify};
use crate::space::{fits, too_big};
use async_trait::async_trait;
use dbguard_core::{
    Error, Result,
    check::{Checked, Dialect, Kind, check},
    connector::{ApprovedChange, Capabilities, Connector, RealState, SaveUndo},
    migration::Bundle,
    model::{
        BackedUp, ChangeSet, Column, Link, Problem, Row, RowChange, Rows, Service, Table,
        TableChange, Target, Value,
    },
};
use tempfile::TempDir;
use tokio_postgres::{Client, Config, NoTls, SimpleQueryMessage, config::SslMode, types::ToSql};

pub use dbguard_core::address::is_local;

use crate::alive;
use crate::branches::{Neon, report_removal};
use crate::encryption::tls_config;
use crate::migrate::{self, Session, Structure, Texts};
use crate::server::{Port, needs_port};
use crate::sqlite::{MAX_CHANGED_ROWS, remove_copies};
use crate::tools::{Install, program};

const TOOL_TIME: Duration = Duration::from_secs(5 * 60);

/// The same settings for the preview and the real change, so that values are
/// written as text in the same way.
const SESSION: &str =
    "SET TIME ZONE 'UTC'; SET DateStyle = 'ISO, YMD'; SET IntervalStyle = 'postgres';
    SET bytea_output = 'hex'; SET extra_float_digits = 1; SET lock_timeout = '5s';
    SET statement_timeout = '60s'; SET idle_in_transaction_session_timeout = '60s';";

/// Building an index or a rule reads a whole table, so it gets more time.
const MIGRATION: &str = "SET statement_timeout = '15min';
    SET idle_in_transaction_session_timeout = '15min';";

struct Open<'a>(&'a Client);

impl Session for Open<'_> {
    fn dialect(&self) -> Dialect {
        Dialect::Postgres
    }
    async fn rows(&mut self, sql: &str) -> Result<Texts> {
        let found = self.0.simple_query(sql).await.sql()?;
        Ok(found
            .into_iter()
            .filter_map(|m| match m {
                SimpleQueryMessage::Row(r) => {
                    Some((0..r.len()).map(|i| r.get(i).map(str::to_owned)).collect())
                }
                _ => None,
            })
            .collect())
    }
    async fn run(&mut self, sql: &str) -> Result<u64> {
        self.0.execute(sql, &[]).await.sql()
    }
}

/// What a preview needs to know about the real database.
struct Real {
    tables: Vec<PgTable>,
    structure: Option<Structure>,
}

async fn look(db: &Client, change: &Checked) -> Result<Real> {
    let tables = load_tables(db).await?;
    let structure = match change.migration() {
        Some(migration) => Some(migrate::prepare(&mut Open(db), migration).await?),
        None => {
            find_target(db, &tables, change).await?;
            None
        }
    };
    Ok(Real { tables, structure })
}

/// Runs the change on a copy and keeps it there, which also tests the rules
/// that are checked only at the end.
async fn try_on_copy(copy: &Client, change: &Checked, real: &Real) -> Result<ChangeSet> {
    if let (Some(migration), Some(structure)) = (change.migration(), &real.structure) {
        copy.batch_execute(MIGRATION).await.sql()?;
        let start = migrate::structure(&mut Open(copy)).await?;
        copy.batch_execute("BEGIN").await.sql()?;
        let done = migrate::measure(&mut Open(copy), migration, Some(structure)).await?;
        copy.batch_execute("COMMIT").await.sql()?;
        let done = migrate::finish_preview(&mut Open(copy), done, structure, &start).await;
        return Ok(ChangeSet {
            migration: Some(done),
            ..ChangeSet::default()
        });
    }
    copy.batch_execute("BEGIN").await.sql()?;
    let measured = measure(copy, change, &real.tables).await?;
    copy.batch_execute("COMMIT").await.sql()?;
    Ok(measured)
}

pub struct Postgres {
    target: Target,
    password: Option<String>,
    copies: PathBuf,
    neon: Option<Neon>,
}

/// What a Supabase database uses from schemas that are not in the copy.
#[derive(Default)]
struct Outside {
    setup: String,
    /// Extensions the copy may need. Not all exist on this computer.
    extensions: Vec<(String, String)>,
    /// Tables that others link to, with only the linked columns.
    parents: Vec<Parent>,
}

struct Parent {
    sql: String,
    columns: Vec<(String, String)>,
    rows: Vec<Row>,
}

struct PgColumn {
    name: String,
    data_type: String,
    nullable: bool,
    generated: bool,
    default: Option<String>,
}

struct PgLink {
    columns: Vec<usize>,
    parent: u32,
    parent_columns: Vec<usize>,
    /// `c` cascade, `n` set null, `d` set default, `a` or `r` refuse.
    on_delete: char,
}

struct PgTable {
    oid: u32,
    /// `customers`, or `sales.customers` outside the public schema.
    name: String,
    /// Quoted, for use in SQL.
    sql: String,
    columns: Vec<PgColumn>,
    key: Vec<usize>,
    links: Vec<PgLink>,
    /// Why this table cannot be changed safely, if there is a reason.
    problem: Option<String>,
}

type Found = BTreeMap<Row, Row>;

fn db_error(e: tokio_postgres::Error) -> Error {
    match e.as_db_error() {
        Some(db) if db.code().code() == "55P03" => Error::Database(
            "Another program is using these rows right now. Nothing was changed. Try again.".into(),
        ),
        Some(db) => Error::Database(db.message().to_owned()),
        None => {
            // The useful part, such as "connection refused", is in the cause.
            let cause = std::error::Error::source(&e).map(|c| format!(": {c}"));
            Error::Database(format!("{e}{}", cause.unwrap_or_default()))
        }
    }
}

trait Sql<T> {
    fn sql(self) -> Result<T>;
}
impl<T> Sql<T> for std::result::Result<T, tokio_postgres::Error> {
    fn sql(self) -> Result<T> {
        self.map_err(db_error)
    }
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn value(text: Option<&str>) -> Value {
    text.map_or(Value::Null, |t| Value::Text(t.to_owned()))
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::Int(t) | Value::Real(t) | Value::Text(t) => Some(t.clone()),
        Value::Blob(_) => None, // never produced by this connector
    }
}

impl Postgres {
    pub fn new(target: Target, password: Option<String>, copies: impl Into<PathBuf>) -> Self {
        Self {
            target,
            password,
            copies: copies.into(),
            neon: None,
        }
    }

    /// Previews run on a Neon branch instead of on this computer.
    pub fn on_neon(mut self, neon: Neon) -> Self {
        self.neon = Some(neon);
        self
    }

    /// Supabase keeps its own schemas next to the user's `public` schema.
    fn is_supabase(&self) -> bool {
        self.target.service == Service::Supabase
    }

    async fn connect(&self) -> Result<Client> {
        if !self.target.tls && !is_local(&self.target.host) {
            return blocked("Turn on encryption to connect to a database on another computer.");
        }
        let mut config = Config::new();
        config
            .port(self.target.port)
            .dbname(&self.target.database)
            .user(&self.target.user)
            .application_name("DBGuard")
            .connect_timeout(Duration::from_secs(10))
            .keepalives_idle(alive::IDLE)
            .keepalives_interval(alive::INTERVAL)
            .keepalives_retries(alive::RETRIES);
        if self.target.tunnel_to.is_empty() {
            config.host(&self.target.host);
        } else {
            // The certificate must match the real name, not the tunnel's.
            config
                .host(&self.target.tunnel_to)
                .hostaddr(std::net::Ipv4Addr::LOCALHOST.into());
        }
        if let Some(password) = &self.password {
            config.password(password);
        }
        let client = if self.target.tls {
            config.ssl_mode(SslMode::Require);
            let tls = tokio_postgres_rustls::MakeRustlsConnect::new(tls_config(&self.target)?);
            let (client, connection) = config.connect(tls).await.sql()?;
            tokio::spawn(connection);
            client
        } else {
            config.ssl_mode(SslMode::Disable);
            let (client, connection) = config.connect(NoTls).await.sql()?;
            tokio::spawn(connection);
            client
        };
        client.batch_execute(SESSION).await.sql()?;
        Ok(client)
    }

    /// One of PostgreSQL's programs, with this database's address and login.
    fn tool(&self, bin: &Path, name: &str) -> tokio::process::Command {
        let mut command = tokio::process::Command::from(program(bin.join(name)));
        command
            .args(["--no-owner", "--no-privileges", "--no-password"])
            // Settings go through the environment, so other programs cannot
            // read the password from the command line.
            .env("PGPORT", self.target.port.to_string())
            .env("PGDATABASE", &self.target.database)
            .env("PGUSER", &self.target.user)
            .env("PGCONNECT_TIMEOUT", "10");
        if self.target.tunnel_to.is_empty() {
            command.env("PGHOST", &self.target.host);
        } else {
            command
                .env("PGHOST", &self.target.tunnel_to)
                .env("PGHOSTADDR", "127.0.0.1");
        }
        if let Some(password) = &self.password {
            command.env("PGPASSWORD", password);
        }
        if self.target.tls {
            let trusted = match self.target.ca_file.as_str() {
                // OpenSSL does not know the certificates of Windows.
                "" if needs_port() => crate::trust::system_file(&self.copies)
                    .map_or("system".into(), |f| f.to_string_lossy().into_owned()),
                "" => "system".to_owned(),
                file => file.to_owned(),
            };
            let mode = match self.target.ca_only {
                true => "verify-ca",
                false => "verify-full",
            };
            command.env("PGSSLMODE", mode).env("PGSSLROOTCERT", trusted);
            if !self.target.client_cert.is_empty() {
                command
                    .env("PGSSLCERT", &self.target.client_cert)
                    .env("PGSSLKEY", &self.target.client_key);
            }
        }
        command
    }

    async fn dump(&self, bin: &Path, file: &Path) -> Result<()> {
        let mut command = self.tool(bin, "pg_dump");
        command
            .args(["--format=custom", "--no-publications", "--no-subscriptions"])
            .arg(format!("--file={}", file.display()));
        if self.is_supabase() {
            command.arg("--schema=public");
        }
        run_tool(command, "copy the database").await
    }

    /// Restores a dump into the private server.
    async fn fill(
        bin: &Path,
        server: &LocalServer,
        file: &Path,
        outside: Option<&Outside>,
    ) -> Result<()> {
        let on_copy = Postgres::new(server.target("postgres"), server.password(), "");
        let mut restore = on_copy.tool(bin, "pg_restore");
        let list = server.socket_folder().join("restore.list");
        if let Some(outside) = outside {
            build_outside(&on_copy.connect().await?, outside).await?;
            std::fs::write(&list, restorable(bin, file).await?)?;
            restore.arg(format!("--use-list={}", list.display()));
        }
        restore
            .args(["--exit-on-error", "--dbname=postgres"])
            .arg(file);
        run_tool(restore, "restore the copy").await
    }

    /// The rows of every table that a dump includes.
    async fn count_rows(&self, db: &Client) -> Result<Counts> {
        // Values must be printed the same way on both sides.
        db.batch_execute(
            "SET TimeZone = 'UTC'; SET DateStyle = 'ISO, YMD'; SET IntervalStyle = 'postgres';
             SET bytea_output = 'hex'; SET extra_float_digits = 1; SET lc_monetary = 'C'",
        )
        .await
        .sql()?;
        // `outside` leaves links into other schemas away from Supabase copies.
        let sql = "SELECT n.nspname::text, c.relname::text,
                     (SELECT string_agg(a.attname || ' ' || format_type(a.atttypid, a.atttypmod)
                               || a.attnotnull::text, ',' ORDER BY a.attnum)
                      FROM pg_attribute a
                      WHERE a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped),
                     (SELECT count(*)::text FROM pg_index i WHERE i.indrelid = c.oid),
                     (SELECT count(*)::text FROM pg_constraint k
                      WHERE k.conrelid = c.oid AND k.contype IN ('p', 'u', 'f', 'c', 'x') AND NOT $1)
                   FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                   WHERE c.relkind = 'r' AND c.relpersistence <> 't'
                     AND n.nspname <> 'information_schema' AND n.nspname !~ '^pg_'
                     AND (n.nspname = 'public' OR NOT $1)";
        let mut counts = Counts::new();
        for row in db.query(sql, &[&self.is_supabase()]).await.sql()? {
            let (schema, table): (String, String) = (row.get(0), row.get(1));
            let shape: [Option<String>; 3] = [row.get(2), row.get(3), row.get(4)];
            // The order of the rows does not matter, so their hashes are added up.
            let sql = format!(
                "SELECT count(*), coalesce(sum(('x' || substr(md5(t::text), 1, 16))::bit(64)::bigint
                   ::numeric), 0)::text FROM {}.{} t",
                quote(&schema),
                quote(&table)
            );
            let found = db.query_one(&sql, &[]).await.sql()?;
            let (rows, sum): (i64, String) = (found.get(0), found.get(1));
            let contents = Contents {
                rows: rows as u64,
                print: format!("{shape:?} {sum}"),
            };
            counts.insert(format!("{schema}.{table}"), contents);
        }
        Ok(counts)
    }

    async fn preview_on_neon(&self, neon: &Neon, change: &Checked) -> Result<ChangeSet> {
        let known = look(&self.connect().await?, change).await?;
        let parent = neon.branch_of(&self.target.host).await?;
        let branch = neon.create(&parent).await?;
        let result = async {
            neon.wait(&branch).await?;
            let target = Target {
                host: branch.host.clone(),
                ..self.target.clone()
            };
            let on_branch = Postgres::new(target, self.password.clone(), "");
            let mut tries = 0;
            let copy = loop {
                match on_branch.connect().await {
                    Ok(copy) => break copy,
                    Err(e) if tries == 10 => return Err(e),
                    Err(_) => tokio::time::sleep(Duration::from_secs(2)).await,
                }
                tries += 1;
            };
            try_on_copy(&copy, change, &known).await
        }
        .await;
        report_removal(result, neon.delete(&branch.id).await, &branch.name)
    }

    async fn preview_now(&self, change: &Checked) -> Result<ChangeSet> {
        if let Some(neon) = &self.neon {
            return self.preview_on_neon(neon, change).await;
        }
        let real = self.connect().await?;
        let row = real
            .query_one(
                "SELECT pg_database_size(current_database()), current_setting('search_path')",
                &[],
            )
            .await
            .sql()?;
        let size: i64 = row.get(0);
        if !fits(size) {
            return Err(too_big("This database is", size));
        }
        // The file, the copy, and its log.
        crate::space::check(&self.copies, size as u64, 3)?;
        let search_path: String = row.get(1);
        // Problems found here save the user from waiting for a copy.
        let known = look(&real, change).await?;
        let outside = if self.is_supabase() {
            if change.migration().is_none() {
                let table = &known.tables[find_target(&real, &known.tables, change).await?];
                if !table.sql.starts_with("\"public\".") {
                    return blocked(format!(
                        "DBGuard changes only the public schema of a Supabase project, and {} is \
                         in another one.",
                        table.name
                    ));
                }
            }
            Some(find_outside(&real, &known.tables).await?)
        } else {
            None
        };
        drop(real);

        let bin = find_tools()?;
        let folder = crate::server::copy_folder(&self.copies)?;
        let file = folder.path().join("copy.dump");
        self.dump(&bin, &file).await?;
        let server = {
            let bin = bin.clone();
            tokio::task::spawn_blocking(move || LocalServer::start(&bin, folder))
                .await
                .map_err(|e| Error::Database(e.to_string()))??
        };
        let result = async {
            let on_copy = Postgres::new(server.target("postgres"), server.password(), "");
            Self::fill(&bin, &server, &file, outside.as_ref()).await?;
            std::fs::remove_file(&file)?;

            // A new connection, because PostgreSQL's counters can still include
            // rows that were added earlier on the same one.
            let copy = on_copy.connect().await?;
            copy.execute(
                "SELECT set_config('search_path', $1, false)",
                &[&search_path],
            )
            .await
            .sql()?;
            try_on_copy(&copy, change, &known).await
        }
        .await;
        tokio::task::spawn_blocking(move || server.stop())
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        result
    }
}

/// Reads what the `public` schema needs from Supabase's own schemas. From
/// `auth.users`, for example, only the ids are read.
async fn find_outside(db: &Client, tables: &[PgTable]) -> Result<Outside> {
    let mut outside = Outside::default();
    let rows = db
        .query(
            "SELECT e.extname::text, n.nspname::text FROM pg_extension e
             JOIN pg_namespace n ON n.oid = e.extnamespace WHERE e.extname <> 'plpgsql'",
            &[],
        )
        .await
        .sql()?;
    outside.extensions = rows.iter().map(|r| (r.get(0), r.get(1))).collect();

    let is_public = |t: &PgTable| t.sql.starts_with("\"public\".");
    let mut wanted: BTreeMap<u32, Vec<&Vec<usize>>> = BTreeMap::new();
    for link in tables
        .iter()
        .filter(|t| is_public(t))
        .flat_map(|t| &t.links)
    {
        let lists = wanted.entry(link.parent).or_default();
        if !lists.contains(&&link.parent_columns) {
            lists.push(&link.parent_columns);
        }
    }
    for (oid, lists) in wanted {
        let Some(parent) = tables.iter().find(|t| t.oid == oid && !is_public(t)) else {
            continue;
        };
        let mut used: Vec<usize> = lists.iter().flat_map(|l| l.iter().copied()).collect();
        used.sort_unstable();
        used.dedup();
        let name = |&c: &usize| quote(&parent.columns[c].name);
        let mut parts: Vec<String> = used
            .iter()
            .map(|c| format!("{} {}", name(c), parent.columns[*c].data_type))
            .collect();
        for list in &lists {
            let names: Vec<_> = list.iter().map(name).collect();
            parts.push(format!("UNIQUE ({})", names.join(", ")));
        }
        let schema = parent.sql.split("\".\"").next().unwrap_or_default();
        outside.setup += &format!(
            "CREATE SCHEMA IF NOT EXISTS {schema}\"; CREATE TABLE {} ({});\n",
            parent.sql,
            parts.join(", ")
        );
        let list: Vec<_> = used.iter().map(|c| format!("{}::text", name(c))).collect();
        let sql = format!("SELECT {} FROM {}", list.join(", "), parent.sql);
        outside.parents.push(Parent {
            sql: parent.sql.clone(),
            columns: used
                .iter()
                .map(|c| (name(c), parent.columns[*c].data_type.clone()))
                .collect(),
            rows: read_rows(&db.query(&sql, &[]).await.sql()?, used.len()),
        });
    }
    Ok(outside)
}

/// Column defaults may call these. On the real database they return nothing
/// for DBGuard's connection either, because it is not a signed-in visitor.
const SUPABASE_FUNCTIONS: &str = "
    CREATE ROLE anon; CREATE ROLE authenticated; CREATE ROLE service_role;
    CREATE ROLE authenticator; CREATE ROLE supabase_admin;
    CREATE SCHEMA IF NOT EXISTS auth;
    CREATE FUNCTION auth.uid() RETURNS uuid LANGUAGE sql STABLE AS 'SELECT NULL::uuid';
    CREATE FUNCTION auth.role() RETURNS text LANGUAGE sql STABLE AS 'SELECT NULL::text';
    CREATE FUNCTION auth.email() RETURNS text LANGUAGE sql STABLE AS 'SELECT NULL::text';
    CREATE FUNCTION auth.jwt() RETURNS jsonb LANGUAGE sql STABLE AS 'SELECT NULL::jsonb';";

async fn build_outside(copy: &Client, outside: &Outside) -> Result<()> {
    copy.batch_execute(SUPABASE_FUNCTIONS).await.sql()?;
    for (name, schema) in &outside.extensions {
        // One that this computer does not have matters only if a table uses it.
        // Then restoring stops with a message that names it.
        let sql = format!(
            "CREATE SCHEMA IF NOT EXISTS {s}; CREATE EXTENSION IF NOT EXISTS {} SCHEMA {s}",
            quote(name),
            s = quote(schema)
        );
        let _ = copy.batch_execute(&sql).await;
    }
    copy.batch_execute(&outside.setup).await.sql()?;
    for parent in &outside.parents {
        let (list, values) = text_lists(&parent.rows, parent.columns.len());
        let names: Vec<_> = parent.columns.iter().map(|(n, _)| n.as_str()).collect();
        let casts: Vec<_> = parent
            .columns
            .iter()
            .enumerate()
            .map(|(k, (_, kind))| format!("k{k}::{kind}"))
            .collect();
        let sql = format!(
            "INSERT INTO {} ({}) SELECT {} FROM {list}",
            parent.sql,
            names.join(", "),
            casts.join(", ")
        );
        copy.execute(&sql, &as_params(&values)).await.sql()?;
    }
    Ok(())
}

/// The parts of the dump to restore. Security rules, views and triggers may
/// use schemas that are not in the copy, and webhooks must never run there.
async fn restorable(bin: &Path, file: &Path) -> Result<String> {
    const LEAVE_OUT: &[&str] = &[
        "SCHEMA - public",
        "COMMENT - SCHEMA public",
        "POLICY ",
        "ROW SECURITY ",
        "TRIGGER ",
        "EVENT TRIGGER ",
        "VIEW ",
        "MATERIALIZED VIEW",
        "RULE ",
        "COMMENT ",
    ];
    let output = tokio::process::Command::from(program(bin.join("pg_restore")))
        .arg("--list")
        .arg(file)
        .output()
        .await?;
    if !output.status.success() {
        return blocked("The copy could not be read.");
    }
    let text = String::from_utf8_lossy(&output.stdout);
    // Lines look like `215; 1259 16385 TABLE public customers postgres`.
    let keep = |line: &&str| {
        let entry = line.splitn(4, ' ').nth(3).unwrap_or_default();
        line.starts_with(';') || !LEAVE_OUT.iter().any(|l| entry.starts_with(l))
    };
    Ok(text.lines().filter(keep).collect::<Vec<_>>().join("\n"))
}

pub async fn run_tool(mut command: tokio::process::Command, job: &str) -> Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(TOOL_TIME, command.output())
        .await
        .map_err(|_| Error::Blocked(format!("It took too long to {job}.")))??;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    let first = message
        .lines()
        .find(|l| l.contains("error:"))
        .unwrap_or(message.trim());
    blocked(format!("Could not {job}: {first}"))
}

/// Finds the newest PostgreSQL programs on this computer.
/// Databases that speak PostgreSQL's language but do not behave like it.
fn look_alike(version: &str) -> Result<()> {
    let found = [
        ("CockroachDB", "CockroachDB"),
        ("-YB-", "YugabyteDB"),
        ("Redshift", "Amazon Redshift"),
        ("Aurora DSQL", "Amazon Aurora DSQL"),
        ("Materialize", "Materialize"),
        ("QuestDB", "QuestDB"),
    ]
    .iter()
    .find(|(mark, _)| version.contains(mark));
    match found {
        Some((_, name)) => blocked(format!(
            "This is {name}. It behaves differently from PostgreSQL, so a preview could be \
             wrong. DBGuard does not support it."
        )),
        None => Ok(()),
    }
}

/// The first number in `pg_dump (PostgreSQL) 18.1 (Homebrew)`.
async fn tools_version(bin: &Path) -> Result<i32> {
    let output = tokio::process::Command::from(program(bin.join("pg_dump")))
        .arg("--version")
        .output()
        .await?;
    String::from_utf8_lossy(&output.stdout)
        .split(|c: char| !c.is_ascii_digit())
        .find_map(|part| part.parse().ok())
        .ok_or_else(|| Error::Blocked("The version of pg_dump could not be read.".into()))
}

fn find_tools() -> Result<PathBuf> {
    let mut folders: Vec<PathBuf> = Vec::new();
    for root in ["/opt/homebrew/opt", "/usr/local/opt"] {
        for version in (14..=30).rev() {
            folders.push(format!("{root}/postgresql@{version}/bin").into());
        }
    }
    for version in (14..=30).rev() {
        folders.push(format!("/usr/lib/postgresql/{version}/bin").into());
        folders.push(format!("C:/Program Files/PostgreSQL/{version}/bin").into());
    }
    folders.push("/Applications/Postgres.app/Contents/Versions/latest/bin".into());
    if let Some(path) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&path));
    }
    let suffix = std::env::consts::EXE_SUFFIX;
    folders
        .into_iter()
        .find(|dir| {
            ["pg_dump", "pg_restore", "initdb", "postgres", "pg_ctl"]
                .iter()
                .all(|tool| dir.join(format!("{tool}{suffix}")).exists())
        })
        .ok_or_else(|| {
            Error::Blocked(format!(
                "PostgreSQL's tools are needed to make a preview copy. {}",
                Install([
                    "brew install postgresql@18",
                    "sudo apt install postgresql",
                    "winget install PostgreSQL.PostgreSQL.18",
                ])
            ))
        })
}

/// Settings for a server whose data is thrown away.
const QUICK: [&str; 7] = [
    "fsync=off",
    "full_page_writes=off",
    "shared_buffers=32MB",
    "max_connections=10",
    "autovacuum=off",
    "wal_level=minimal",
    "max_wal_senders=0",
];

/// A PostgreSQL server that exists only for one preview.
pub struct LocalServer {
    bin: PathBuf,
    /// None when `pg_ctl` started it.
    process: Option<Child>,
    folder: Option<TempDir>,
    socket: Option<TempDir>,
    port: Option<Port>,
}

impl LocalServer {
    /// Starts a server inside `folder` with the tools found on this computer.
    /// The tests use it as the real database.
    pub fn start_in(folder: TempDir) -> Result<Self> {
        Self::start_with(&find_tools()?, folder, None)
    }

    fn start(bin: &Path, folder: TempDir) -> Result<Self> {
        let port = needs_port().then(Port::new).transpose()?;
        Self::start_with(bin, folder, port)
    }

    fn start_with(bin: &Path, folder: TempDir, port: Option<Port>) -> Result<Self> {
        let socket = crate::server::socket_folder(&folder)?;
        let data = folder.path().join("data");
        let secret = folder.path().join("password");
        if let Some(port) = &port {
            std::fs::write(&secret, &port.password)?;
        }
        let init = |locale: &[&str]| {
            let mut init = program(bin.join("initdb"));
            init.arg("-D")
                .arg(&data)
                .args(["-U", "postgres", "-E", "UTF8", "--no-sync"]);
            match port {
                Some(_) => init
                    .args(["-A", "scram-sha-256"])
                    .arg(format!("--pwfile={}", secret.display())),
                None => init.args(["-A", "trust"]),
            };
            init.args(locale).output()
        };
        let mut made = init(&[
            "--locale=C",
            "--locale-provider=builtin",
            "--builtin-locale=C.UTF-8",
        ])?;
        if !made.status.success() {
            made = init(&["--locale=C"])?; // before PostgreSQL 17
        }
        if !made.status.success() {
            return blocked(format!(
                "Could not start a preview server: {}",
                String::from_utf8_lossy(&made.stderr).trim()
            ));
        }
        let mut server = Self {
            bin: bin.to_owned(),
            process: None,
            folder: Some(folder),
            socket: Some(socket),
            port,
        };
        if let Some(port) = &server.port {
            std::fs::remove_file(&secret)?;
            start_on_port(bin, &data, port.number)?;
            return Ok(server);
        }
        let process = program(bin.join("postgres"))
            .arg("-D")
            .arg(&data)
            .arg("-k")
            .arg(server.socket_folder())
            .args(["-c", "listen_addresses="])
            .args(QUICK.iter().flat_map(|setting| ["-c", setting]))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let process = server.process.insert(process);
        let ready = server
            .socket
            .as_ref()
            .map(|s| s.path().join(".s.PGSQL.5432"));
        for _ in 0..200 {
            if process.try_wait()?.is_some() {
                return blocked("The preview server stopped while starting.");
            }
            let status = std::fs::read_to_string(data.join("postmaster.pid")).unwrap_or_default();
            if ready.as_ref().is_some_and(|r| r.exists())
                && status.lines().nth(7).is_some_and(|l| l.trim() == "ready")
            {
                return Ok(server);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        blocked("The preview server did not start in time.")
    }

    pub fn socket_folder(&self) -> &Path {
        self.socket.as_ref().map_or(Path::new(""), TempDir::path)
    }

    pub fn target(&self, database: &str) -> Target {
        Target {
            host: match self.port {
                Some(_) => "127.0.0.1".to_owned(),
                None => self.socket_folder().to_string_lossy().into_owned(),
            },
            port: self.port.as_ref().map_or(5432, |p| p.number),
            database: database.to_owned(),
            user: "postgres".to_owned(),
            ..Target::default()
        }
    }

    fn password(&self) -> Option<String> {
        self.port.as_ref().map(|p| p.password.clone())
    }

    /// Stops the server and deletes its files, reporting any problem.
    pub fn stop(mut self) -> Result<()> {
        self.shut_down();
        crate::server::delete_folders([self.folder.take(), self.socket.take()])
    }

    /// Asks the server itself to stop at once. It then gives back its shared
    /// memory, of which macOS has only 32 pieces for all programs together. A
    /// killed server leaves its piece behind until the next restart of the Mac.
    fn shut_down(&mut self) {
        let Some(process) = &mut self.process else {
            if let Some(folder) = &self.folder {
                let data = folder.path().join("data");
                stop_server(&self.bin, &data);
                // Windows deletes a file only after its last user has ended.
                for _ in 0..100 {
                    if std::fs::remove_dir_all(&data).is_ok() || !data.exists() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            return;
        };
        #[cfg(unix)]
        {
            // SAFETY: only sends a signal. The number is that of our own child,
            // which was not waited for yet, so no other program can have it.
            unsafe { libc::kill(process.id() as i32, libc::SIGQUIT) };
        }
        for _ in 0..1000 {
            if !matches!(process.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = process.kill();
        let _ = process.wait();
    }
}

impl Drop for LocalServer {
    fn drop(&mut self) {
        if self.folder.is_some() {
            self.shut_down();
            let _ = crate::server::delete_folders([self.folder.take(), self.socket.take()]);
        }
    }
}

/// Starts a server and waits until it is ready. On Windows, PostgreSQL refuses
/// to run as an administrator. `pg_ctl` gives those rights up for it.
fn start_on_port(bin: &Path, data: &Path, port: u16) -> Result<()> {
    let log = data.join("start.log");
    let mut options =
        format!("-p {port} -c listen_addresses=127.0.0.1 -c unix_socket_directories=");
    for setting in QUICK {
        options += &format!(" -c {setting}");
    }
    let started = program(bin.join("pg_ctl"))
        .arg("-D")
        .arg(data)
        .arg("-l")
        .arg(&log)
        .args(["start", "-w", "-t", "60", "-o", &options])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if started.success() {
        return Ok(());
    }
    let log = std::fs::read(&log).unwrap_or_default();
    let log = String::from_utf8_lossy(&log);
    let why = log.lines().find(|l| l.contains("FATAL")).unwrap_or(&log);
    blocked(format!("Could not start a preview server: {}", why.trim()))
}

fn stop_server(bin: &Path, data: &Path) {
    let _ = program(bin.join("pg_ctl"))
        .arg("-D")
        .arg(data)
        .args(["stop", "-m", "immediate", "-t", "10"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Stops preview servers that outlived a crash, so their files can be deleted.
pub fn stop_leftover_servers(copies: &Path) {
    let Ok(entries) = std::fs::read_dir(copies) else {
        return; // no previews have run yet
    };
    let left = entries.flatten().map(|e| e.path());
    for folder in left.filter(|f| !crate::server::is_in_use(f)) {
        let data = folder.join("data");
        if data.join("postmaster.pid").exists()
            && let Ok(bin) = find_tools()
        {
            stop_server(&bin, &data);
        }
        crate::server::stop_leftover(&folder);
        if let Ok(socket) = std::fs::read_to_string(folder.join(crate::server::SOCKET_NOTE)) {
            let socket = Path::new(&socket);
            let ours = socket
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("dbguard-socket-"));
            if ours {
                let _ = std::fs::remove_dir_all(socket);
            }
        }
    }
}

async fn load_tables(db: &Client) -> Result<Vec<PgTable>> {
    let rows = db
        .query(
            "SELECT c.oid, n.nspname::text, c.relname::text,
               coalesce((SELECT i.indkey::int2[] FROM pg_index i
                         WHERE i.indrelid = c.oid AND i.indisprimary), '{}'),
               CASE
                 WHEN c.relkind = 'p' OR c.relispartition THEN 'is partitioned'
                 WHEN EXISTS (SELECT FROM pg_inherits h WHERE c.oid IN (h.inhrelid, h.inhparent))
                   THEN 'uses inheritance'
                 WHEN c.relhasrules AND EXISTS (SELECT FROM pg_rewrite r WHERE r.ev_class = c.oid)
                   THEN 'has a rule, which could do hidden work'
                 WHEN row_security_active(c.oid)
                   THEN 'has row security that hides rows from this user'
                 ELSE (SELECT 'has a trigger, ' || t.tgname || ', which could do hidden work'
                       FROM pg_trigger t WHERE t.tgrelid = c.oid AND NOT t.tgisinternal
                         AND t.tgenabled <> 'D' LIMIT 1)
               END
             FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
             WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't'
               AND n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname !~ '^pg_toast'
             ORDER BY 2, 3",
            &[],
        )
        .await
        .sql()?;
    let mut tables = Vec::new();
    let mut numbers: HashMap<u32, Vec<i16>> = HashMap::new();
    let mut keys: HashMap<u32, Vec<i16>> = HashMap::new();
    for row in rows {
        let (oid, schema, name): (u32, String, String) = (row.get(0), row.get(1), row.get(2));
        keys.insert(oid, row.get(3));
        tables.push(PgTable {
            oid,
            sql: format!("{}.{}", quote(&schema), quote(&name)),
            name: if schema == "public" {
                name
            } else {
                format!("{schema}.{name}")
            },
            columns: Vec::new(),
            key: Vec::new(),
            links: Vec::new(),
            problem: row.get(4),
        });
    }

    let rows = db
        .query(
            "SELECT a.attrelid, a.attnum, a.attname::text, format_type(a.atttypid, a.atttypmod),
               NOT a.attnotnull, a.attgenerated <> '', a.attidentity <> '',
               pg_get_expr(d.adbin, d.adrelid)
             FROM pg_attribute a
             LEFT JOIN pg_attrdef d ON d.adrelid = a.attrelid AND d.adnum = a.attnum
             WHERE a.attnum > 0 AND NOT a.attisdropped AND a.attrelid = ANY($1)
             ORDER BY a.attrelid, a.attnum",
            &[&tables.iter().map(|t| t.oid).collect::<Vec<_>>()],
        )
        .await
        .sql()?;
    let place: HashMap<u32, usize> = tables.iter().enumerate().map(|(i, t)| (t.oid, i)).collect();
    for row in rows {
        let oid: u32 = row.get(0);
        numbers.entry(oid).or_default().push(row.get(1));
        let identity: bool = row.get(6);
        let generated: bool = row.get(5);
        tables[place[&oid]].columns.push(PgColumn {
            name: row.get(2),
            data_type: row.get(3),
            nullable: row.get(4),
            generated,
            default: if identity {
                Some("nextval()".into())
            } else {
                row.get(7)
            },
        });
    }
    let positions = |oid: u32, wanted: &[i16]| -> Vec<usize> {
        let known = numbers.get(&oid).map(Vec::as_slice).unwrap_or_default();
        wanted
            .iter()
            .filter_map(|n| known.iter().position(|k| k == n))
            .collect()
    };
    for table in &mut tables {
        table.key = positions(table.oid, &keys[&table.oid]);
    }

    let rows = db
        .query(
            "SELECT conrelid, conkey, confrelid, confkey, confdeltype::text FROM pg_constraint
             WHERE contype = 'f' ORDER BY conrelid, conname",
            &[],
        )
        .await
        .sql()?;
    for row in rows {
        let (child, parent): (u32, u32) = (row.get(0), row.get(2));
        if let Some(&i) = place.get(&child) {
            tables[i].links.push(PgLink {
                columns: positions(child, &row.get::<_, Vec<i16>>(1)),
                parent,
                parent_columns: positions(parent, &row.get::<_, Vec<i16>>(3)),
                on_delete: row.get::<_, String>(4).chars().next().unwrap_or('a'),
            });
        }
    }
    Ok(tables)
}

async fn find_target(db: &Client, tables: &[PgTable], change: &Checked) -> Result<usize> {
    let path: Vec<_> = change.table_path().iter().map(|part| quote(part)).collect();
    let oid: Option<u32> = db
        .query_one("SELECT to_regclass($1)::oid", &[&path.join(".")])
        .await
        .sql()?
        .get(0);
    let Some(i) = tables.iter().position(|t| Some(t.oid) == oid) else {
        return blocked(format!(
            "There is no normal table called {}. Views cannot be changed.",
            change.table().unwrap_or_default()
        ));
    };
    usable(&tables[i])?;
    if change.kind() == Kind::Update {
        let referenced = tables
            .iter()
            .flat_map(|t| &t.links)
            .filter(|l| l.parent == tables[i].oid)
            .flat_map(|l| &l.parent_columns);
        for &c in tables[i].key.iter().chain(referenced) {
            if change
                .assigned()
                .iter()
                .any(|a| a.eq_ignore_ascii_case(&tables[i].columns[c].name))
            {
                return blocked(format!(
                    "Changing {} is not supported, because it identifies the row.",
                    tables[i].columns[c].name
                ));
            }
        }
    }
    Ok(i)
}

fn usable(table: &PgTable) -> Result<()> {
    if let Some(problem) = &table.problem {
        return blocked(format!("The table {} {problem}.", table.name));
    }
    if table.key.is_empty() {
        return blocked(format!(
            "The table {} has no primary key, so its rows cannot be tracked safely.",
            table.name
        ));
    }
    Ok(())
}

fn columns_as_text(table: &PgTable, prefix: &str) -> String {
    let list: Vec<_> = table
        .columns
        .iter()
        .map(|c| format!("{prefix}{}::text", quote(&c.name)))
        .collect();
    list.join(", ")
}

fn read_rows(rows: &[tokio_postgres::Row], count: usize) -> Vec<Row> {
    rows.iter()
        .map(|r| {
            (0..count)
                .map(|i| value(r.get::<_, Option<&str>>(i)))
                .collect()
        })
        .collect()
}

fn by_key(table: &PgTable, rows: Vec<Row>) -> Found {
    rows.into_iter()
        .map(|row| (table.key.iter().map(|&i| row[i].clone()).collect(), row))
        .collect()
}

/// `unnest($1::text[], $2::text[]) AS k(k0, k1)` and the lists that fill it.
fn text_lists(rows: &[Row], count: usize) -> (String, Vec<Vec<Option<String>>>) {
    text_lists_after(0, rows, count)
}

/// The same, when the statement has some parameters already.
fn text_lists_after(used: usize, rows: &[Row], count: usize) -> (String, Vec<Vec<Option<String>>>) {
    let lists = (0..count)
        .map(|i| rows.iter().map(|r| text(&r[i])).collect())
        .collect();
    let args: Vec<_> = (1..=count)
        .map(|i| format!("${}::text[]", used + i))
        .collect();
    let names: Vec<_> = (0..count).map(|i| format!("k{i}")).collect();
    (
        format!("unnest({}) AS k({})", args.join(", "), names.join(", ")),
        lists,
    )
}

fn as_params(lists: &[Vec<Option<String>>]) -> Vec<&(dyn ToSql + Sync)> {
    lists.iter().map(|l| l as &(dyn ToSql + Sync)).collect()
}

/// `t."id" = k.k0::integer AND ...`
fn matching(table: &PgTable, columns: &[usize]) -> String {
    let list: Vec<_> = columns
        .iter()
        .enumerate()
        .map(|(k, &c)| {
            let column = &table.columns[c];
            format!("t.{} = k.k{k}::{}", quote(&column.name), column.data_type)
        })
        .collect();
    list.join(" AND ")
}

/// Rows of `table` whose `columns` equal one of `values`.
async fn rows_where(
    db: &Client,
    table: &PgTable,
    columns: &[usize],
    values: &[Row],
    lock: bool,
) -> Result<Vec<Row>> {
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let (list, lists) = text_lists(values, columns.len());
    let sql = format!(
        "SELECT {} FROM {} t WHERE EXISTS (SELECT FROM {list} WHERE {}){}",
        columns_as_text(table, "t."),
        table.sql,
        matching(table, columns),
        if lock { " FOR UPDATE OF t" } else { "" }
    );
    let rows = db.query(&sql, &as_params(&lists)).await.sql()?;
    Ok(read_rows(&rows, table.columns.len()))
}

/// Rows inserted, updated and deleted by this transaction, by table.
async fn counters(db: &Client) -> Result<HashMap<u32, (i64, i64, i64)>> {
    let rows = db
        .query(
            "SELECT relid, n_tup_ins, n_tup_upd, n_tup_del FROM pg_stat_xact_user_tables
             WHERE n_tup_ins + n_tup_upd + n_tup_del > 0",
            &[],
        )
        .await
        .sql()?;
    Ok(rows
        .iter()
        .map(|r| (r.get(0), (r.get(1), r.get(2), r.get(3))))
        .collect())
}

fn too_many(count: usize, table: &PgTable) -> Result<()> {
    if count as i64 > MAX_CHANGED_ROWS {
        return blocked(format!(
            "This changes more than {MAX_CHANGED_ROWS} rows in {}, so split it up.",
            table.name
        ));
    }
    Ok(())
}

/// Runs the statement inside the caller's transaction and returns every row it
/// changed, or an error if anything changed that was not measured.
///
/// A Supabase copy has no triggers, so `real` tells which tables have them in
/// the real database.
async fn measure(db: &Client, change: &Checked, real: &[PgTable]) -> Result<ChangeSet> {
    let mut tables = load_tables(db).await?;
    for known in real {
        if let Some(table) = tables.iter_mut().find(|t| t.name == known.name) {
            table.problem.clone_from(&known.problem);
        }
    }
    let target = find_target(db, &tables, change).await?;
    let mut found: BTreeMap<usize, Vec<RowChange>> = BTreeMap::new();
    let table = &tables[target];

    if change.kind() == Kind::Insert {
        for column in &table.columns {
            check_default(table, column)?;
        }
        let sql = format!("{} RETURNING {}", change.sql(), columns_as_text(table, ""));
        let rows = db.query(&sql, &[]).await.sql()?;
        too_many(rows.len(), table)?;
        found.insert(
            target,
            read_rows(&rows, table.columns.len())
                .into_iter()
                .map(|row| RowChange {
                    before: None,
                    after: Some(row),
                })
                .collect(),
        );
    } else {
        let before = rows_before(db, &tables, target, change).await?;
        db.execute(change.sql(), &[]).await.sql()?;
        for (i, rows) in before {
            let table = &tables[i];
            let keys: Vec<Row> = rows.keys().cloned().collect();
            let mut after = by_key(
                table,
                rows_where(db, table, &table.key, &keys, false).await?,
            );
            let changes: Vec<_> = rows
                .into_iter()
                .map(|(key, row)| RowChange {
                    before: Some(row),
                    after: after.remove(&key),
                })
                .collect();
            found.insert(i, changes);
        }
    }

    let mut counts = counters(db).await?;
    let unexpected = || {
        Error::Blocked(
            "This changed more rows than DBGuard could measure, so it was cancelled.".into(),
        )
    };
    let mut result = ChangeSet::default();
    // The target first, then the linked tables.
    let order = std::iter::once(target).chain(found.keys().copied().filter(|&i| i != target));
    for i in order.collect::<Vec<_>>() {
        let table = &tables[i];
        let mut rows = found.remove(&i).unwrap_or_default();
        let seen = rows.len();
        let (inserted, updated, deleted) = counts.remove(&table.oid).unwrap_or_default();
        let is_deleted = |r: &&RowChange| r.after.is_none();
        let deleted_rows = rows.iter().filter(is_deleted).count();
        let is_insert = change.kind() == Kind::Insert;
        rows.retain(|r| r.before != r.after);
        let updated_rows = if is_insert {
            0
        } else {
            rows.len() - deleted_rows
        };
        let updates_match = if i == target && change.kind() == Kind::Update {
            updated as usize == seen
        } else {
            updated as usize >= updated_rows && (updated == 0) == (updated_rows == 0)
        };
        if deleted as usize != deleted_rows
            || inserted as usize != if is_insert { seen } else { 0 }
            || !updates_match
        {
            return Err(unexpected());
        }
        if rows.is_empty() {
            continue;
        }
        usable(table)?;
        let from_clock = |c: &PgColumn| {
            change
                .clock_columns()
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&c.name))
                || (is_insert && c.default.as_deref().is_some_and(is_computed))
        };
        result.tables.push(TableChange {
            exact: None,
            table: table.name.clone(),
            linked: i != target,
            columns: table.columns.iter().map(|c| c.name.clone()).collect(),
            key: table.key.clone(),
            set_on_apply: if i == target {
                (0..table.columns.len())
                    .filter(|&c| from_clock(&table.columns[c]))
                    .collect()
            } else {
                Vec::new()
            },
            rows,
        });
    }
    if !counts.is_empty() {
        return Err(unexpected());
    }
    Ok(result)
}

fn is_computed(default: &str) -> bool {
    default.contains('(') || default.contains("CURRENT_") || default.contains("LOCALTIME")
}

/// A default can call any function, so only well-known ones are allowed.
fn check_default(table: &PgTable, column: &PgColumn) -> Result<()> {
    const KNOWN: &[&str] = &[
        "nextval",
        "now",
        "clock_timestamp",
        "statement_timestamp",
        "transaction_timestamp",
        "gen_random_uuid",
        "uuidv4",
        "uuidv7",
        "uuid_generate_v4",
        "timezone",
        "varying",
        "numeric",
        "timestamp",
        "time",
        "character",
        "bpchar",
    ];
    let default = column.default.as_deref().unwrap_or_default();
    if column.generated {
        return Ok(());
    }
    for (i, _) in default.match_indices('(') {
        let name: String = default[..i]
            .chars()
            .rev()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        if !name.is_empty() && !KNOWN.contains(&name.as_str()) {
            return blocked(format!(
                "The default for {}.{} calls {name}, which could do hidden work.",
                table.name, column.name
            ));
        }
    }
    Ok(())
}

/// Locks and reads the rows the statement matches, then every row that a
/// foreign key could delete or change because of them.
async fn rows_before(
    db: &Client,
    tables: &[PgTable],
    target: usize,
    change: &Checked,
) -> Result<BTreeMap<usize, Found>> {
    let table = &tables[target];
    let sql = format!(
        "SELECT {} FROM {}{} LIMIT {} FOR UPDATE",
        columns_as_text(table, ""),
        change.source(),
        change
            .filter()
            .map(|f| format!(" WHERE {f}"))
            .unwrap_or_default(),
        MAX_CHANGED_ROWS + 1
    );
    let rows = read_rows(&db.query(&sql, &[]).await.sql()?, table.columns.len());
    too_many(rows.len(), table)?;
    let mut all: BTreeMap<usize, Found> = BTreeMap::new();
    all.insert(target, by_key(table, rows.clone()));
    if change.kind() != Kind::Delete {
        return Ok(all);
    }

    // Rows that will be deleted, whose own links still have to be followed.
    let mut followed: BTreeSet<(usize, Row)> = all[&target]
        .keys()
        .map(|key| (target, key.clone()))
        .collect();
    let mut deleted = vec![(target, rows)];
    while let Some((parent, rows)) = deleted.pop() {
        for (i, child) in tables.iter().enumerate() {
            let links = child
                .links
                .iter()
                .filter(|l| l.parent == tables[parent].oid);
            for link in links.filter(|l| matches!(l.on_delete, 'c' | 'n' | 'd')) {
                let values: Vec<Row> = rows
                    .iter()
                    .map(|r| {
                        link.parent_columns
                            .iter()
                            .map(|&c| r[c].clone())
                            .collect::<Row>()
                    })
                    .filter(|r| !r.contains(&Value::Null))
                    .collect();
                let linked = rows_where(db, child, &link.columns, &values, true).await?;
                if linked.is_empty() {
                    continue;
                }
                usable(child)?;
                let linked = by_key(child, linked);
                if link.on_delete == 'c' {
                    let next: Vec<Row> = linked
                        .iter()
                        .filter(|(key, _)| followed.insert((i, (*key).clone())))
                        .map(|(_, row)| row.clone())
                        .collect();
                    if !next.is_empty() {
                        deleted.push((i, next));
                    }
                }
                let seen = all.entry(i).or_default();
                seen.extend(linked);
                too_many(seen.len(), child)?;
            }
        }
    }
    Ok(all)
}

async fn undo_now(db: &Client, applied: &ChangeSet) -> Result<()> {
    let refuse = |why: String| Err(Error::Conflict(format!("Undo was refused. {why}")));
    let tables = load_tables(db).await?;
    let mut work = Vec::new();
    for change in &applied.tables {
        let Some(table) = tables.iter().find(|t| t.name == change.table) else {
            return refuse(format!("The table {} is gone.", change.table));
        };
        if table.columns.iter().map(|c| &c.name).ne(&change.columns) || table.key != change.key {
            return refuse(format!("The columns of {} have changed.", change.table));
        }
        if let Some(problem) = &table.problem {
            return refuse(format!("{} now {problem}.", change.table));
        }
        let net = change.net();
        let keys: Vec<Row> = net.keys().cloned().collect();
        let real = by_key(table, rows_where(db, table, &table.key, &keys, true).await?);
        if net
            .iter()
            .any(|(key, row)| real.get(key) != row.last.as_ref())
        {
            return refuse(format!("Newer edits were made in {}.", change.table));
        }
        work.push((table, net));
    }
    // Parents before children, so that restored rows have something to point to.
    let mut order: Vec<usize> = Vec::new();
    while order.len() < work.len() {
        let waiting: Vec<usize> = (0..work.len()).filter(|i| !order.contains(i)).collect();
        let next = waiting.iter().copied().find(|&i| {
            work[i].0.links.iter().all(|l| {
                l.parent == work[i].0.oid || !waiting.iter().any(|&w| work[w].0.oid == l.parent)
            })
        });
        order.push(next.unwrap_or(waiting[0]));
    }

    let mut expected: HashMap<u32, (i64, i64, i64)> = HashMap::new();
    let fits = |e: Error| Error::Conflict(format!("Undo was refused. A row no longer fits: {e}."));
    // All in one statement. The database checks links at the end of it, so rows
    // that point to each other in a circle fit too.
    let mut inserts = Vec::new();
    let mut filled = Vec::new();
    for &i in &order {
        let (table, net) = &work[i];
        let restore: Vec<Row> = net
            .values()
            .filter(|r| r.last.is_none())
            .filter_map(|r| r.initial.clone())
            .collect();
        if restore.is_empty() {
            continue;
        }
        let writable: Vec<usize> = (0..table.columns.len())
            .filter(|&c| !table.columns[c].generated)
            .collect();
        let values: Vec<Row> = restore
            .iter()
            .map(|r| writable.iter().map(|&c| r[c].clone()).collect())
            .collect();
        let (list, lists) = text_lists_after(filled.len(), &values, writable.len());
        let names: Vec<_> = writable
            .iter()
            .map(|&c| quote(&table.columns[c].name))
            .collect();
        let casts: Vec<_> = writable
            .iter()
            .enumerate()
            .map(|(k, &c)| format!("k{k}::{}", table.columns[c].data_type))
            .collect();
        inserts.push(format!(
            "w{i} AS (INSERT INTO {} ({}) OVERRIDING SYSTEM VALUE SELECT {} FROM {list})",
            table.sql,
            names.join(", "),
            casts.join(", ")
        ));
        filled.extend(lists);
        expected.entry(table.oid).or_default().0 += restore.len() as i64;
    }
    if !inserts.is_empty() {
        let sql = format!("WITH {} SELECT 1", inserts.join(", "));
        db.execute(&sql, &as_params(&filled))
            .await
            .sql()
            .map_err(fits)?;
    }
    for &i in &order {
        let (table, net) = &work[i];
        for row in net.values() {
            let (Some(initial), Some(last)) = (&row.initial, &row.last) else {
                continue;
            };
            let changed: Vec<usize> = (0..initial.len())
                .filter(|&c| initial[c] != last[c] && !table.columns[c].generated)
                .collect();
            let columns: Vec<usize> = changed.iter().chain(&table.key).copied().collect();
            let values: Vec<Option<String>> = columns.iter().map(|&c| text(&initial[c])).collect();
            let part = |n: usize| {
                let column = &table.columns[columns[n]];
                format!(
                    "{} = ${}::text::{}",
                    quote(&column.name),
                    n + 1,
                    column.data_type
                )
            };
            let sql = format!(
                "UPDATE {} SET {} WHERE {}",
                table.sql,
                (0..changed.len()).map(part).collect::<Vec<_>>().join(", "),
                (changed.len()..columns.len())
                    .map(part)
                    .collect::<Vec<_>>()
                    .join(" AND ")
            );
            let params: Vec<&(dyn ToSql + Sync)> =
                values.iter().map(|v| v as &(dyn ToSql + Sync)).collect();
            db.execute(&sql, &params).await.sql().map_err(fits)?;
            expected.entry(table.oid).or_default().1 += 1;
        }
    }
    for &i in order.iter().rev() {
        let (table, net) = &work[i];
        let remove: Vec<Row> = net
            .iter()
            .filter(|(_, r)| r.initial.is_none() && r.last.is_some())
            .map(|(key, _)| key.clone())
            .collect();
        if remove.is_empty() {
            continue;
        }
        let (list, lists) = text_lists(&remove, table.key.len());
        let sql = format!(
            "DELETE FROM {} t WHERE EXISTS (SELECT FROM {list} WHERE {})",
            table.sql,
            matching(table, &table.key)
        );
        db.execute(&sql, &as_params(&lists))
            .await
            .sql()
            .map_err(fits)?;
        expected.entry(table.oid).or_default().2 += remove.len() as i64;
    }

    // Different counts mean that newer rows were pulled in through a link.
    if counters(db).await? != expected {
        return refuse("Newer rows depend on this data.".into());
    }
    for (table, net) in &work {
        let keys: Vec<Row> = net.keys().cloned().collect();
        let real = by_key(
            table,
            rows_where(db, table, &table.key, &keys, false).await?,
        );
        if net
            .iter()
            .any(|(key, row)| real.get(key) != row.initial.as_ref())
        {
            return refuse(format!(
                "A row in {} could not be restored exactly.",
                table.name
            ));
        }
    }
    Ok(())
}

/// Commits, and tells a refused commit apart from a lost connection.
async fn commit(db: &Client) -> Result<()> {
    match db.batch_execute("COMMIT").await {
        Ok(()) => Ok(()),
        Err(e) if e.as_db_error().is_some() => Err(db_error(e)),
        Err(e) => Err(Error::Unknown(format!(
            "The connection was lost while saving: {e}. Check the real rows."
        ))),
    }
}

#[async_trait]
impl Connector for Postgres {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            undo: true,
            linked_impact: true,
            copy_method: "pg_dump and a private local server",
        }
    }

    fn check(&self, statement: &str) -> Result<Checked> {
        check(statement, Dialect::Postgres)
    }

    async fn test(&self) -> Result<String> {
        if let Some(neon) = &self.neon {
            neon.branch_of(&self.target.host).await?; // also checks the API key
        }
        let db = self.connect().await?;
        let sql = "SELECT version(), current_setting('server_version')";
        let row = db.query_one(sql, &[]).await.sql()?;
        let (full, short): (String, String) = (row.get(0), row.get(1));
        look_alike(&full)?;
        Ok(format!("PostgreSQL {short}"))
    }

    async fn problems(&self) -> Result<Vec<Problem>> {
        if self.neon.is_some() {
            return Ok(Vec::new()); // the copy is made by Neon
        }
        let sql = "SELECT current_setting('server_version_num')::int / 10000,
                     pg_database_size(current_database())";
        let row = self.connect().await?.query_one(sql, &[]).await.sql()?;
        let (version, size): (i32, i64) = (row.get(0), row.get(1));
        let mut problems = Vec::new();
        if !fits(size) {
            problems.push(too_big("This database is", size).into());
        } else if let Err(e) = crate::space::check(&self.copies, size as u64, 3) {
            problems.push(e.into());
        }
        match find_tools() {
            Err(e) => problems.push(e.into()),
            Ok(bin) => {
                let mine = tools_version(&bin).await?;
                if mine < version {
                    problems.push(Problem {
                        text: format!(
                            "This database is PostgreSQL {version}, but the tools on this \
                             computer are version {mine}. They have to be at least as new."
                        ),
                        command: Some(match std::env::consts::OS {
                            "macos" => format!("brew install postgresql@{version}"),
                            "windows" => format!("winget install PostgreSQL.PostgreSQL.{version}"),
                            _ => format!("sudo apt install postgresql-{version}"),
                        }),
                    });
                }
            }
        }
        Ok(problems)
    }

    async fn pending(&self, bundle: Bundle) -> Result<Bundle> {
        migrate::pending(&mut Open(&self.connect().await?), bundle).await
    }

    async fn back_up(&self, file: &Path) -> Result<BackedUp> {
        let real = self.connect().await?;
        let sql = "SELECT pg_database_size(current_database())";
        let size: i64 = real.query_one(sql, &[]).await.sql()?.get(0);
        if !fits(size) {
            return Err(too_big("This database is", size));
        }
        crate::space::check(&self.copies, size as u64, 4)?;
        let before = self.count_rows(&real).await?;
        let outside = if self.is_supabase() {
            Some(find_outside(&real, &load_tables(&real).await?).await?)
        } else {
            None
        };
        let bin = find_tools()?;
        self.dump(&bin, file).await?;
        let after = self.count_rows(&real).await?;
        drop(real);

        let folder = crate::server::copy_folder(&self.copies)?;
        let server = {
            let bin = bin.clone();
            tokio::task::spawn_blocking(move || LocalServer::start(&bin, folder))
                .await
                .map_err(|e| Error::Database(e.to_string()))??
        };
        let result = async {
            Self::fill(&bin, &server, file, outside.as_ref()).await?;
            let copy = Postgres::new(server.target("postgres"), server.password(), "");
            // Only `public` was dumped from Supabase.
            let mut restored = self.count_rows(&copy.connect().await?).await?;
            if self.is_supabase() {
                restored.retain(|table, _| table.starts_with("public."));
            }
            verify(&before, &after, &restored)
        }
        .await;
        tokio::task::spawn_blocking(move || server.stop())
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        let mut made = result?;
        if self.is_supabase() {
            made.note = "This has the public schema only. Users, files and other parts that \
                         Supabase manages are not in it."
                .into();
        }
        Ok(made)
    }

    async fn restore(&self, _: &BackedUp, file: &Path, name: &str) -> Result<String> {
        if self.is_supabase() {
            return blocked(
                "A Supabase project has only one database, and this app never restores over it. \
                 Save the backup as a file and restore it into a new project with pg_restore, or \
                 use Supabase's own backups under Database, Backups.",
            );
        }
        let bin = find_tools()?;
        // PostgreSQL cuts longer names.
        let start: String = self.target.database.chars().take(30).collect();
        let name = format!("{start}_{name}");
        let real = self.connect().await?;
        let row = real
            .query_one(
                "SELECT pg_encoding_to_char(encoding)::text, datcollate::text, datctype::text
                 FROM pg_database WHERE datname = current_database()",
                &[],
            )
            .await
            .sql()?;
        let text = |i: usize| row.get::<_, String>(i).replace('\'', "''");
        real.batch_execute(&format!(
            "CREATE DATABASE {} TEMPLATE template0 ENCODING '{}' LC_COLLATE '{}' LC_CTYPE '{}'",
            quote(&name),
            text(0),
            text(1),
            text(2)
        ))
        .await
        .sql()?;
        let mut restore = self.tool(&bin, "pg_restore");
        restore
            .arg("--exit-on-error")
            .arg(format!("--dbname={name}"))
            .arg(file);
        if let Err(e) = run_tool(restore, "restore the backup").await {
            real.batch_execute(&format!("DROP DATABASE {}", quote(&name)))
                .await
                .sql()?;
            return Err(e);
        }
        Ok(name)
    }

    async fn read_schema(&self) -> Result<Vec<Table>> {
        let tables = load_tables(&self.connect().await?).await?;
        let names: HashMap<u32, String> = tables.iter().map(|t| (t.oid, t.name.clone())).collect();
        Ok(tables
            .into_iter()
            .map(|t| Table {
                links: t
                    .links
                    .iter()
                    .map(|l| Link {
                        columns: l
                            .columns
                            .iter()
                            .map(|&c| t.columns[c].name.clone())
                            .collect(),
                        references_table: names.get(&l.parent).cloned().unwrap_or_default(),
                    })
                    .collect(),
                columns: t
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Column {
                        name: c.name.clone(),
                        data_type: c.data_type.clone(),
                        nullable: c.nullable,
                        primary_key: t.key.contains(&i),
                    })
                    .collect(),
                name: t.name,
            })
            .collect())
    }

    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows> {
        if query.kind() != Kind::Select {
            return blocked("Only SELECT can read rows.");
        }
        let db = self.connect().await?;
        db.batch_execute("BEGIN READ ONLY").await.sql()?;
        // `prepare` refuses text that holds more than one statement.
        let sql = format!("SELECT * FROM ({}\n) AS q LIMIT {}", query.sql(), limit + 1);
        let statement = db.prepare(&sql).await.sql()?;
        let columns = statement
            .columns()
            .iter()
            .map(|c| c.name().to_owned())
            .collect();
        let mut rows: Vec<Row> = db
            .simple_query(&sql)
            .await
            .sql()?
            .into_iter()
            .filter_map(|m| match m {
                SimpleQueryMessage::Row(r) => Some((0..r.len()).map(|i| value(r.get(i))).collect()),
                _ => None,
            })
            .collect();
        let truncated = rows.len() > limit;
        rows.truncate(limit);
        Ok(Rows {
            columns,
            rows,
            truncated,
        })
    }

    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        self.preview_now(change).await
    }

    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        let real = self.connect().await?;
        if change.checked().migration().is_some() {
            real.batch_execute(MIGRATION).await.sql()?;
        }
        real.batch_execute("BEGIN").await.sql()?;
        let checked = async {
            if let (Some(migration), Some(approved)) =
                (change.checked().migration(), &change.preview().migration)
            {
                let done = migrate::apply(&mut Open(&real), migration, approved).await?;
                return save_undo(&ChangeSet {
                    migration: Some(done),
                    ..ChangeSet::default()
                });
            }
            let applied = measure(&real, change.checked(), &[]).await?;
            if !applied.same_effect(change.preview()) {
                return Err(Error::Conflict(
                    "The data changed after the preview, so nothing was saved. \
                     Ask the agent to send the change again."
                        .into(),
                ));
            }
            save_undo(&applied)
        }
        .await;
        if let Err(e) = checked {
            // If this fails the connection is gone, which also rolls back.
            let _ = real.batch_execute("ROLLBACK").await;
            return Err(e);
        }
        commit(&real).await
    }

    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        let real = self.connect().await?;
        real.batch_execute("BEGIN").await.sql()?;
        let work = match &applied.migration {
            Some(done) => migrate::undo(&mut Open(&real), done).await,
            None => undo_now(&real, applied).await,
        };
        if let Err(e) = work {
            let _ = real.batch_execute("ROLLBACK").await;
            return Err(e);
        }
        commit(&real).await
    }

    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        let db = self.connect().await?;
        if let Some(done) = &applied.migration {
            return migrate::real_state(&mut Open(&db), done).await;
        }
        let tables = load_tables(&db).await?;
        let (mut before, mut after) = (true, true);
        for change in &applied.tables {
            let Some(table) = tables.iter().find(|t| t.name == change.table) else {
                return Ok(RealState::Neither);
            };
            let net = change.net();
            let keys: Vec<Row> = net.keys().cloned().collect();
            let real = by_key(
                table,
                rows_where(&db, table, &table.key, &keys, false).await?,
            );
            before &= net
                .iter()
                .all(|(key, row)| real.get(key) == row.initial.as_ref());
            after &= net
                .iter()
                .all(|(key, row)| real.get(key) == row.last.as_ref());
        }
        Ok(match (before, after) {
            (true, false) => RealState::Before,
            (false, true) => RealState::After,
            _ => RealState::Neither,
        })
    }

    async fn remove_leftovers(&self) -> Result<()> {
        if let Some(neon) = &self.neon {
            return neon.remove_leftovers().await;
        }
        let copies = self.copies.clone();
        tokio::task::spawn_blocking(move || remove_copies(&copies))
            .await
            .map_err(|e| Error::Database(e.to_string()))?
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    /// How every preview works on Windows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_on_a_port_needs_its_password() {
        let start = || {
            let folder = TempDir::new()?;
            LocalServer::start_with(&find_tools()?, folder, Some(Port::new()?))
        };
        let server = tokio::task::spawn_blocking(start).await.unwrap().unwrap();
        let open = |password| Postgres::new(server.target("postgres"), password, "");
        assert_eq!(server.target("postgres").host, "127.0.0.1");
        assert!(open(None).connect().await.is_err());
        assert!(open(Some("wrong".into())).connect().await.is_err());
        open(server.password()).connect().await.unwrap();
        server.stop().unwrap();
    }
}
