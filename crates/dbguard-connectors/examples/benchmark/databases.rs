//! The databases that are measured. Each one is new, holds only made-up rows,
//! and is deleted at the end.

use std::{
    error::Error,
    path::PathBuf,
    process::{Child, Command, Stdio},
    time::Duration,
};

use bson::{Document, doc};
use dbguard_connectors::{mysql, postgres};
use dbguard_core::model::{DatabaseKind, Target, UserLink};
use futures_util::TryStreamExt;
use mysql_async::prelude::Queryable;
use tempfile::TempDir;
use tokio::net::TcpStream;
use tokio_postgres::SimpleQueryMessage;
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

pub type Res<T> = Result<T, Box<dyn Error>>;
type SqlServer = tiberius::Client<Compat<TcpStream>>;

enum Client {
    Sqlite(rusqlite::Connection),
    Postgres(tokio_postgres::Client),
    Mysql(mysql_async::Conn),
    SqlServer(Box<SqlServer>),
    Mongo(mongodb::Database),
}

/// Fields are dropped in this order: first the server, then its folder.
pub struct Database {
    client: Client,
    pub kind: DatabaseKind,
    pub target: Target,
    pub password: Option<String>,
    pub version: String,
    _server: Server,
    _folder: TempDir,
}

enum Server {
    None,
    Postgres(#[allow(dead_code)] postgres::LocalServer),
    Mysql(#[allow(dead_code)] mysql::LocalServer),
    Mongo(Child),
}

impl Drop for Server {
    fn drop(&mut self) {
        if let Server::Mongo(process) = self {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// What the page calls each kind, and what is given on the command line.
pub fn name_of(kind: DatabaseKind) -> &'static str {
    match kind {
        DatabaseKind::Sqlite => "sqlite",
        DatabaseKind::Postgres => "postgres",
        DatabaseKind::Mysql => "mysql",
        DatabaseKind::Mariadb => "mariadb",
        DatabaseKind::Mongodb => "mongodb",
        DatabaseKind::Sqlserver => "sqlserver",
    }
}

fn sql_server_address() -> Res<(String, u16, String)> {
    let password = std::env::var("BENCH_SQLSERVER_PASSWORD")
        .map_err(|_| "Set BENCH_SQLSERVER_PASSWORD, and see scripts/benchmark.sh")?;
    let host = std::env::var("BENCH_SQLSERVER_HOST").unwrap_or("127.0.0.1".into());
    let port = std::env::var("BENCH_SQLSERVER_PORT").map_or(Ok(14333), |p| p.parse())?;
    Ok((host, port, password))
}

async fn sql_server(database: &str) -> Res<SqlServer> {
    let (host, port, password) = sql_server_address()?;
    let mut config = tiberius::Config::new();
    config.host(&host);
    config.port(port);
    config.database(database);
    config.encryption(tiberius::EncryptionLevel::NotSupported);
    config.authentication(tiberius::AuthMethod::sql_server("sa", password));
    let stream = TcpStream::connect((host.as_str(), port)).await?;
    stream.set_nodelay(true)?;
    Ok(tiberius::Client::connect(config, stream.compat_write()).await?)
}

impl Database {
    pub async fn new(kind: DatabaseKind) -> Res<Self> {
        let folder = TempDir::with_prefix("dbguard-bench-")?;
        let no_password = |client, target, version, server| Self {
            client,
            kind,
            target,
            password: None,
            version,
            _server: server,
            _folder: TempDir::new().expect("a temporary folder"),
        };
        Ok(match kind {
            DatabaseKind::Sqlite => {
                let path = folder.path().join("shop.db");
                let db = rusqlite::Connection::open(&path)?;
                // As most apps use it.
                db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON")?;
                let target = Target {
                    path: path.to_string_lossy().into_owned(),
                    ..Target::default()
                };
                Self {
                    client: Client::Sqlite(db),
                    kind,
                    target,
                    password: None,
                    version: rusqlite::version().to_owned(),
                    _server: Server::None,
                    _folder: folder,
                }
            }
            DatabaseKind::Postgres => {
                let server =
                    tokio::task::block_in_place(|| postgres::LocalServer::start_in(folder))?;
                let target = server.target("postgres");
                let address = format!("host={} user=postgres", target.host);
                let (db, work) = tokio_postgres::connect(&address, tokio_postgres::NoTls).await?;
                tokio::spawn(work);
                let row = db.query_one("SHOW server_version", &[]).await?;
                let version: String = row.get(0);
                let version = version.split(' ').next().unwrap_or_default().to_owned();
                let server = Server::Postgres(server);
                no_password(Client::Postgres(db), target, version, server)
            }
            DatabaseKind::Mysql | DatabaseKind::Mariadb => {
                let flavor = match kind {
                    DatabaseKind::Mysql => mysql::Flavor::Mysql,
                    _ => mysql::Flavor::Mariadb,
                };
                let server =
                    tokio::task::block_in_place(|| mysql::LocalServer::start_in(flavor, folder))?;
                let target = server.target("shop");
                let options = mysql_async::OptsBuilder::default()
                    .user(Some("root"))
                    .socket(Some(&target.host));
                let mut db = mysql_async::Conn::new(options).await?;
                db.query_drop("CREATE DATABASE shop CHARACTER SET utf8mb4; USE shop")
                    .await?;
                let version: Option<String> = db.query_first("SELECT version()").await?;
                let version = version.unwrap_or_default();
                let version = version.split('-').next().unwrap_or_default().to_owned();
                let server = Server::Mysql(server);
                no_password(Client::Mysql(db), target, version, server)
            }
            DatabaseKind::Mongodb => {
                let (server, db, port) = start_mongo(&folder).await?;
                let version = db.run_command(doc! { "buildInfo": 1 }).await?;
                let link = |table: &str, column: &str, parent: &str| UserLink {
                    table: table.into(),
                    column: column.into(),
                    parent: parent.into(),
                    parent_column: "_id".into(),
                };
                let target = Target {
                    host: "127.0.0.1".into(),
                    port,
                    database: "shop".into(),
                    links: vec![
                        link("orders", "customer_id", "customers"),
                        link("reviews", "customer_id", "customers"),
                        link("items", "order_id", "orders"),
                    ],
                    ..Target::default()
                };
                Self {
                    client: Client::Mongo(db),
                    kind,
                    target,
                    password: None,
                    version: version.get_str("version")?.to_owned(),
                    _server: server,
                    _folder: folder,
                }
            }
            DatabaseKind::Sqlserver => {
                let (host, port, password) = sql_server_address()?;
                let mut admin = sql_server("master").await?;
                for sql in [
                    "DROP DATABASE IF EXISTS dbguard_bench",
                    "CREATE DATABASE dbguard_bench",
                    "ALTER DATABASE dbguard_bench SET RECOVERY SIMPLE",
                ] {
                    admin.simple_query(sql).await?.into_results().await?;
                }
                let version = "SELECT CAST(SERVERPROPERTY('ProductVersion') AS nvarchar(50))";
                let row = admin.simple_query(version).await?.into_row().await?;
                let version = row.and_then(|r| r.get::<&str, _>(0).map(str::to_owned));
                Self {
                    client: Client::SqlServer(Box::new(sql_server("dbguard_bench").await?)),
                    kind,
                    target: Target {
                        host,
                        port,
                        database: "dbguard_bench".into(),
                        user: "sa".into(),
                        ..Target::default()
                    },
                    password: Some(password),
                    version: version.unwrap_or_default(),
                    _server: Server::None,
                    _folder: folder,
                }
            }
        })
    }

    pub fn is_mongo(&self) -> bool {
        self.kind == DatabaseKind::Mongodb
    }

    /// Runs statements as any other program would, outside DBGuard.
    pub async fn run(&mut self, sql: &str) -> Res<()> {
        match &mut self.client {
            Client::Sqlite(db) => db.execute_batch(sql)?,
            Client::Postgres(db) => db.batch_execute(sql).await?,
            Client::Mysql(db) => db.query_drop(sql).await?,
            Client::SqlServer(db) => {
                db.simple_query(sql).await?.into_results().await?;
            }
            Client::Mongo(_) => return Err("MongoDB does not use SQL".into()),
        }
        Ok(())
    }

    pub fn mongo(&self) -> &mongodb::Database {
        match &self.client {
            Client::Mongo(db) => db,
            _ => panic!("not MongoDB"),
        }
    }

    /// Every row of a table as text, in the order of its key.
    pub async fn dump(&mut self, table: &str) -> Res<Vec<String>> {
        Ok(match &mut self.client {
            Client::Sqlite(db) => {
                let mut query = db.prepare(&format!("SELECT * FROM {table} ORDER BY id"))?;
                let count = query.column_count();
                let rows = query.query_map([], |row| {
                    (0..count)
                        .map(|i| row.get_ref(i).map(|v| format!("{v:?}")))
                        .collect::<Result<Vec<_>, _>>()
                })?;
                rows.map(|r| r.map(|r| r.join("|")))
                    .collect::<Result<_, _>>()?
            }
            Client::Postgres(db) => {
                let sql = format!("SELECT t::text FROM {table} t ORDER BY id");
                let rows = db.simple_query(&sql).await?.into_iter();
                rows.filter_map(|m| match m {
                    SimpleQueryMessage::Row(r) => r.get(0).map(str::to_owned),
                    _ => None,
                })
                .collect()
            }
            Client::Mysql(db) => {
                let sql = format!("SELECT * FROM {table} ORDER BY id");
                let rows: Vec<mysql_async::Row> = db.query(sql).await?;
                rows.into_iter()
                    .map(|r| format!("{:?}", r.unwrap()))
                    .collect()
            }
            Client::SqlServer(db) => {
                let sql = format!(
                    "SELECT (SELECT t.* FOR JSON PATH, INCLUDE_NULL_VALUES) FROM {table} t ORDER BY id"
                );
                let rows = db.simple_query(sql).await?.into_first_result().await?;
                rows.iter()
                    .map(|r| r.get::<&str, _>(0).unwrap_or_default().to_owned())
                    .collect()
            }
            Client::Mongo(db) => {
                let collection = db.collection::<Document>(table);
                let all = collection.find(doc! {});
                let all: Vec<Document> = all.sort(doc! { "_id": 1 }).await?.try_collect().await?;
                all.iter().map(ToString::to_string).collect()
            }
        })
    }

    /// What a query with one column of text answers.
    pub async fn texts(&mut self, sql: &str) -> Res<Vec<String>> {
        Ok(match &mut self.client {
            Client::Sqlite(db) => {
                let mut query = db.prepare(sql)?;
                let rows = query.query_map([], |r| r.get(0))?;
                rows.collect::<Result<_, _>>()?
            }
            Client::Postgres(db) => {
                let rows = db.query(sql, &[]).await?;
                rows.iter().map(|r| r.get(0)).collect()
            }
            Client::Mysql(db) => db.query(sql).await?,
            Client::SqlServer(db) => {
                let rows = db.simple_query(sql).await?.into_first_result().await?;
                rows.iter()
                    .map(|r| r.get::<&str, _>(0).unwrap_or_default().to_owned())
                    .collect()
            }
            Client::Mongo(_) => return Err("MongoDB does not use SQL".into()),
        })
    }

    /// The bytes that the database takes.
    pub async fn size(&mut self) -> Res<u64> {
        let sql = match self.kind {
            DatabaseKind::Sqlite => {
                "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size"
            }
            DatabaseKind::Postgres => "SELECT pg_database_size(current_database())",
            DatabaseKind::Mysql | DatabaseKind::Mariadb => {
                "SELECT CAST(sum(data_length + index_length) AS signed)
                 FROM information_schema.tables WHERE table_schema = database()"
            }
            _ => {
                "SELECT CAST(sum(CAST(used_pages AS bigint)) * 8192 AS bigint)
                 FROM sys.allocation_units"
            }
        };
        let bytes: i64 = match &mut self.client {
            Client::Sqlite(db) => db.query_row(sql, [], |r| r.get(0))?,
            Client::Postgres(db) => db.query_one(sql, &[]).await?.get(0),
            Client::Mysql(db) => db.query_first(sql).await?.unwrap_or(0),
            Client::SqlServer(db) => {
                let row = db.simple_query(sql).await?.into_row().await?;
                row.and_then(|r| r.get(0)).unwrap_or(0)
            }
            Client::Mongo(db) => {
                let stats = db.run_command(doc! { "dbStats": 1 }).await?;
                (stats.get_f64("dataSize")? + stats.get_f64("indexSize")?) as i64
            }
        };
        Ok(bytes as u64)
    }

    /// Removes a database from a server that stays.
    pub async fn end(self) -> Res<()> {
        if self.kind == DatabaseKind::Sqlserver {
            drop(self.client);
            let mut admin = sql_server("master").await?;
            let close = "ALTER DATABASE dbguard_bench SET SINGLE_USER WITH ROLLBACK IMMEDIATE;
                         DROP DATABASE dbguard_bench";
            admin.simple_query(close).await?.into_results().await?;
        }
        Ok(())
    }
}

async fn start_mongo(folder: &TempDir) -> Res<(Server, mongodb::Database, u16)> {
    let brew = PathBuf::from("/opt/homebrew/opt/mongodb-community/bin/mongod");
    let program = if brew.exists() { brew } else { "mongod".into() };
    let port = std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let process = Command::new(program)
        .arg("--dbpath")
        .arg(folder.path())
        .args([
            "--bind_ip",
            "127.0.0.1",
            "--nounixsocket",
            "--replSet",
            "rs",
        ])
        .args(["--wiredTigerCacheSizeGB", "0.5", "--oplogSize", "512"])
        .args(["--port", &port.to_string()])
        .stdout(Stdio::null())
        .spawn()?;
    let server = Server::Mongo(process);
    let address = format!("mongodb://127.0.0.1:{port}/?directConnection=true");
    let client = mongodb::Client::with_uri_str(&address).await?;
    let admin = client.database("admin");
    let members = [doc! { "_id": 0, "host": format!("127.0.0.1:{port}") }];
    let set = doc! { "replSetInitiate": { "_id": "rs", "members": &members[..] } };
    admin.run_command(set).await?;
    for _ in 0..100 {
        let hello = admin.run_command(doc! { "hello": 1 }).await?;
        if hello.get_bool("isWritablePrimary").unwrap_or(false) {
            return Ok((server, client.database("shop"), port));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("MongoDB did not become ready".into())
}
