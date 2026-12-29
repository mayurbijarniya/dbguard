//! MySQL and MariaDB connector.
//!
//! Rows deleted by a foreign key fire no triggers here and appear in no
//! counter. So on the copy, every table gets a fingerprint before and after the
//! change. If a row that was not measured differs, the change is blocked.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use crate::backup::{Contents, Counts, verify};
use async_trait::async_trait;
use dbguard_core::{
    Error, Result,
    check::{Checked, Dialect, Kind, check},
    connector::{ApprovedChange, Capabilities, Connector, RealState, SaveUndo},
    effect::Migrated,
    migration::Bundle,
    model::{
        Auth, BackedUp, ChangeSet, Column, DatabaseKind, Link, Problem, Row, RowChange, Rows,
        Service, Table, TableChange, Target, Value, plural,
    },
};
use mysql_async::{Conn, OptsBuilder, Params, SslOpts, Value as Raw, prelude::Queryable};
use tempfile::TempDir;
use tokio::sync::OnceCell;

use crate::migrate::{self, Session, Structure, Texts};
use crate::{
    alive,
    branches::{PlanetScale, report_removal},
    bridge::{self, Address, Bridge, Start},
    postgres::{is_local, run_tool},
    server::{Port, Server, needs_port, pid_file, socket_folder},
    space::{fits, too_big},
    sqlite::{MAX_CHANGED_ROWS, remove_copies},
    tools::{Install, program},
};

/// Rows looked up in one query.
const BATCH: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Mysql,
    Mariadb,
}

impl Flavor {
    pub fn of(kind: DatabaseKind) -> Self {
        match kind {
            DatabaseKind::Mariadb => Flavor::Mariadb,
            _ => Flavor::Mysql,
        }
    }
}

pub struct Mysql {
    flavor: Flavor,
    target: Target,
    password: Option<String>,
    copies: PathBuf,
    planetscale: Option<PlanetScale>,
    /// Open for as long as this connector lives.
    bridge: OnceCell<Bridge>,
}

struct MyColumn {
    name: String,
    /// Short type, such as `decimal`.
    kind: String,
    /// Full type, such as `decimal(10,2) unsigned`.
    full_type: String,
    nullable: bool,
    generated: bool,
    auto_increment: bool,
    /// The default is worked out for each row, for example from the clock.
    computed_default: bool,
    has_default: bool,
    /// Has `ON UPDATE CURRENT_TIMESTAMP`.
    set_on_update: bool,
}

struct MyLink {
    columns: Vec<usize>,
    parent: String,
    parent_columns: Vec<String>,
    on_delete: String,
}

struct MyTable {
    name: String,
    columns: Vec<MyColumn>,
    key: Vec<usize>,
    links: Vec<MyLink>,
    problem: Option<String>,
}

type Found = BTreeMap<Row, Row>;

fn db_error(e: mysql_async::Error) -> Error {
    match e {
        mysql_async::Error::Server(e) if e.code == 1205 || e.code == 1213 => Error::Database(
            "Another program is using these rows right now. Nothing was changed. Try again.".into(),
        ),
        mysql_async::Error::Server(e) => Error::Database(e.message),
        e => Error::Database(e.to_string()),
    }
}

trait Sql<T> {
    fn sql(self) -> Result<T>;
}
impl<T> Sql<T> for std::result::Result<T, mysql_async::Error> {
    fn sql(self) -> Result<T> {
        self.map_err(db_error)
    }
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

fn utf8(bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).map_err(|_| Error::Blocked("A text value is not valid UTF-8.".into()))
}

impl MyColumn {
    fn is_binary(&self) -> bool {
        self.kind.ends_with("blob")
            || self.kind.ends_with("binary")
            || matches!(
                self.kind.as_str(),
                "geometry"
                    | "point"
                    | "linestring"
                    | "polygon"
                    | "multipoint"
                    | "multilinestring"
                    | "multipolygon"
                    | "geomcollection"
                    | "geometrycollection"
                    | "vector"
            )
    }

    /// SQL that writes this column as text without losing anything.
    fn read(&self) -> String {
        let name = quote(&self.name);
        match self.kind.as_str() {
            _ if self.is_binary() => format!("HEX({name})"),
            // Shown alone, a FLOAT is rounded to 6 digits.
            "float" => format!("CAST({name} + 0E0 AS CHAR)"),
            "bit" => format!("CAST({name} + 0 AS CHAR)"),
            _ => format!("CAST({name} AS CHAR)"),
        }
    }

    /// SQL that turns that text back into a value of this column's type.
    fn write(&self, flavor: Flavor) -> String {
        match self.kind.as_str() {
            _ if self.is_binary() => "UNHEX(?)".into(),
            "float" | "double" => "(? + 0E0)".into(),
            "decimal" => {
                let plain = self.full_type.split(' ').next().unwrap_or("decimal(65,30)");
                format!("CAST(? AS {plain})")
            }
            "date" => "CAST(? AS DATE)".into(),
            "datetime" | "timestamp" => "CAST(? AS DATETIME(6))".into(),
            "time" => "CAST(? AS TIME(6))".into(),
            "json" if flavor == Flavor::Mysql => "CAST(? AS JSON)".into(),
            _ => "?".into(),
        }
    }

    fn value(&self, raw: Raw) -> Result<Value> {
        Ok(match raw {
            Raw::NULL => Value::Null,
            Raw::Bytes(bytes) => {
                let text = utf8(bytes)?;
                if self.is_binary() {
                    Value::Blob(from_hex(&text)?)
                } else {
                    Value::Text(text)
                }
            }
            other => Value::Text(other.as_sql(true)),
        })
    }
}

fn from_hex(text: &str) -> Result<Vec<u8>> {
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16))
        .collect::<std::result::Result<_, _>>()
        .map_err(|e| Error::Database(format!("A binary value could not be read: {e}")))
}

fn param(column: &MyColumn, value: &Value) -> Raw {
    match value {
        Value::Null => Raw::NULL,
        Value::Int(t) | Value::Real(t) | Value::Text(t) => {
            // As text, numbers above 9223372036854775807 would be changed.
            let whole =
                column.kind.ends_with("int") || matches!(column.kind.as_str(), "bit" | "year");
            if whole && let Ok(n) = t.parse::<u64>() {
                return Raw::UInt(n);
            }
            if whole && let Ok(n) = t.parse::<i64>() {
                return Raw::Int(n);
            }
            Raw::Bytes(t.clone().into_bytes())
        }
        Value::Blob(bytes) => Raw::Bytes(
            bytes
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<String>()
                .into_bytes(),
        ),
    }
}

struct Tools {
    server: PathBuf,
    dump: PathBuf,
    client: PathBuf,
    install: PathBuf,
    /// Where the server belongs, if it was moved.
    home: Option<PathBuf>,
}

/// Databases that speak MySQL's language but do not behave like it.
fn look_alike(version: &str, service: Service) -> Result<()> {
    let found = [
        ("TiDB", "TiDB"),
        ("SingleStore", "SingleStore"),
        ("MemSQL", "SingleStore"),
        ("OceanBase", "OceanBase"),
        ("StarRocks", "StarRocks"),
        ("Doris", "Doris"),
    ]
    .iter()
    .find(|(mark, _)| version.contains(mark));
    if let Some((_, name)) = found {
        return blocked(format!(
            "This is {name}. It behaves differently from MySQL, so a preview could be wrong. \
             DBGuard does not support it."
        ));
    }
    if version.contains("Vitess") && service != Service::Planetscale {
        return blocked(
            "This is Vitess, which can spread a change over several servers. DBGuard supports \
             it only on PlanetScale.",
        );
    }
    Ok(())
}

async fn size_of(db: &mut Conn) -> Result<i64> {
    let size: Option<i64> = db
        .query_first(
            "SELECT CAST(coalesce(sum(data_length), 0) AS SIGNED)
             FROM information_schema.tables WHERE table_schema = database()",
        )
        .await
        .sql()?;
    Ok(size.unwrap_or_default())
}

/// On Linux, MariaDB also comes under the names of MySQL's programs.
fn is_mariadb(program: &Path) -> bool {
    std::fs::canonicalize(program).is_ok_and(|real| {
        real.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("mariadb"))
    })
}

fn find_tools(flavor: Flavor) -> Result<Tools> {
    let mut folders: Vec<PathBuf> = Vec::new();
    let formulas: &[&str] = match flavor {
        Flavor::Mysql => &["mysql", "mysql@9.7", "mysql@8.4", "mysql@8.0"],
        Flavor::Mariadb => &["mariadb", "mariadb@11.8", "mariadb@11.4", "mariadb@10.11"],
    };
    for root in ["/opt/homebrew/opt", "/usr/local/opt"] {
        folders.extend(
            formulas
                .iter()
                .map(|f| PathBuf::from(format!("{root}/{f}/bin"))),
        );
    }
    folders.push("/usr/local/mysql/bin".into());
    if cfg!(windows) {
        folders.extend(crate::tools::windows_folders(match flavor {
            Flavor::Mysql => "MySQL",
            Flavor::Mariadb => "MariaDB",
        }));
    }
    if let Some(path) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&path));
    }
    folders.push("/usr/sbin".into());
    let find = |names: &[&str]| {
        folders.iter().find_map(|dir| {
            names
                .iter()
                .map(|n| dir.join(format!("{n}{}", std::env::consts::EXE_SUFFIX)))
                .find(|p| p.exists() && (flavor == Flavor::Mariadb || !is_mariadb(p)))
        })
    };
    let (names, hint): ([&[&str]; 4], _) = match flavor {
        Flavor::Mysql => (
            [&["mysqld"], &["mysqldump"], &["mysql"], &["mysqld"]],
            Install([
                "brew install mysql",
                "https://dev.mysql.com/doc/refman/en/linux-installation.html",
                "winget install Oracle.MySQL",
            ]),
        ),
        Flavor::Mariadb => (
            [
                &["mariadbd"],
                &["mariadb-dump"],
                &["mariadb"],
                &["mariadb-install-db"],
            ],
            Install([
                "brew install mariadb",
                "sudo apt install mariadb-server",
                "winget install MariaDB.Server",
            ]),
        ),
    };
    match names.map(find) {
        [Some(server), Some(dump), Some(client), Some(install)] => Ok(Tools {
            server,
            dump,
            client,
            install,
            home: None,
        }),
        _ => blocked(format!(
            "{flavor:?}'s tools are needed to make a preview copy. {hint}"
        )),
    }
}

/// Ubuntu ties the installed `mysqld` to the folders of the system's own server
/// with AppArmor, by its path. A preview belongs to the user and not to that
/// server, so it runs from a copy of the program among its own files.
fn leave_system_rules(tools: &mut Tools, folder: &Path) -> Result<()> {
    let real = std::fs::canonicalize(&tools.server)?;
    let rules = real.to_string_lossy().trim_matches('/').replace('/', ".");
    if !cfg!(target_os = "linux") || !Path::new("/etc/apparmor.d").join(rules).exists() {
        return Ok(());
    }
    let copy = folder.join("mysqld");
    std::fs::copy(&real, &copy)?;
    // It finds its messages and character sets relative to this.
    tools.home = real.parent().and_then(Path::parent).map(Path::to_owned);
    tools.install.clone_from(&copy);
    tools.server = copy;
    Ok(())
}

/// A MySQL or MariaDB server that exists only for one preview.
pub struct LocalServer {
    server: Server,
    port: Option<Port>,
}

/// Which part of MySQL deletes the rows that a link leads to. The two do not
/// always leave the same rows, so a copy must use the same one as the original.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Links {
    /// New in MySQL 9.6, and what it does unless told otherwise.
    Server,
    InnoDb,
}

impl Links {
    async fn of(db: &mut Conn) -> Result<Self> {
        let row: Option<(String, String)> = db
            .query_first("SHOW GLOBAL VARIABLES LIKE 'innodb_native_foreign_keys'")
            .await
            .sql()?;
        Ok(match row {
            Some((_, on)) if on.eq_ignore_ascii_case("OFF") => Links::Server,
            _ => Links::InnoDb,
        })
    }
}

const SOCKET: &str = "my.sock";
/// Linux packages name a folder for files that only the system's own server may
/// open. A preview has no use for one, and would not start.
const NO_FILES: &str = "--secure-file-priv=NULL";

impl LocalServer {
    /// The tests use this one as the real database. It follows links in the way
    /// that a new server does.
    pub fn start_in(flavor: Flavor, folder: TempDir) -> Result<Self> {
        Self::start_with(flavor, folder, None, Links::Server)
    }

    /// The same, but InnoDB follows the links, as before MySQL 9.6.
    pub fn start_with_older_links(flavor: Flavor, folder: TempDir) -> Result<Self> {
        Self::start_with(flavor, folder, None, Links::InnoDb)
    }

    fn start(flavor: Flavor, folder: TempDir, links: Links) -> Result<Self> {
        let port = needs_port().then(Port::new).transpose()?;
        Self::start_with(flavor, folder, port, links)
    }

    fn start_with(
        flavor: Flavor,
        folder: TempDir,
        port: Option<Port>,
        links: Links,
    ) -> Result<Self> {
        let mut tools = find_tools(flavor)?;
        if flavor == Flavor::Mysql {
            leave_system_rules(&mut tools, folder.path())?;
        }
        let socket = socket_folder(&folder)?;
        let data_option = format!("--datadir={}", folder.path().join("data").display());
        // At startup MariaDB deletes temporary tables from its temp folder, which
        // would break other servers if they shared it.
        let temp = folder.path().join("tmp");
        std::fs::create_dir(&temp)?;

        let mut init = program(&tools.install);
        init.env("TMPDIR", &temp);
        match flavor {
            // A different program with the same name, which knows only this.
            Flavor::Mariadb if cfg!(windows) => &mut init,
            _ => init.arg("--no-defaults"),
        };
        match flavor {
            Flavor::Mariadb if cfg!(windows) => &mut init,
            Flavor::Mysql => init.args([
                "--initialize-insecure",
                "--innodb-redo-log-capacity=8M",
                NO_FILES,
            ]),
            Flavor::Mariadb => init.args([
                "--auth-root-authentication-method=normal",
                "--skip-test-db",
                "--innodb-log-file-size=8M",
            ]),
        };
        let home = tools
            .home
            .iter()
            .map(|h| format!("--basedir={}", h.display()));
        init.args(home.clone());
        let made = init.arg(&data_option).stdin(Stdio::null()).output()?;
        if !made.status.success() {
            return blocked(format!(
                "Could not start a preview server: {}",
                String::from_utf8_lossy(&made.stderr).trim()
            ));
        }

        let mut command = program(&tools.server);
        command
            .env("TMPDIR", &temp)
            .arg("--no-defaults")
            .args(home)
            .arg(&data_option)
            .arg(format!("--tmpdir={}", temp.display()))
            .arg(format!("--pid-file={}", pid_file(&folder).display()))
            .args(["--skip-log-bin", "--innodb-flush-log-at-trx-commit=0"])
            .args(["--innodb-buffer-pool-size=64M", "--performance-schema=OFF"]);
        match flavor {
            Flavor::Mysql => {
                command.args(["--mysqlx=OFF", "--innodb-redo-log-capacity=8M", NO_FILES])
            }
            Flavor::Mariadb => command.arg("--innodb-log-file-size=8M"),
        };
        if flavor == Flavor::Mysql && links == Links::InnoDb {
            // Versions that know no other way ignore this.
            command.arg("--loose-innodb-native-foreign-keys=ON");
        }
        let first = folder.path().join("first.sql");
        match &port {
            Some(port) => {
                // Runs before the first login is answered.
                let sql = format!(
                    "ALTER USER 'root'@'localhost' IDENTIFIED BY '{}';\n",
                    port.password
                );
                std::fs::write(&first, sql)?;
                command
                    .args(["--bind-address=127.0.0.1", "--socket="])
                    .arg(format!("--port={}", port.number))
                    .arg(format!("--init-file={}", first.display()))
            }
            None => command
                .arg("--skip-networking")
                .arg(format!("--socket={}", socket.path().join(SOCKET).display())),
        };
        let server = Server::start(command, folder, socket, SOCKET, port.as_ref())?;
        Ok(Self { server, port })
    }

    fn socket_path(&self) -> PathBuf {
        self.server.socket(SOCKET)
    }

    pub fn target(&self, database: &str) -> Target {
        Target {
            host: match self.port {
                Some(_) => "127.0.0.1".to_owned(),
                None => self.socket_path().to_string_lossy().into_owned(),
            },
            port: self.port.as_ref().map_or(3306, |p| p.number),
            database: database.to_owned(),
            user: "root".to_owned(),
            ..Target::default()
        }
    }

    fn password(&self) -> Option<String> {
        self.port.as_ref().map(|p| p.password.clone())
    }

    pub fn stop(self) -> Result<()> {
        self.server.stop()
    }
}

struct Open<'a>(&'a mut Conn);

fn as_text(raw: Raw) -> Option<String> {
    match plain_value(raw) {
        Value::Null => None,
        Value::Int(t) | Value::Real(t) | Value::Text(t) => Some(t),
        Value::Blob(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
    }
}

/// A lost connection is not the same as a refused step, because the server may
/// have finished the step.
fn step_error(e: mysql_async::Error) -> Error {
    match e {
        e @ mysql_async::Error::Server(_) => db_error(e),
        e => Error::Unknown(format!(
            "The connection was lost while saving: {e}. Check the real structure."
        )),
    }
}

impl Session for Open<'_> {
    fn dialect(&self) -> Dialect {
        Dialect::Mysql
    }
    async fn rows(&mut self, sql: &str) -> Result<Texts> {
        let found: Vec<mysql_async::Row> = self.0.query(sql).await.map_err(step_error)?;
        Ok(found
            .into_iter()
            .map(|r| r.unwrap().into_iter().map(as_text).collect())
            .collect())
    }
    async fn run(&mut self, sql: &str) -> Result<u64> {
        // Prepared statements refuse text that holds more than one statement.
        self.0.exec_drop(sql, ()).await.map_err(step_error)?;
        Ok(self.0.affected_rows())
    }
}

/// What a preview needs to know about the real database.
struct Real {
    tables: Vec<MyTable>,
    structure: Option<Structure>,
}

async fn look(db: &mut Conn, flavor: Flavor, change: &Checked) -> Result<Real> {
    let tables = load_tables(db, flavor).await?;
    let structure = match change.migration() {
        Some(migration) => Some(migrate::prepare(&mut Open(db), migration).await?),
        None => {
            find_target(db, &tables, change).await?;
            None
        }
    };
    Ok(Real { tables, structure })
}

async fn try_on_copy(
    db: &mut Conn,
    flavor: Flavor,
    change: &Checked,
    real: &Real,
) -> Result<ChangeSet> {
    if let (Some(migration), Some(structure)) = (change.migration(), &real.structure) {
        let done = migrate::measure(&mut Open(db), migration, Some(structure)).await?;
        let done = migrate::finish_preview(&mut Open(db), done, structure, structure).await;
        return Ok(ChangeSet {
            migration: Some(done),
            ..ChangeSet::default()
        });
    }
    db.query_drop("START TRANSACTION").await.sql()?;
    let measured = measure(db, flavor, change, Some(&real.tables)).await?;
    db.query_drop("COMMIT").await.sql()?;
    Ok(measured)
}

impl Mysql {
    pub fn new(
        flavor: Flavor,
        target: Target,
        password: Option<String>,
        copies: impl Into<PathBuf>,
    ) -> Self {
        Self {
            flavor,
            target,
            password,
            copies: copies.into(),
            planetscale: None,
            bridge: OnceCell::new(),
        }
    }

    /// Previews run on a PlanetScale branch instead of on this computer.
    pub fn on_planetscale(mut self, planetscale: PlanetScale) -> Self {
        self.planetscale = Some(planetscale);
        self
    }

    fn has_token(&self) -> bool {
        self.target.auth != Auth::Password && self.target.tls
    }

    async fn can_see_triggers(&self, db: &mut Conn) -> Result<()> {
        if self.target.service == Service::Planetscale {
            return Ok(()); // PlanetScale has no triggers
        }
        can_see_triggers(db).await
    }

    async fn preview_on_planetscale(
        &self,
        service: &PlanetScale,
        change: &Checked,
    ) -> Result<ChangeSet> {
        let mut real = self.connect().await?;
        let known = look(&mut real, self.flavor, change).await?;
        let _ = real.disconnect().await; // only read from
        let time = service.backup_time().await?;
        let branch = service.create().await?;
        let result = async {
            let access = service.open(&branch).await?;
            let target = Target {
                host: access.host,
                user: access.user,
                ..self.target.clone()
            };
            let copy = Mysql::new(self.flavor, target, Some(access.password), "");
            let mut db = copy.connect().await?;
            let mut measured = try_on_copy(&mut db, self.flavor, change, &known).await?;
            measured.note = format!(
                "This preview used PlanetScale's backup from {time}. If the rows changed since \
                 then, approving stops with a conflict and saves nothing."
            );
            Ok(measured)
        }
        .await;
        report_removal(result, service.delete(&branch).await, &branch)
    }

    async fn connect(&self) -> Result<Conn> {
        let host = &self.target.host;
        if !self.target.tls && !is_local(host) {
            return blocked("Turn on encryption to connect to a database on another computer.");
        }
        let mut options = OptsBuilder::default()
            .user(Some(&self.target.user))
            .pass(self.password.as_deref())
            .db_name(Some(&self.target.database))
            .prefer_socket(false)
            // Cloud logins are long tokens, which only this method can send. It
            // is safe because `Reach` insists on encryption for them.
            .enable_cleartext_plugin(self.has_token());
        let bridge = self.bridge().await?;
        options = if let Some(bridge) = bridge {
            match bridge.address() {
                Address::Socket(path) => options.socket(Some(path.to_string_lossy().into_owned())),
                Address::Port(port) => options.ip_or_hostname("127.0.0.1").tcp_port(port),
            }
        } else if host.starts_with('/') {
            options.socket(Some(host))
        } else {
            options
                .ip_or_hostname(host.as_str())
                .tcp_port(self.target.port)
                .tcp_keepalive(Some(alive::IDLE))
        };
        if self.target.tls && bridge.is_none() {
            let mut tls = SslOpts::default();
            if !self.target.ca_file.is_empty() {
                tls = tls.with_root_certs(vec![PathBuf::from(&self.target.ca_file).into()]);
            }
            options = options.ssl_opts(tls);
        }
        let mut db = tokio::time::timeout(Duration::from_secs(10), Conn::new(options))
            .await
            .map_err(|_| Error::Database("The database did not answer in 10 seconds.".into()))?
            .sql()
            .map_err(|e| match bridge {
                Some(bridge) => bridge.explain(e),
                None => e,
            })?;
        // The same settings for the preview and the real change. These two modes
        // change what quotes and backslashes mean, so the checker and the server
        // could read a statement differently.
        db.query_drop(
            "SET NAMES utf8mb4, time_zone = '+00:00', foreign_key_checks = 1, unique_checks = 1,
               sql_safe_updates = 0, innodb_lock_wait_timeout = 5, lock_wait_timeout = 5,
               sql_mode = REPLACE(REPLACE(REPLACE(@@sql_mode, 'ANSI_QUOTES', ''),
                 'NO_BACKSLASH_ESCAPES', ''), 'PIPES_AS_CONCAT', '')",
        )
        .await
        .sql()?;
        db.query_drop("SET SESSION TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .await
            .sql()?;
        Ok(db)
    }

    /// The socket to use when the certificate needs a check that MySQL's driver
    /// and copy tools cannot do themselves.
    async fn bridge(&self) -> Result<Option<&Bridge>> {
        if !bridge::needed(&self.target) {
            return Ok(None);
        }
        let start = || Bridge::open(&self.target, &self.copies, Start::AfterHello);
        self.bridge.get_or_try_init(start).await.map(Some)
    }

    /// Login details in a private file, so that other programs cannot read the
    /// password from the command line.
    async fn login_file(&self, folder: &Path) -> Result<PathBuf> {
        let quoted =
            |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
        let mut text = format!("[client]\nuser={}\n", quoted(&self.target.user));
        if let Some(password) = &self.password {
            text += &format!("password={}\n", quoted(password));
        }
        let bridge = self.bridge().await?;
        if let Some(bridge) = bridge {
            text += &match bridge.address() {
                Address::Socket(path) => {
                    format!("socket={}\n", quoted(&path.to_string_lossy()))
                }
                Address::Port(port) => format!("host=127.0.0.1\nport={port}\nprotocol=tcp\n"),
            };
            text += match self.flavor {
                Flavor::Mysql => "ssl-mode=DISABLED\nget-server-public-key\n",
                Flavor::Mariadb => "skip-ssl\n",
            };
        } else if self.target.host.starts_with('/') {
            text += &format!("socket={}\n", quoted(&self.target.host));
        } else {
            text += &format!(
                "host={}\nport={}\nprotocol=tcp\n",
                quoted(&self.target.host),
                self.target.port
            );
        }
        if self.target.tls && bridge.is_none() {
            let ca = match self.target.ca_file.as_str() {
                "" => crate::trust::system_file(&self.copies)?,
                file => file.into(),
            };
            text += &format!("ssl-ca={}\n", quoted(&ca.to_string_lossy()));
            text += match self.flavor {
                Flavor::Mysql => "ssl-mode=VERIFY_IDENTITY\n",
                Flavor::Mariadb => "ssl\nssl-verify-server-cert\n",
            };
        }
        if self.has_token() && self.flavor == Flavor::Mysql {
            text += "enable-cleartext-plugin\n";
        }
        let path = folder.join("login.cnf");
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        std::io::Write::write_all(&mut options.open(&path)?, text.as_bytes())?;
        Ok(path)
    }

    /// Makes a database named `name` on `on`, with the character set and the
    /// sorting of this one. A new table takes both over, so without them it
    /// would look different on a copy.
    async fn create_like_this(&self, on: &mut Conn, name: &str) -> Result<()> {
        let mut real = self.connect().await?;
        let how: Option<(String, String)> = real
            .query_first("SELECT @@character_set_database, @@collation_database")
            .await
            .sql()?;
        let _ = real.disconnect().await; // only read from
        let (letters, sorting) =
            how.ok_or_else(|| Error::Database("The character set could not be read.".into()))?;
        on.query_drop(format!(
            "CREATE DATABASE {} CHARACTER SET {} COLLATE {}",
            quote(name),
            quote(&letters),
            quote(&sorting)
        ))
        .await
        .sql()
    }

    /// `folder` holds the login for a moment.
    async fn dump(&self, tools: &Tools, folder: &Path, file: &Path, more: &[String]) -> Result<()> {
        let login = self.login_file(folder).await?;
        let mut dump = tokio::process::Command::from(program(&tools.dump));
        dump.arg(format!("--defaults-file={}", login.display()))
            .args(["--single-transaction", "--no-tablespaces", "--hex-blob"])
            .arg("--default-character-set=utf8mb4")
            .args(more);
        if self.flavor == Flavor::Mysql {
            dump.args(["--set-gtid-purged=OFF", "--column-statistics=0"]);
        }
        dump.arg(format!("--result-file={}", file.display()))
            .arg("--")
            .arg(&self.target.database);
        let dumped = run_tool(dump, "copy the database").await;
        std::fs::remove_file(&login)?;
        dumped
    }

    /// Restores a dump into the private server, under the same name, so that
    /// `shop.customers` means the same thing.
    async fn fill(&self, tools: &Tools, server: &LocalServer, file: &Path) -> Result<()> {
        let admin = Mysql::new(self.flavor, server.target("mysql"), server.password(), "");
        self.create_like_this(&mut admin.connect().await?, &self.target.database)
            .await?;
        let mut restore = tokio::process::Command::from(program(&tools.client));
        // Deleted with the server's own files.
        let login = admin.login_file(server.server.folder()).await?;
        restore
            .arg(format!("--defaults-file={}", login.display()))
            .args(["--binary-mode", "--default-character-set=utf8mb4"])
            .arg(format!("--database={}", self.target.database));
        run_with_input(restore, std::fs::File::open(file)?).await
    }

    async fn preview_now(&self, change: &Checked) -> Result<ChangeSet> {
        if let Some(service) = &self.planetscale {
            return self.preview_on_planetscale(service, change).await;
        }
        let mut real = self.connect().await?;
        let size = size_of(&mut real).await?;
        if !fits(size) {
            return Err(too_big("This database is", size));
        }
        // The file, the copy, and its log.
        crate::space::check(&self.copies, size as u64, 3)?;
        let mode: Option<String> = real.query_first("SELECT @@sql_mode").await.sql()?;
        self.can_see_triggers(&mut real).await?;
        let known = look(&mut real, self.flavor, change).await?;
        let links = Links::of(&mut real).await?;
        let views: Vec<String> = real
            .query(
                "SELECT table_name FROM information_schema.tables
                 WHERE table_schema = database() AND table_type <> 'BASE TABLE'",
            )
            .await
            .sql()?;
        let _ = real.disconnect().await; // only read from

        let tools = find_tools(self.flavor)?;
        let folder = crate::server::copy_folder(&self.copies)?;
        let file = folder.path().join("copy.sql");
        let mut leave_out = vec!["--skip-triggers".to_owned()];
        for view in views {
            leave_out.push(format!("--ignore-table={}.{view}", self.target.database));
        }
        self.dump(&tools, folder.path(), &file, &leave_out).await?;

        let flavor = self.flavor;
        let server = tokio::task::spawn_blocking(move || LocalServer::start(flavor, folder, links))
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        let result = async {
            self.fill(&tools, &server, &file).await?;
            std::fs::remove_file(&file)?;

            let copy = Mysql::new(
                flavor,
                server.target(&self.target.database),
                server.password(),
                "",
            );
            let mut db = copy.connect().await?;
            db.exec_drop("SET SESSION sql_mode = ?", (mode,))
                .await
                .sql()?;
            try_on_copy(&mut db, flavor, change, &known).await
        }
        .await;
        tokio::task::spawn_blocking(move || server.stop())
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        result
    }
}

async fn count_rows(db: &mut Conn) -> Result<Counts> {
    let tables: Vec<String> = db
        .query(
            "SELECT table_name FROM information_schema.tables
             WHERE table_schema = database() AND table_type = 'BASE TABLE'",
        )
        .await
        .sql()?;
    db.query_drop("SET time_zone = '+00:00'").await.sql()?;
    let mut counts = Counts::new();
    for table in tables {
        let columns: Vec<(String, String, String)> = db
            .exec(
                "SELECT column_name, CAST(column_type AS CHAR), is_nullable
                 FROM information_schema.columns
                 WHERE table_schema = database() AND table_name = ? ORDER BY ordinal_position",
                (&table,),
            )
            .await
            .sql()?;
        // The order of the rows does not matter, so their sums are added up.
        // Each value is summed up alone, because a whole row can be too long.
        let values: Vec<_> = columns
            .iter()
            .map(|(name, ..)| format!("ifnull(crc32(cast({} AS BINARY)), 'n')", quote(name)))
            .collect();
        let sql = format!(
            "SELECT count(*), CAST(ifnull(sum(crc32(concat_ws('#', {}))), 0) AS CHAR) FROM {}",
            values.join(", "),
            quote(&table)
        );
        let contents = match db.query_first::<(u64, String), _>(sql).await {
            Ok(found) => {
                let (rows, sum) = found.unwrap_or_default();
                let print = format!("{columns:?} {sum}");
                Contents { rows, print }
            }
            // Some types, such as shapes on a map, have no such sum.
            Err(_) => {
                let sql = format!("SELECT count(*) FROM {}", quote(&table));
                let rows: Option<u64> = db.query_first(sql).await.sql()?;
                Contents {
                    rows: rows.unwrap_or_default(),
                    print: String::new(),
                }
            }
        };
        counts.insert(table, contents);
    }
    Ok(counts)
}

async fn run_with_input(mut command: tokio::process::Command, input: std::fs::File) -> Result<()> {
    let output = tokio::time::timeout(
        Duration::from_secs(5 * 60),
        command
            .stdin(Stdio::from(input))
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| Error::Blocked("It took too long to restore the copy.".into()))??;
    if output.status.success() {
        return Ok(());
    }
    let message = String::from_utf8_lossy(&output.stderr);
    blocked(format!("Could not restore the copy: {}", message.trim()))
}

/// Triggers are hidden from users without the TRIGGER permission. Without it,
/// "no triggers found" would mean nothing.
async fn can_see_triggers(db: &mut Conn) -> Result<()> {
    let name: Option<String> = db.query_first("SELECT database()").await.sql()?;
    let name = name.unwrap_or_default();
    let grants: Vec<String> = db.query("SHOW GRANTS").await.sql()?;
    let escaped = name.replace('_', "\\_").replace('%', "\\%");
    let allowed = grants.iter().any(|g| {
        let Some((rights, rest)) = g.split_once(" ON ") else {
            return false;
        };
        (rights.contains("ALL PRIVILEGES") || rights.contains("TRIGGER"))
            && (rest.starts_with("*.*")
                || rest.starts_with(&format!("{}.*", quote(&name)))
                || rest.starts_with(&format!("{}.*", quote(&escaped))))
    });
    if !allowed {
        return blocked(
            "DBGuard cannot check for triggers with this user. \
             Give the user the TRIGGER permission on this database.",
        );
    }
    Ok(())
}

async fn load_tables(db: &mut Conn, flavor: Flavor) -> Result<Vec<MyTable>> {
    let rows: Vec<(String, Option<String>, Option<String>)> = db
        .query(
            "SELECT t.table_name, t.engine,
               (SELECT min(g.trigger_name) FROM information_schema.triggers g
                WHERE g.event_object_schema = t.table_schema AND g.event_object_table = t.table_name)
             FROM information_schema.tables t
             WHERE t.table_schema = database() AND t.table_type = 'BASE TABLE' ORDER BY 1",
        )
        .await
        .sql()?;
    let mut tables: Vec<MyTable> = rows
        .into_iter()
        .map(|(name, engine, trigger)| {
            let engine = engine.unwrap_or_default();
            MyTable {
                name,
                columns: Vec::new(),
                key: Vec::new(),
                links: Vec::new(),
                problem: if let Some(trigger) = trigger {
                    Some(format!(
                        "has a trigger, {trigger}, which could do hidden work"
                    ))
                } else if !engine.eq_ignore_ascii_case("InnoDB") {
                    Some(format!(
                        "uses the {engine} engine, which cannot roll back changes"
                    ))
                } else {
                    None
                },
            }
        })
        .collect();
    let place: HashMap<String, usize> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| (t.name.clone(), i))
        .collect();

    type ColumnRow = (
        String,
        String,
        String,
        String,
        String,
        Option<String>,
        String,
        Option<String>,
    );
    let rows: Vec<ColumnRow> = db
        .query(
            "SELECT table_name, column_name, data_type, column_type, is_nullable, column_default,
               extra, generation_expression
             FROM information_schema.columns WHERE table_schema = database()
             ORDER BY table_name, ordinal_position",
        )
        .await
        .sql()?;
    for (table, name, kind, full_type, nullable, default, extra, generation) in rows {
        let Some(&i) = place.get(&table) else {
            continue;
        };
        let extra = extra.to_lowercase();
        // MariaDB writes "no default" for a nullable column as the text NULL.
        let default = default.filter(|d| flavor == Flavor::Mysql || d != "NULL");
        let calls = |d: &String| d.contains('(') && !d.starts_with('\'');
        tables[i].columns.push(MyColumn {
            name,
            kind: kind.to_lowercase(),
            full_type: full_type.to_lowercase(),
            nullable: nullable == "YES",
            generated: generation.is_some_and(|g| !g.is_empty()),
            auto_increment: extra.contains("auto_increment"),
            computed_default: extra.contains("default_generated")
                || (flavor == Flavor::Mariadb && default.as_ref().is_some_and(calls)),
            has_default: default.is_some(),
            set_on_update: extra.contains("on update"),
        });
    }

    let rows: Vec<(String, String)> = db
        .query(
            "SELECT table_name, column_name FROM information_schema.key_column_usage
             WHERE table_schema = database() AND constraint_name = 'PRIMARY'
             ORDER BY table_name, ordinal_position",
        )
        .await
        .sql()?;
    for (table, column) in rows {
        if let Some(&i) = place.get(&table)
            && let Some(c) = tables[i].columns.iter().position(|c| c.name == column)
        {
            tables[i].key.push(c);
        }
    }

    type LinkRow = (String, String, String, String, String, String, i64);
    let rows: Vec<LinkRow> = db
        .query(
            "SELECT k.table_name, k.constraint_name, k.column_name, k.referenced_table_name,
               k.referenced_column_name, r.delete_rule,
               CAST(k.table_schema = database() AND k.referenced_table_schema = database() AS SIGNED)
             FROM information_schema.key_column_usage k
             JOIN information_schema.referential_constraints r
               ON r.constraint_schema = k.constraint_schema
               AND r.constraint_name = k.constraint_name AND r.table_name = k.table_name
             WHERE k.referenced_table_schema = database()
             ORDER BY k.table_schema, k.table_name, k.constraint_name, k.ordinal_position",
        )
        .await
        .sql()?;
    let mut last = None;
    for (table, constraint, column, parent, parent_column, rule, same_database) in rows {
        if same_database == 0 {
            if let Some(&i) = place.get(&parent) {
                tables[i].problem = Some("is linked from another database".into());
            }
            continue;
        }
        let Some(&i) = place.get(&table) else {
            continue;
        };
        let Some(c) = tables[i].columns.iter().position(|c| c.name == column) else {
            continue;
        };
        if last.as_ref() != Some(&(table.clone(), constraint.clone())) {
            tables[i].links.push(MyLink {
                columns: Vec::new(),
                parent,
                parent_columns: Vec::new(),
                on_delete: rule,
            });
            last = Some((table, constraint));
        }
        if let Some(link) = tables[i].links.last_mut() {
            link.columns.push(c);
            link.parent_columns.push(parent_column);
        }
    }
    Ok(tables)
}

fn usable(table: &MyTable) -> Result<()> {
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

async fn find_target(db: &mut Conn, tables: &[MyTable], change: &Checked) -> Result<usize> {
    let row: Option<(String, i64)> = db
        .query_first("SELECT database(), @@lower_case_table_names")
        .await
        .sql()?;
    let (database, fold) = row.unwrap_or_default();
    let same = |a: &str, b: &str| a == b || (fold != 0 && a.eq_ignore_ascii_case(b));
    let name = match change.table_path() {
        [name] => name,
        [schema, name] if same(schema, &database) => name,
        _ => return blocked(format!("Only tables in {database} can be changed.")),
    };
    let Some(i) = tables.iter().position(|t| same(&t.name, name)) else {
        return blocked(format!(
            "There is no normal table called {name}. Views cannot be changed."
        ));
    };
    usable(&tables[i])?;
    if change.kind() == Kind::Update {
        let table = &tables[i];
        let key = table.key.iter().map(|&c| &table.columns[c].name);
        let referenced = tables
            .iter()
            .flat_map(|t| &t.links)
            .filter(|l| l.parent == table.name)
            .flat_map(|l| &l.parent_columns);
        for column in key.chain(referenced) {
            if change
                .assigned()
                .iter()
                .any(|a| a.eq_ignore_ascii_case(column))
            {
                return blocked(format!(
                    "Changing {column} is not supported, because it identifies the row."
                ));
            }
        }
    }
    Ok(i)
}

fn read_list(table: &MyTable) -> String {
    table
        .columns
        .iter()
        .map(MyColumn::read)
        .collect::<Vec<_>>()
        .join(", ")
}

fn read_table_rows(table: &MyTable, rows: Vec<mysql_async::Row>) -> Result<Vec<Row>> {
    rows.into_iter()
        .map(|row| {
            row.unwrap()
                .into_iter()
                .zip(&table.columns)
                .map(|(raw, column)| column.value(raw))
                .collect()
        })
        .collect()
}

fn by_key(table: &MyTable, rows: Vec<Row>) -> Found {
    rows.into_iter()
        .map(|row| (table.key.iter().map(|&i| row[i].clone()).collect(), row))
        .collect()
}

/// `(id = ? AND ...) OR (...)` with the values that fill it.
fn matching(
    table: &MyTable,
    flavor: Flavor,
    columns: &[usize],
    values: &[Row],
) -> (String, Params) {
    let one: Vec<_> = columns
        .iter()
        .map(|&c| {
            let column = &table.columns[c];
            format!("{} = {}", quote(&column.name), column.write(flavor))
        })
        .collect();
    let one = format!("({})", one.join(" AND "));
    let params = values
        .iter()
        .flat_map(|row| columns.iter().zip(row))
        .map(|(&c, value)| param(&table.columns[c], value))
        .collect();
    (
        vec![one; values.len()].join(" OR "),
        Params::Positional(params),
    )
}

/// Reads and locks the rows whose `columns` equal one of `values`.
async fn rows_where(
    db: &mut Conn,
    flavor: Flavor,
    table: &MyTable,
    columns: &[usize],
    values: &[Row],
) -> Result<Vec<Row>> {
    let mut found = Vec::new();
    for batch in values.chunks(BATCH) {
        let (filter, params) = matching(table, flavor, columns, batch);
        let sql = format!(
            "SELECT {} FROM {} WHERE {filter} FOR UPDATE",
            read_list(table),
            quote(&table.name)
        );
        found.extend(read_table_rows(table, db.exec(sql, params).await.sql()?)?);
    }
    Ok(found)
}

fn too_many(count: usize, table: &MyTable) -> Result<()> {
    if count as i64 > MAX_CHANGED_ROWS {
        return blocked(format!(
            "This changes more than {MAX_CHANGED_ROWS} rows in {}, so split it up.",
            table.name
        ));
    }
    Ok(())
}

/// How many rows, and all their contents mixed into one number.
type Fingerprint = (u64, u64);

async fn fingerprint(
    db: &mut Conn,
    flavor: Flavor,
    table: &MyTable,
    keys: Option<&[Row]>,
) -> Result<Fingerprint> {
    let parts: Vec<_> = table
        .columns
        .iter()
        .map(|c| format!("QUOTE({})", c.read()))
        .collect();
    let select = format!(
        "SELECT count(*), CAST(bit_xor(CAST(conv(left(sha2(concat_ws(',', {}), 256), 16), 16, 10)
           AS UNSIGNED)) AS UNSIGNED) FROM {}",
        parts.join(", "),
        quote(&table.name)
    );
    let Some(keys) = keys else {
        return Ok(db.query_first(select).await.sql()?.unwrap_or_default());
    };
    let mut total = (0, 0);
    for batch in keys.chunks(BATCH) {
        let (filter, params) = matching(table, flavor, &table.key, batch);
        let part: Option<Fingerprint> = db
            .exec_first(format!("{select} WHERE {filter}"), params)
            .await
            .sql()?;
        let (count, mixed) = part.unwrap_or_default();
        total = (total.0 + count, total.1 ^ mixed);
    }
    Ok(total)
}

/// Fingerprints of every table, without the rows that are being measured.
async fn everything_else(
    db: &mut Conn,
    flavor: Flavor,
    tables: &[MyTable],
    measured: &BTreeMap<usize, Vec<Row>>,
) -> Result<Vec<Fingerprint>> {
    let mut all = Vec::new();
    for (i, table) in tables.iter().enumerate() {
        let whole = fingerprint(db, flavor, table, None).await?;
        let part = match measured.get(&i) {
            Some(keys) => fingerprint(db, flavor, table, Some(keys)).await?,
            None => (0, 0),
        };
        all.push((whole.0.wrapping_sub(part.0), whole.1 ^ part.1));
    }
    Ok(all)
}

/// Runs the statement inside the caller's transaction and returns every row it
/// changed. On the copy it also proves that nothing else changed. The copy has
/// no triggers, so `real` tells which tables have them in the real database.
async fn measure(
    db: &mut Conn,
    flavor: Flavor,
    change: &Checked,
    real: Option<&[MyTable]>,
) -> Result<ChangeSet> {
    let mut tables = load_tables(db, flavor).await?;
    let on_copy = real.is_some();
    for known in real.unwrap_or_default() {
        if let Some(table) = tables.iter_mut().find(|t| t.name == known.name) {
            table.problem.clone_from(&known.problem);
        }
    }
    let target = find_target(db, &tables, change).await?;
    let table = &tables[target];
    let is_insert = change.kind() == Kind::Insert;
    let before = if is_insert {
        BTreeMap::new()
    } else {
        rows_before(db, flavor, &tables, target, change).await?
    };
    let mut keys: BTreeMap<usize, Vec<Row>> = before
        .iter()
        .map(|(&i, rows)| (i, rows.keys().cloned().collect()))
        .collect();
    let others = if on_copy {
        everything_else(db, flavor, &tables, &keys).await?
    } else {
        Vec::new()
    };

    let mut result = ChangeSet::default();
    let mut found: BTreeMap<usize, Vec<RowChange>> = BTreeMap::new();
    if is_insert {
        let plan = plan_insert(db, table, change).await?;
        db.exec_drop(change.sql(), ()).await.sql()?;
        let affected = db.affected_rows();
        let new = inserted_keys(db, table, plan).await?;
        let rows = rows_where(db, flavor, table, &table.key, &new).await?;
        too_many(rows.len(), table)?;
        if rows.len() as u64 != affected || rows.len() != new.len() {
            return blocked("DBGuard could not find every row this adds, so it was cancelled.");
        }
        keys.insert(target, by_key(table, rows.clone()).into_keys().collect());
        found.insert(
            target,
            rows.into_iter()
                .map(|row| RowChange {
                    before: None,
                    after: Some(row),
                })
                .collect(),
        );
    } else {
        db.exec_drop(change.sql(), ()).await.sql()?;
        let affected = db.affected_rows() as usize;
        for (i, rows) in before {
            let table = &tables[i];
            let reached = rows.len();
            let mut after = by_key(
                table,
                rows_where(db, flavor, table, &table.key, &keys[&i]).await?,
            );
            let mut changes: Vec<_> = rows
                .into_iter()
                .map(|(key, row)| RowChange {
                    before: Some(row),
                    after: after.remove(&key),
                })
                .collect();
            changes.retain(|r| r.before != r.after);
            // MySQL 26.10 can stop halfway when links lead over several tables.
            let left = (reached - changes.len()) as u64;
            if change.kind() == Kind::Delete && i != target && left > 0 {
                result.impacts.push(format!(
                    "{} in {} should change too, but the database will leave {}. {} link may \
                     point to nothing.",
                    plural(left, "row"),
                    table.name,
                    if left == 1 {
                        "it as it is"
                    } else {
                        "them as they are"
                    },
                    if left == 1 { "Its" } else { "Their" },
                ));
            }
            // This count leaves out rows changed by a link to the same table.
            let direct = changes.len();
            if i == target
                && (affected > direct || (change.kind() == Kind::Update && affected != direct))
            {
                return blocked(
                    "This changed rows that DBGuard did not expect, so it was cancelled.",
                );
            }
            found.insert(i, changes);
        }
    }
    if on_copy && everything_else(db, flavor, &tables, &keys).await? != others {
        return blocked("This changed more than DBGuard could measure, so it was cancelled.");
    }

    let order: Vec<usize> = std::iter::once(target)
        .chain(found.keys().copied().filter(|&i| i != target))
        .collect();
    for i in order {
        let table = &tables[i];
        let rows = found.remove(&i).unwrap_or_default();
        if rows.is_empty() {
            continue;
        }
        let set_later = |c: &MyColumn| {
            change
                .clock_columns()
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&c.name))
                || (is_insert && (c.computed_default || c.auto_increment))
                || (!is_insert && c.set_on_update)
        };
        result.tables.push(TableChange {
            exact: None,
            table: table.name.clone(),
            linked: i != target,
            columns: table.columns.iter().map(|c| c.name.clone()).collect(),
            key: table.key.clone(),
            set_on_apply: if i == target {
                (0..table.columns.len())
                    .filter(|&c| set_later(&table.columns[c]))
                    .collect()
            } else {
                Vec::new()
            },
            rows,
        });
    }
    Ok(result)
}

/// Where each new row's key comes from, worked out before the INSERT runs.
struct InsertPlan {
    /// One entry per row. `None` is a value from AUTO_INCREMENT.
    keys: Vec<Vec<Option<Value>>>,
}

async fn plan_insert(db: &mut Conn, table: &MyTable, change: &Checked) -> Result<InsertPlan> {
    let Some(rows) = change.insert_rows() else {
        return blocked("INSERT ... SELECT is not supported here. List the rows with VALUES.");
    };
    too_many(rows.len(), table)?;
    let columns: Vec<String> = if change.insert_columns().is_empty() {
        table.columns.iter().map(|c| c.name.clone()).collect()
    } else {
        change.insert_columns().to_vec()
    };
    let mut keys = Vec::new();
    for row in rows {
        let mut key = Vec::new();
        for &c in &table.key {
            let column = &table.columns[c];
            let given = columns
                .iter()
                .position(|n| n.eq_ignore_ascii_case(&column.name))
                .and_then(|i| row.get(i));
            if change
                .clock_columns()
                .iter()
                .any(|n| n.eq_ignore_ascii_case(&column.name))
            {
                return blocked("A primary key cannot come from the clock.");
            }
            key.push(match given {
                None if column.auto_increment => None,
                None if column.has_default && !column.computed_default => {
                    return blocked(format!("Give a value for {}.", column.name));
                }
                None => {
                    return blocked(format!(
                        "Give a value for {}, so that DBGuard can find the new row.",
                        column.name
                    ));
                }
                Some(expression) => {
                    let text = if column.is_binary() {
                        format!("SELECT HEX({expression})")
                    } else {
                        format!("SELECT CAST({expression} AS CHAR)")
                    };
                    let raw: Option<Raw> = db.exec_first(text, ()).await.sql()?;
                    let value = column.value(raw.unwrap_or(Raw::NULL))?;
                    let makes_new = value == Value::Null || value == Value::Text("0".into());
                    if column.auto_increment && makes_new {
                        return blocked(format!(
                            "Leave out {}, and the database will number the row.",
                            column.name
                        ));
                    }
                    Some(value)
                }
            });
        }
        keys.push(key);
    }
    Ok(InsertPlan { keys })
}

/// With VALUES, the numbers from AUTO_INCREMENT follow each other in order.
async fn inserted_keys(db: &mut Conn, table: &MyTable, plan: InsertPlan) -> Result<Vec<Row>> {
    let first = db.last_insert_id().unwrap_or_default();
    let step: Option<u64> = db
        .query_first("SELECT @@auto_increment_increment")
        .await
        .sql()?;
    let step = step.unwrap_or(1);
    let numbered = table.key.iter().any(|&c| table.columns[c].auto_increment);
    Ok(plan
        .keys
        .into_iter()
        .enumerate()
        .map(|(n, key)| {
            let number =
                Value::Text((first + if numbered { n as u64 * step } else { 0 }).to_string());
            key.into_iter()
                .map(|v| v.unwrap_or_else(|| number.clone()))
                .collect()
        })
        .collect())
}

/// Locks and reads the rows the statement matches, then every row that a
/// foreign key could delete or change because of them.
async fn rows_before(
    db: &mut Conn,
    flavor: Flavor,
    tables: &[MyTable],
    target: usize,
    change: &Checked,
) -> Result<BTreeMap<usize, Found>> {
    let table = &tables[target];
    let sql = format!(
        "SELECT {} FROM {}{} LIMIT {} FOR UPDATE",
        read_list(table),
        change.source(),
        change
            .filter()
            .map(|f| format!(" WHERE {f}"))
            .unwrap_or_default(),
        MAX_CHANGED_ROWS + 1
    );
    let rows = read_table_rows(table, db.exec(sql, ()).await.sql()?)?;
    too_many(rows.len(), table)?;
    let mut all: BTreeMap<usize, Found> = BTreeMap::new();
    all.insert(target, by_key(table, rows.clone()));
    if change.kind() != Kind::Delete {
        return Ok(all);
    }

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
                .filter(|l| l.parent == tables[parent].name);
            for link in links.filter(|l| matches!(l.on_delete.as_str(), "CASCADE" | "SET NULL")) {
                let values = parent_values(&tables[parent], link, &rows);
                let linked = rows_where(db, flavor, child, &link.columns, &values).await?;
                if linked.is_empty() {
                    continue;
                }
                usable(child)?;
                let linked = by_key(child, linked);
                if link.on_delete == "CASCADE" {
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

/// The values that rows of a child table would use to point at `rows`.
fn parent_values(parent: &MyTable, link: &MyLink, rows: &[Row]) -> Vec<Row> {
    let places: Vec<usize> = link
        .parent_columns
        .iter()
        .filter_map(|name| parent.columns.iter().position(|c| c.name == *name))
        .collect();
    rows.iter()
        .map(|r| places.iter().map(|&c| r[c].clone()).collect::<Row>())
        .filter(|r| !r.contains(&Value::Null))
        .collect()
}

async fn undo_now(db: &mut Conn, flavor: Flavor, applied: &ChangeSet) -> Result<()> {
    let refuse = |why: String| Err(Error::Conflict(format!("Undo was refused. {why}")));
    let tables = load_tables(db, flavor).await?;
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
        let real = by_key(
            table,
            rows_where(db, flavor, table, &table.key, &keys).await?,
        );
        if real.len() != net.values().filter(|r| r.last.is_some()).count()
            || net
                .iter()
                .any(|(key, row)| real.get(key) != row.last.as_ref())
        {
            return refuse(format!("Newer edits were made in {}.", change.table));
        }
        work.push((table, net, keys));
    }

    for (table, net, _) in &work {
        let present: Vec<Row> = net
            .iter()
            .filter(|(_, r)| r.last.is_some())
            .map(|(k, _)| k.clone())
            .collect();
        for batch in present.chunks(BATCH) {
            let (filter, params) = matching(table, flavor, &table.key, batch);
            let sql = format!("DELETE FROM {} WHERE {filter}", quote(&table.name));
            db.exec_drop(sql, params).await.sql()?;
        }
        let writable: Vec<usize> = (0..table.columns.len())
            .filter(|&c| !table.columns[c].generated)
            .collect();
        let names: Vec<_> = writable
            .iter()
            .map(|&c| quote(&table.columns[c].name))
            .collect();
        let values: Vec<_> = writable
            .iter()
            .map(|&c| table.columns[c].write(flavor))
            .collect();
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({})",
            quote(&table.name),
            names.join(", "),
            values.join(", ")
        );
        for initial in net.values().filter_map(|r| r.initial.as_ref()) {
            let params: Vec<Raw> = writable
                .iter()
                .map(|&c| param(&table.columns[c], &initial[c]))
                .collect();
            if let Err(e) = db.exec_drop(&sql, params).await.sql() {
                return refuse(format!("A row in {} no longer fits: {e}.", table.name));
            }
        }
    }

    for (table, net, keys) in &work {
        let real = by_key(
            table,
            rows_where(db, flavor, table, &table.key, keys).await?,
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
        // Foreign keys were off, so check by hand that every link is whole.
        let restored: Vec<Row> = net.values().filter_map(|r| r.initial.clone()).collect();
        for link in &table.links {
            let Some(parent) = tables.iter().find(|t| t.name == link.parent) else {
                continue;
            };
            let wanted: BTreeSet<Row> = restored
                .iter()
                .map(|r| link.columns.iter().map(|&c| r[c].clone()).collect::<Row>())
                .filter(|r| !r.contains(&Value::Null))
                .collect();
            let places: Vec<usize> = link
                .parent_columns
                .iter()
                .filter_map(|name| parent.columns.iter().position(|c| c.name == *name))
                .collect();
            for value in wanted {
                if rows_where(db, flavor, parent, &places, &[value])
                    .await?
                    .is_empty()
                {
                    return refuse(format!("A row in {} is missing.", parent.name));
                }
            }
        }
        let removed: Vec<Row> = net
            .values()
            .filter(|r| r.initial.is_none())
            .filter_map(|r| r.last.clone())
            .collect();
        for child in &tables {
            for link in child.links.iter().filter(|l| l.parent == table.name) {
                let values = parent_values(table, link, &removed);
                if !rows_where(db, flavor, child, &link.columns, &values)
                    .await?
                    .is_empty()
                {
                    return refuse("Newer rows depend on this data.".into());
                }
            }
        }
    }
    Ok(())
}

/// Commits, and tells a refused commit apart from a lost connection.
async fn commit(db: &mut Conn) -> Result<()> {
    match db.query_drop("COMMIT").await {
        Ok(()) => Ok(()),
        Err(e @ mysql_async::Error::Server(_)) => Err(db_error(e)),
        Err(e) => Err(Error::Unknown(format!(
            "The connection was lost while saving: {e}. Check the real rows."
        ))),
    }
}

async fn finish(db: &mut Conn, work: Result<()>) -> Result<()> {
    if let Err(e) = work {
        // If this fails the connection is gone, which also rolls back.
        let _ = db.query_drop("ROLLBACK").await;
        return Err(e);
    }
    commit(db).await
}

#[async_trait]
impl Connector for Mysql {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            undo: true,
            linked_impact: true,
            copy_method: "a dump and a private local server",
        }
    }

    fn check(&self, statement: &str) -> Result<Checked> {
        check(statement, Dialect::Mysql)
    }

    async fn test(&self) -> Result<String> {
        if let Some(service) = &self.planetscale {
            service.backup_time().await?; // also checks the service token
        }
        let mut db = self.connect().await?;
        let sql = "SELECT version(), @@version_comment";
        let found: Option<(String, String)> = db.query_first(sql).await.sql()?;
        let (version, comment) = found.unwrap_or_default();
        look_alike(&format!("{version} {comment}"), self.target.service)?;
        if version.to_lowercase().contains("mariadb") != (self.flavor == Flavor::Mariadb) {
            return blocked(format!(
                "This server is not {:?}. It says: {version}.",
                self.flavor
            ));
        }
        Ok(format!("{:?} {version}", self.flavor))
    }

    async fn problems(&self) -> Result<Vec<Problem>> {
        if self.planetscale.is_some() {
            return Ok(Vec::new()); // the copy is made by PlanetScale
        }
        let mut db = self.connect().await?;
        let size = size_of(&mut db).await?;
        let seen = self.can_see_triggers(&mut db).await;
        let _ = db.disconnect().await; // only read from
        let mut problems = Vec::new();
        if !fits(size) {
            problems.push(too_big("This database is", size).into());
        } else if let Err(e) = crate::space::check(&self.copies, size as u64, 3) {
            problems.push(e.into());
        }
        problems.extend(seen.err().map(Problem::from));
        problems.extend(find_tools(self.flavor).err().map(Problem::from));
        Ok(problems)
    }

    async fn pending(&self, bundle: Bundle) -> Result<Bundle> {
        migrate::pending(&mut Open(&mut self.connect().await?), bundle).await
    }

    async fn back_up(&self, file: &Path) -> Result<BackedUp> {
        if self.planetscale.is_some() {
            return blocked(
                "PlanetScale makes backups by itself. Look at them in its dashboard, under Backups.",
            );
        }
        let mut real = self.connect().await?;
        let size = size_of(&mut real).await?;
        if !fits(size) {
            return Err(too_big("This database is", size));
        }
        crate::space::check(&self.copies, size as u64, 4)?;
        let before = count_rows(&mut real).await?;
        let mut missing = Vec::new();
        if self.can_see_triggers(&mut real).await.is_err() {
            missing.push("triggers");
        }
        let tools = find_tools(self.flavor)?;
        let folder = crate::server::copy_folder(&self.copies)?;
        let all = ["--routines".to_owned(), "--events".to_owned()];
        if self.dump(&tools, folder.path(), file, &all).await.is_err() {
            // Those two need rights that many users do not have.
            self.dump(&tools, folder.path(), file, &[]).await?;
            missing.push("stored procedures and events");
        }
        let after = count_rows(&mut real).await?;
        let links = Links::of(&mut real).await?;
        let _ = real.disconnect().await; // only read from

        let flavor = self.flavor;
        let server = tokio::task::spawn_blocking(move || LocalServer::start(flavor, folder, links))
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        let result = async {
            self.fill(&tools, &server, file).await?;
            let copy = Mysql::new(
                flavor,
                server.target(&self.target.database),
                server.password(),
                "",
            );
            verify(
                &before,
                &after,
                &count_rows(&mut copy.connect().await?).await?,
            )
        }
        .await;
        tokio::task::spawn_blocking(move || server.stop())
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        let mut made = result?;
        if !missing.is_empty() {
            made.note = format!(
                "This user is not allowed to read all {}, so they may be missing.",
                missing.join(", ")
            );
        }
        Ok(made)
    }

    async fn restore(&self, _: &BackedUp, file: &Path, name: &str) -> Result<String> {
        let tools = find_tools(self.flavor)?;
        // MySQL refuses names with more than 64 letters.
        let start: String = self.target.database.chars().take(30).collect();
        let name = format!("{start}_{name}");
        let mut real = self.connect().await?;
        self.create_like_this(&mut real, &name).await?;
        let result = async {
            let folder = crate::server::copy_folder(&self.copies)?;
            let login = self.login_file(folder.path()).await?;
            let mut restore = tokio::process::Command::from(program(&tools.client));
            restore
                .arg(format!("--defaults-file={}", login.display()))
                .args(["--binary-mode", "--default-character-set=utf8mb4"])
                .arg(format!("--database={name}"));
            run_with_input(restore, std::fs::File::open(file)?).await
        }
        .await;
        if let Err(e) = result {
            real.query_drop(format!("DROP DATABASE {}", quote(&name)))
                .await
                .sql()?;
            return Err(e);
        }
        let _ = real.disconnect().await; // everything is saved
        Ok(name)
    }

    async fn read_schema(&self) -> Result<Vec<Table>> {
        let tables = load_tables(&mut self.connect().await?, self.flavor).await?;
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
                        references_table: l.parent.clone(),
                    })
                    .collect(),
                columns: t
                    .columns
                    .iter()
                    .enumerate()
                    .map(|(i, c)| Column {
                        name: c.name.clone(),
                        data_type: c.full_type.clone(),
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
        let mut db = self.connect().await?;
        db.query_drop("START TRANSACTION READ ONLY").await.sql()?;
        // Prepared statements refuse text that holds more than one statement.
        let mut found = db.exec_iter(query.sql(), ()).await.sql()?;
        let columns = found
            .columns_ref()
            .iter()
            .map(|c| c.name_str().into_owned())
            .collect();
        let mut rows = Vec::new();
        let mut truncated = false;
        while let Some(row) = found.next().await.sql()? {
            if rows.len() == limit {
                truncated = true;
                break;
            }
            rows.push(row.unwrap().into_iter().map(plain_value).collect());
        }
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
        let mut real = self.connect().await?;
        self.can_see_triggers(&mut real).await?;
        if let (Some(migration), Some(approved)) =
            (change.checked().migration(), &change.preview().migration)
        {
            let save = |done: &Migrated| {
                save_undo(&ChangeSet {
                    migration: Some(done.clone()),
                    ..ChangeSet::default()
                })
            };
            let mut db = Open(&mut real);
            return migrate::apply_step_by_step(&mut db, migration, approved, save).await;
        }
        real.query_drop("START TRANSACTION").await.sql()?;
        let work = measure(&mut real, self.flavor, change.checked(), None).await;
        let work = work.and_then(|applied| {
            if applied.same_effect(change.preview()) {
                return save_undo(&applied);
            }
            Err(Error::Conflict(
                "The data changed after the preview, so nothing was saved. \
                 Ask the agent to send the change again."
                    .into(),
            ))
        });
        finish(&mut real, work).await
    }

    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        let mut real = self.connect().await?;
        self.can_see_triggers(&mut real).await?;
        if let Some(done) = &applied.migration {
            return migrate::undo(&mut Open(&mut real), done).await;
        }
        // MySQL checks links row by row, which would refuse rows that point to
        // each other. They are checked by hand before saving instead.
        real.query_drop(
            "SET foreign_key_checks = 0, sql_mode = concat(@@sql_mode, ',NO_AUTO_VALUE_ON_ZERO')",
        )
        .await
        .sql()?;
        real.query_drop("START TRANSACTION").await.sql()?;
        let work = undo_now(&mut real, self.flavor, applied).await;
        finish(&mut real, work).await
    }

    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        let mut db = self.connect().await?;
        if let Some(done) = &applied.migration {
            return migrate::real_state(&mut Open(&mut db), done).await;
        }
        let tables = load_tables(&mut db, self.flavor).await?;
        let (mut before, mut after) = (true, true);
        for change in &applied.tables {
            let Some(table) = tables.iter().find(|t| t.name == change.table) else {
                return Ok(RealState::Neither);
            };
            let net = change.net();
            let keys: Vec<Row> = net.keys().cloned().collect();
            let real = by_key(
                table,
                rows_where(&mut db, self.flavor, table, &table.key, &keys).await?,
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
        if let Some(service) = &self.planetscale {
            return service.remove_leftovers().await;
        }
        let copies = self.copies.clone();
        tokio::task::spawn_blocking(move || remove_copies(&copies))
            .await
            .map_err(|e| Error::Database(e.to_string()))?
    }
}

fn plain_value(raw: Raw) -> Value {
    match raw {
        Raw::NULL => Value::Null,
        Raw::Bytes(bytes) => match String::from_utf8(bytes) {
            Ok(text) => Value::Text(text),
            Err(e) => Value::Blob(e.into_bytes()),
        },
        Raw::Int(n) => n.into(),
        Raw::UInt(n) => Value::Int(n.to_string()),
        Raw::Float(n) => Value::Real(n.to_string()),
        Raw::Double(n) => n.into(),
        other => Value::Text(other.as_sql(true).trim_matches('\'').to_owned()),
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    /// How every preview works on Windows.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_on_a_port_needs_its_password() {
        for flavor in [Flavor::Mysql, Flavor::Mariadb] {
            let start = move || {
                LocalServer::start_with(flavor, TempDir::new()?, Some(Port::new()?), Links::Server)
            };
            let server = tokio::task::spawn_blocking(start).await.unwrap().unwrap();
            let open = |password| Mysql::new(flavor, server.target("mysql"), password, "");
            assert_eq!(server.target("mysql").host, "127.0.0.1");
            assert!(open(None).connect().await.is_err());
            assert!(open(Some("wrong".into())).connect().await.is_err());
            open(server.password()).connect().await.unwrap();
            server.stop().unwrap();
        }
    }
}
