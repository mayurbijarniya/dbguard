//! MongoDB and Atlas. Changes arrive as JSON requests, not SQL.
//!
//! MongoDB has no foreign keys and no triggers that run inside a transaction,
//! so a request changes only the documents that its own filter matches. The
//! user can describe links between collections. DBGuard then counts the
//! documents that would point to something that no longer exists.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::PathBuf,
    time::Duration,
};

use async_trait::async_trait;
use bson::{Bson, Document, RawDocumentBuf, doc, oid::ObjectId, spec::BinarySubtype};
use dbguard_core::{
    Error, Result,
    check::{Checked, Kind},
    connector::{ApprovedChange, Capabilities, Connector, RealState, SaveUndo},
    document::{Request, check},
    model::{
        ChangeSet, Column, Link, Problem, Row, RowChange, Rows, Table, TableChange, Target,
        UserLink, Value,
    },
};
use futures_util::TryStreamExt;
use mongodb::{
    Client, ClientSession, Collection, Database, IndexModel,
    error::{ErrorKind, TRANSIENT_TRANSACTION_ERROR, UNKNOWN_TRANSACTION_COMMIT_RESULT},
    options::{
        Acknowledgment, ClientOptions, Credential, ReadConcern, SelectionCriteria, ServerAddress,
        Tls, TlsOptions, TransactionOptions, WriteConcern,
    },
    results::CollectionType,
};
use tempfile::TempDir;
use tokio::sync::OnceCell;

use crate::{
    bridge::{self, Address, Bridge, Start},
    postgres::is_local,
    server::{Port, Server, needs_port, pid_file, socket_folder},
    space::{fits, too_big},
    sqlite::{MAX_CHANGED_ROWS, remove_copies},
    tools::{Install, program},
};

const SOCKET: &str = "mongodb.sock";
const WAIT: Duration = Duration::from_secs(10);
/// Documents in one request to the server.
const BATCH: usize = 1000;
/// Undo keeps every changed document, so their total size has a limit too.
const MAX_CHANGED_BYTES: usize = 64 * 1024 * 1024;
const SCHEMA_SAMPLE: i64 = 50;

pub struct Mongo {
    target: Target,
    password: Option<String>,
    copies: PathBuf,
    /// Open for as long as this connector lives.
    bridge: OnceCell<Bridge>,
}

type Raw = Collection<RawDocumentBuf>;

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

fn db_error(e: mongodb::error::Error) -> Error {
    if e.contains_label(TRANSIENT_TRANSACTION_ERROR) {
        return Error::Conflict(
            "Something else was changing these documents, or the connection was lost. \
             Nothing was saved. Try again."
                .into(),
        );
    }
    let text = match e.kind.as_ref() {
        ErrorKind::Command(c) => c.message.clone(),
        ErrorKind::ServerSelection { .. } => {
            "The server did not answer. Check the address, and that it accepts connections \
             from this computer."
                .into()
        }
        other => other.to_string(),
    };
    Error::Database(text)
}

trait Reply<T> {
    fn reply(self) -> Result<T>;
}
impl<T> Reply<T> for std::result::Result<T, mongodb::error::Error> {
    fn reply(self) -> Result<T> {
        self.map_err(db_error)
    }
}

fn unreadable(e: impl std::fmt::Display) -> Error {
    Error::Database(format!("A document could not be read: {e}"))
}

fn to_document(json: &serde_json::Value) -> Result<Document> {
    match Bson::try_from(json.clone()) {
        Ok(Bson::Document(document)) => Ok(document),
        Ok(_) => blocked("An object was expected."),
        Err(e) => blocked(format!("A value in the request is not valid: {e}")),
    }
}

fn parse(raw: &RawDocumentBuf) -> Result<Document> {
    Document::try_from(raw.as_ref()).map_err(unreadable)
}

fn id_of(document: &Document) -> Bson {
    document.get("_id").cloned().unwrap_or(Bson::Null)
}

/// Bytes that are equal exactly when two values are equal, type included.
fn exact(value: &Bson) -> Result<Vec<u8>> {
    doc! { "": value.clone() }.to_vec().map_err(unreadable)
}

fn field<'a>(document: &'a Document, path: &str) -> Option<&'a Bson> {
    match path.split_once('.') {
        None => document.get(path),
        Some((first, rest)) => field(document.get(first)?.as_document()?, rest),
    }
}

fn show(value: &Bson) -> Value {
    match value {
        Bson::Null => Value::Null,
        Bson::Int32(n) => Value::Int(n.to_string()),
        Bson::Int64(n) => Value::Int(n.to_string()),
        Bson::Double(n) => (*n).into(),
        Bson::Decimal128(n) => Value::Real(n.to_string()),
        Bson::String(text) => Value::Text(text.clone()),
        Bson::Boolean(b) => Value::Text(b.to_string()),
        Bson::ObjectId(id) => Value::Text(id.to_hex()),
        Bson::DateTime(time) => Value::Text(
            time.try_to_rfc3339_string()
                .unwrap_or_else(|_| time.timestamp_millis().to_string()),
        ),
        Bson::Binary(b) if b.subtype == BinarySubtype::Generic => Value::Blob(b.bytes.clone()),
        other => Value::Text(other.clone().into_relaxed_extjson().to_string()),
    }
}

/// `_id` first, then every top-level field in the order it first appears.
fn columns_of<'a>(documents: impl Iterator<Item = &'a Document>) -> Vec<String> {
    let mut columns = vec!["_id".to_owned()];
    for key in documents.flat_map(Document::keys) {
        if !columns.contains(key) {
            columns.push(key.clone());
        }
    }
    columns
}

fn as_row(document: &Document, columns: &[String]) -> Row {
    columns
        .iter()
        .map(|c| match document.get(c) {
            Some(value) => show(value),
            None => Value::Text("(no field)".into()),
        })
        .collect()
}

/// The original documents, before and after, of one row change.
type Pair = (Option<RawDocumentBuf>, Option<RawDocumentBuf>);

fn describe(table: &str, pairs: &[Pair]) -> Result<TableChange> {
    let mut parsed = Vec::new();
    for (before, after) in pairs {
        let parse = |raw: &Option<RawDocumentBuf>| raw.as_ref().map(parse).transpose();
        parsed.push((parse(before)?, parse(after)?));
    }
    let mut columns = columns_of(parsed.iter().flat_map(|(b, a)| b.iter().chain(a)));
    let row = |document: &Option<Document>, raw: &Option<RawDocumentBuf>| {
        let mut row = as_row(document.as_ref()?, &columns);
        row.push(Value::Blob(raw.as_ref()?.as_bytes().to_vec()));
        Some(row)
    };
    let rows = parsed
        .iter()
        .zip(pairs)
        .map(|((before, after), (raw_before, raw_after))| RowChange {
            before: row(before, raw_before),
            after: row(after, raw_after),
        })
        .collect();
    columns.push("(whole document)".into());
    Ok(TableChange {
        table: table.to_owned(),
        linked: false,
        key: vec![0],
        set_on_apply: Vec::new(),
        exact: Some(columns.len() - 1),
        columns,
        rows,
    })
}

/// The opposite of [`describe`].
fn originals(change: &TableChange) -> Result<Vec<Pair>> {
    let read = |row: &Option<Row>| match (row, change.exact) {
        (None, _) => Ok(None),
        (Some(row), Some(i)) => match row.get(i) {
            Some(Value::Blob(bytes)) => RawDocumentBuf::from_bytes(bytes.clone())
                .map(Some)
                .map_err(unreadable),
            _ => Err(Error::Storage("A saved document is missing.".into())),
        },
        _ => Err(Error::Storage("The saved documents are missing.".into())),
    };
    change
        .rows
        .iter()
        .map(|r| Ok((read(&r.before)?, read(&r.after)?)))
        .collect()
}

/// A MongoDB server that exists only for one preview.
struct LocalServer {
    server: Server,
    port: Option<Port>,
}

fn find_server() -> Result<PathBuf> {
    let mut folders: Vec<PathBuf> = ["/opt/homebrew", "/usr/local"]
        .iter()
        .flat_map(|root| {
            ["mongodb-community", "mongodb-community@8.0"]
                .map(|f| PathBuf::from(format!("{root}/opt/{f}/bin")))
        })
        .collect();
    if let Some(path) = std::env::var_os("PATH") {
        folders.extend(std::env::split_paths(&path));
    }
    if cfg!(windows) {
        folders.extend(crate::tools::windows_folders("MongoDB"));
    }
    folders
        .iter()
        .map(|f| f.join(format!("mongod{}", std::env::consts::EXE_SUFFIX)))
        .find(|p| p.exists())
        .ok_or_else(|| {
            Error::Blocked(format!(
                "MongoDB's server is needed to make a preview copy. {}",
                Install([
                    "brew tap mongodb/brew && brew trust mongodb/brew && brew install mongodb-community",
                    "https://www.mongodb.com/docs/manual/administration/install-on-linux/",
                    "winget install MongoDB.Server",
                ])
            ))
        })
}

#[cfg(unix)]
fn at_socket(path: PathBuf) -> Result<ServerAddress> {
    Ok(ServerAddress::Unix { path })
}

#[cfg(not(unix))]
fn at_socket(_: PathBuf) -> Result<ServerAddress> {
    blocked("MongoDB has no sockets on Windows. Use the host and the port.")
}

impl LocalServer {
    fn start(folder: TempDir) -> Result<Self> {
        let port = needs_port().then(Port::new).transpose()?;
        Self::start_with(folder, port)
    }

    fn start_with(folder: TempDir, port: Option<Port>) -> Result<Self> {
        let socket = socket_folder(&folder)?;
        let data = folder.path().join("data");
        std::fs::create_dir(&data)?;
        let mut command = program(find_server()?);
        command
            .arg("--dbpath")
            .arg(&data)
            .arg("--pidfilepath")
            .arg(pid_file(&folder))
            .args(["--wiredTigerCacheSizeGB", "0.25"])
            .args(["--setParameter", "diagnosticDataCollectionEnabled=false"])
            .args(["--setParameter", "ttlMonitorEnabled=false"]);
        match &port {
            Some(port) => {
                command
                    .args(["--auth", "--bind_ip", "127.0.0.1"])
                    .args(["--port", &port.number.to_string()]);
                #[cfg(unix)]
                command.arg("--nounixsocket");
            }
            // Listening only on a socket keeps the copy away from the network.
            None => {
                command
                    .args(["--port", "0", "--bind_ip"])
                    .arg(socket.path().join(SOCKET))
                    // Without this, a second socket appears in the shared /tmp.
                    .arg("--unixSocketPrefix")
                    .arg(socket.path());
            }
        }
        let server = Server::start(command, folder, socket, SOCKET, port.as_ref())?;
        Ok(Self { server, port })
    }

    /// The copy, ready for data. A new server with a password lets anyone on
    /// this computer make the first user, so that comes before everything else.
    async fn open(&self, database: &str) -> Result<Mongo> {
        let mut target = Target {
            database: database.to_owned(),
            ..Target::default()
        };
        let Some(port) = &self.port else {
            target.host = self.server.socket(SOCKET).to_string_lossy().into_owned();
            return Ok(Mongo::new(target, None, ""));
        };
        target.host = "127.0.0.1".into();
        target.port = port.number;
        let (client, _) = Mongo::new(target.clone(), None, "").connect().await?;
        let user = doc! { "createUser": "dbguard", "pwd": &port.password, "roles": ["root"] };
        client.database("admin").run_command(user).await.reply()?;
        client.shutdown().immediate(true).await;
        target.user = "dbguard".into();
        Ok(Mongo::new(target, Some(port.password.clone()), ""))
    }
}

/// How a collection was made, with only what can refuse a change.
struct Shape {
    options: Document,
    indexes: Vec<IndexModel>,
}

impl Mongo {
    pub fn new(target: Target, password: Option<String>, copies: impl Into<PathBuf>) -> Self {
        Self {
            target,
            password,
            copies: copies.into(),
            bridge: OnceCell::new(),
        }
    }

    async fn connect(&self) -> Result<(Client, Database)> {
        let t = &self.target;
        if !t.tls && !t.srv && !is_local(&t.host) {
            return blocked("Turn on encryption to connect to a database on another computer.");
        }
        // MongoDB's own driver can check neither of these.
        let bridged = bridge::needed(t);
        let mut options = if bridged {
            let start = || Bridge::open(t, &self.copies, Start::AtOnce);
            let bridge = self.bridge.get_or_try_init(start).await?;
            let mut options = ClientOptions::builder()
                .hosts(vec![match bridge.address() {
                    Address::Socket(path) => at_socket(path)?,
                    Address::Port(port) => ServerAddress::Tcp {
                        host: "127.0.0.1".into(),
                        port: Some(port),
                    },
                }])
                .build();
            options.direct_connection = Some(true);
            options
        } else if t.srv {
            ClientOptions::parse(format!("mongodb+srv://{}/", t.host))
                .await
                .reply()?
        } else {
            let hosts = t
                .host
                .split(',')
                .map(|host| {
                    let host = host.trim();
                    if host.starts_with('/') {
                        at_socket(host.into())
                    } else if host.contains(':') {
                        ServerAddress::parse(host).reply()
                    } else {
                        Ok(ServerAddress::Tcp {
                            host: host.to_owned(),
                            port: Some(t.port),
                        })
                    }
                })
                .collect::<Result<Vec<_>>>()?;
            let direct = hosts.len() == 1;
            let mut options = ClientOptions::builder().hosts(hosts).build();
            // The names inside a replica set often work only on its own network.
            options.direct_connection = Some(direct);
            options
        };
        options.app_name = Some("DBGuard".into());
        options.connect_timeout = Some(WAIT);
        options.server_selection_timeout = Some(WAIT);
        options.max_pool_size = Some(4);
        if !t.user.is_empty() {
            let source = match t.auth_source.as_str() {
                "" => "admin",
                other => other,
            };
            options.credential = Some(
                Credential::builder()
                    .username(t.user.clone())
                    .password(self.password.clone())
                    .source(source.to_owned())
                    .build(),
            );
        }
        // Amazon and Azure refuse this, and every change here is one transaction.
        options.retry_writes = Some(false);
        if (t.tls || t.srv) && !bridged {
            let mut tls = TlsOptions::default();
            if !t.ca_file.is_empty() {
                tls.ca_file_path = Some(t.ca_file.clone().into());
            }
            options.tls = Some(Tls::Enabled(tls));
        }
        let client = Client::with_options(options).reply()?;
        let db = client.database(&t.database);
        // The first real contact. It also checks the password.
        db.run_command(doc! { "ping": 1 }).await.reply()?;
        Ok((client, db))
    }

    fn links_to<'a>(&'a self, collection: &'a str) -> impl Iterator<Item = &'a UserLink> {
        self.target
            .links
            .iter()
            .filter(move |l| l.parent == collection)
    }

    /// Checks on the real database, and what the copy needs to look like.
    async fn inspect(&self, db: &Database, collection: &str) -> Result<BTreeMap<String, Shape>> {
        can_roll_back(db).await?;
        let mut names: BTreeSet<&str> = self
            .links_to(collection)
            .map(|link| link.table.as_str())
            .collect();
        names.insert(collection);
        let mut found = db.list_collections().await.reply()?;
        let mut shapes = BTreeMap::new();
        while let Some(info) = found.try_next().await.reply()? {
            if !names.contains(info.name.as_str()) {
                continue;
            }
            let options = Document::try_from(
                &bson::serialize_to_raw_document_buf(&info.options).map_err(unreadable)?,
            )
            .map_err(unreadable)?;
            let plain = matches!(info.collection_type, CollectionType::Collection)
                && !["capped", "timeseries", "viewOn", "encryptedFields"]
                    .iter()
                    .any(|o| {
                        options
                            .get(o)
                            .is_some_and(|v| *v != Bson::Boolean(false) && *v != Bson::Null)
                    });
            if !plain {
                return blocked(format!(
                    "{} is not a normal collection, so changes to it cannot be tracked safely.",
                    info.name
                ));
            }
            let mut keep = Document::new();
            for name in [
                "validator",
                "validationLevel",
                "validationAction",
                "collation",
                "clusteredIndex",
            ] {
                if let Some(value) = options.get(name).filter(|v| **v != Bson::Null) {
                    keep.insert(name, value.clone());
                }
            }
            let indexes: Vec<IndexModel> = db
                .collection::<Document>(&info.name)
                .list_indexes()
                .await
                .reply()?
                .try_collect()
                .await
                .reply()?;
            let indexes = indexes
                .into_iter()
                .filter(|i| i.options.as_ref().is_some_and(|o| o.unique == Some(true)))
                .collect();
            shapes.insert(
                info.name,
                Shape {
                    options: keep,
                    indexes,
                },
            );
        }
        if !shapes.contains_key(collection) {
            return blocked(format!("There is no collection called {collection}."));
        }
        Ok(shapes)
    }

    async fn preview_now(&self, change: &Checked) -> Result<ChangeSet> {
        let request = request_of(change)?;
        let (client, real) = self.connect().await?;
        let shapes = self.inspect(&real, &request.collection).await?;
        let mut size = 0;
        for name in shapes.keys() {
            size += size_of(&real, name).await?;
        }
        if !fits(size) {
            return Err(too_big("These collections are", size));
        }
        crate::space::check(&self.copies, size as u64, 3)?;

        let folder = crate::server::copy_folder(&self.copies)?;
        let server = tokio::task::spawn_blocking(move || LocalServer::start(folder))
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        let result = async {
            let copier = server.open(&self.target.database).await?;
            let (copy_client, copy) = copier.connect().await?;
            // Every collection is read as it was at one moment.
            let mut snapshot = one_moment(&client, &real, &request.collection).await?;
            for (name, shape) in &shapes {
                let mut create = doc! { "create": name };
                create.extend(shape.options.clone());
                copy.run_command(create).await.reply()?;
                copy_documents(&real, &mut snapshot, &copy, name).await?;
                if !shape.indexes.is_empty() {
                    copy.collection::<Document>(name)
                        .create_indexes(shape.indexes.clone())
                        .await
                        .reply()?;
                }
            }
            let mut session = copy_client.start_session().await.reply()?;
            let measured = self.measure(&copy, &mut session, request, change.kind(), None);
            let mut measured = measured.await?;
            let mut notes = Vec::new();
            if self.links_to(&request.collection).next().is_none() && change.kind() != Kind::Insert
            {
                notes.push(
                    "MongoDB does not record links between collections, and none are described for \
                     this one. Other documents may still point to these.",
                );
            }
            if self.target.host.ends_with(".mongodb.net") {
                notes.push("What your Atlas Triggers do is not part of this preview.");
            }
            measured.note = notes.join(" ");
            drop(session);
            copy_client.shutdown().immediate(true).await;
            Ok(measured)
        }
        .await;
        tokio::task::spawn_blocking(move || server.server.stop())
            .await
            .map_err(|e| Error::Database(e.to_string()))??;
        client.shutdown().immediate(true).await;
        result
    }

    /// Runs the request and returns every document it changed. `preview` is
    /// given when the change is real, so new documents get the ids that the
    /// user saw.
    async fn measure(
        &self,
        db: &Database,
        session: &mut ClientSession,
        request: &Request,
        kind: Kind,
        preview: Option<&ChangeSet>,
    ) -> Result<ChangeSet> {
        let collection: Raw = db.collection(&request.collection);
        let pairs = match kind {
            Kind::Select | Kind::Migration => {
                return blocked("This request changes no documents.");
            }
            Kind::Insert => insert(&collection, session, request, preview).await?,
            Kind::Update | Kind::Delete => {
                let filter = to_document(&request.filter)?;
                let before = matching(&collection, session, request, &filter).await?;
                let ids: Vec<Bson> = before
                    .iter()
                    .map(|raw| Ok(id_of(&parse(raw)?)))
                    .collect::<Result<_>>()?;
                let touched = if ids.is_empty() {
                    0
                } else if kind == Kind::Delete {
                    let work = collection.delete_many(filter).session(&mut *session);
                    work.await.reply()?.deleted_count
                } else {
                    let update = to_document(&request.update)?;
                    let work = collection
                        .update_many(filter, update)
                        .session(&mut *session);
                    work.await.reply()?.matched_count
                };
                if touched != ids.len() as u64 {
                    return blocked(
                        "This changed more than DBGuard could measure, so it was cancelled.",
                    );
                }
                let mut after = by_ids(&collection, session, &ids).await?;
                let mut pairs = Vec::new();
                for (raw, id) in before.into_iter().zip(&ids) {
                    let now = after.remove(&exact(id)?);
                    if now.as_ref() != Some(&raw) {
                        pairs.push((Some(raw), now));
                    }
                }
                pairs
            }
        };
        if pairs.is_empty() {
            return Ok(ChangeSet::default());
        }
        let mut impacts = Vec::new();
        for link in self.links_to(&request.collection) {
            let count = left_without(db, session, link, &pairs).await?;
            if count > 0 {
                let documents = if count == 1 { "document" } else { "documents" };
                impacts.push(format!(
                    "{count} {documents} in {} will point to nothing, because {}.{} leads to \
                     {}.{}.",
                    link.table, link.table, link.column, link.parent, link.parent_column
                ));
            }
        }
        Ok(ChangeSet {
            tables: vec![describe(&request.collection, &pairs)?],
            impacts,
            ..ChangeSet::default()
        })
    }

    async fn undo_now(
        &self,
        db: &Database,
        session: &mut ClientSession,
        applied: &ChangeSet,
    ) -> Result<()> {
        let refuse = |why: String| Err(Error::Conflict(format!("Undo was refused. {why}")));
        for change in &applied.tables {
            let collection: Raw = db.collection(&change.table);
            let pairs = originals(change)?;
            let ids = ids_of(&pairs)?;
            if !matches_side(&collection, session, &pairs, &ids, |p| &p.1).await? {
                return refuse(format!("Newer edits were made in {}.", change.table));
            }
            let fits = |e: mongodb::error::Error| match db_error(e) {
                busy @ Error::Conflict(_) => busy,
                e => Error::Conflict(format!("Undo was refused. A document no longer fits: {e}.")),
            };
            let removed: Vec<Pair> = pairs
                .iter()
                .filter(|(before, _)| before.is_none())
                .cloned()
                .collect();
            if !removed.is_empty() {
                for link in self.links_to(&change.table) {
                    // As if they were already deleted: who still points to them?
                    let deleted: Vec<Pair> = removed
                        .iter()
                        .map(|(_, after)| (after.clone(), None))
                        .collect();
                    if left_without(db, session, link, &deleted).await? > 0 {
                        return refuse(format!(
                            "Newer documents in {} depend on this data.",
                            link.table
                        ));
                    }
                }
            }
            for ((before, after), id) in pairs.iter().zip(&ids) {
                match (before, after) {
                    (Some(before), None) => {
                        let work = collection.insert_one(before).session(&mut *session);
                        work.await.map_err(fits)?;
                    }
                    (Some(before), Some(_)) => {
                        let work = collection
                            .replace_one(doc! { "_id": id.clone() }, before)
                            .session(&mut *session);
                        work.await.map_err(fits)?;
                    }
                    (None, _) => {
                        let work = collection
                            .delete_one(doc! { "_id": id.clone() })
                            .session(&mut *session);
                        work.await.map_err(fits)?;
                    }
                }
            }
            if !matches_side(&collection, session, &pairs, &ids, |p| &p.0).await? {
                return refuse(format!(
                    "A document in {} could not be restored exactly.",
                    change.table
                ));
            }
        }
        Ok(())
    }
}

fn request_of(change: &Checked) -> Result<&Request> {
    change
        .request()
        .ok_or_else(|| Error::Blocked("This is not a MongoDB request.".into()))
}

/// Only a replica set or a sharded cluster has transactions.
async fn can_roll_back(db: &Database) -> Result<()> {
    let hello = db.run_command(doc! { "hello": 1 }).await.reply()?;
    let sharded = hello.get_str("msg").is_ok_and(|m| m == "isdbgrid");
    if !sharded && !hello.contains_key("setName") {
        return blocked(
            "Safe rollback is not available, because this MongoDB server runs alone. \
             Changes need a replica set, which can have just one member.",
        );
    }
    if !hello.get_bool("isWritablePrimary").unwrap_or(false) {
        return blocked("This server only holds a copy. Connect to the primary server.");
    }
    Ok(())
}

/// The size of a collection. Services that cannot tell are fine, because
/// [`copy_documents`] stops at the same limit.
async fn size_of(db: &Database, name: &str) -> Result<i64> {
    let number = |value: Option<&Bson>| match value {
        Some(Bson::Int32(n)) => i64::from(*n),
        Some(Bson::Int64(n)) => *n,
        Some(Bson::Double(n)) => *n as i64,
        _ => 0,
    };
    let collection = db.collection::<Document>(name);
    let stats = doc! { "$collStats": { "storageStats": {} } };
    if let Ok(found) = collection.aggregate([stats]).await {
        let parts: Vec<Document> = found.try_collect().await.reply()?;
        return Ok(parts
            .iter()
            .map(|part| number(field(part, "storageStats.size")))
            .sum());
    }
    let answer = db.run_command(doc! { "collStats": name }).await;
    Ok(answer.map_or(0, |stats| number(stats.get("size"))))
}

/// A session that sees all collections as they were at one moment. Amazon
/// DocumentDB and some small Atlas clusters have no snapshot sessions, but
/// can do the same with a transaction that only reads.
async fn one_moment(client: &Client, db: &Database, name: &str) -> Result<ClientSession> {
    let mut snapshot = client.start_session().snapshot(true).await.reply()?;
    let look: Raw = db.collection(name);
    let try_it = look.find_one(doc! {}).session(&mut snapshot).await;
    if try_it.is_ok() {
        return Ok(snapshot);
    }
    let mut session = client.start_session().await.reply()?;
    session
        .start_transaction()
        .read_concern(ReadConcern::snapshot())
        .await
        .reply()?;
    Ok(session)
}

async fn copy_documents(
    real: &Database,
    snapshot: &mut ClientSession,
    copy: &Database,
    name: &str,
) -> Result<()> {
    let from: Raw = real.collection(name);
    let to: Raw = copy.collection(name);
    let mut found = from.find(doc! {}).session(&mut *snapshot).await.reply()?;
    let (mut batch, mut bytes, mut total) = (Vec::new(), 0, 0);
    while let Some(document) = found.next(&mut *snapshot).await.transpose().reply()? {
        bytes += document.as_bytes().len();
        batch.push(document);
        if batch.len() == BATCH || bytes > 8 * 1024 * 1024 {
            total += bytes as i64;
            if !fits(total) {
                return blocked("The collection grew past the limit while it was copied.");
            }
            to.insert_many(std::mem::take(&mut batch))
                .bypass_document_validation(true)
                .await
                .reply()?;
            bytes = 0;
        }
    }
    if !batch.is_empty() {
        to.insert_many(batch)
            .bypass_document_validation(true)
            .await
            .reply()?;
    }
    Ok(())
}

async fn matching(
    collection: &Raw,
    session: &mut ClientSession,
    request: &Request,
    filter: &Document,
) -> Result<Vec<RawDocumentBuf>> {
    let mut found = collection
        .find(filter.clone())
        .limit(MAX_CHANGED_ROWS + 1)
        .session(&mut *session)
        .await
        .reply()?;
    let (mut documents, mut bytes) = (Vec::new(), 0);
    while let Some(document) = found.next(&mut *session).await.transpose().reply()? {
        bytes += document.as_bytes().len();
        documents.push(document);
        if bytes > MAX_CHANGED_BYTES || documents.len() as i64 > MAX_CHANGED_ROWS {
            return blocked(format!(
                "This changes more than {MAX_CHANGED_ROWS} documents or 64 MB, so split it up."
            ));
        }
        if documents.len() > 1 && !request.many {
            return blocked(
                "The filter matches more than one document, so it is not clear which one would \
                 change. Filter by _id, or use the \"Many\" operation.",
            );
        }
    }
    Ok(documents)
}

async fn insert(
    collection: &Raw,
    session: &mut ClientSession,
    request: &Request,
    preview: Option<&ChangeSet>,
) -> Result<Vec<Pair>> {
    let seen = match preview.and_then(|p| p.tables.first()) {
        Some(table) => originals(table)?,
        None => Vec::new(),
    };
    let (mut ids, mut documents) = (Vec::new(), Vec::new());
    for (i, json) in request.documents.iter().enumerate() {
        let mut given = to_document(json)?;
        let id = match given.remove("_id") {
            Some(id) => id,
            None => match seen.get(i) {
                Some((_, Some(raw))) => id_of(&parse(raw)?),
                _ => Bson::ObjectId(ObjectId::new()),
            },
        };
        let mut document = doc! { "_id": id.clone() };
        document.extend(given);
        documents.push(RawDocumentBuf::try_from(&document).map_err(unreadable)?);
        ids.push(id);
    }
    if documents.len() as i64 > MAX_CHANGED_ROWS {
        return blocked(format!(
            "This adds more than {MAX_CHANGED_ROWS} documents, so split it up."
        ));
    }
    let work = collection.insert_many(documents).session(&mut *session);
    work.await.reply()?;
    let mut stored = by_ids(collection, session, &ids).await?;
    ids.iter()
        .map(|id| match stored.remove(&exact(id)?) {
            Some(document) => Ok((None, Some(document))),
            None => blocked("A new document could not be read back."),
        })
        .collect()
}

/// Documents by the exact form of their `_id`.
async fn by_ids(
    collection: &Raw,
    session: &mut ClientSession,
    ids: &[Bson],
) -> Result<HashMap<Vec<u8>, RawDocumentBuf>> {
    let mut documents = HashMap::new();
    for batch in ids.chunks(BATCH) {
        let mut found = collection
            .find(doc! { "_id": { "$in": batch } })
            .session(&mut *session)
            .await
            .reply()?;
        while let Some(raw) = found.next(&mut *session).await.transpose().reply()? {
            documents.insert(exact(&id_of(&parse(&raw)?))?, raw);
        }
    }
    Ok(documents)
}

fn ids_of(pairs: &[Pair]) -> Result<Vec<Bson>> {
    pairs
        .iter()
        .map(|(before, after)| match before.as_ref().or(after.as_ref()) {
            Some(raw) => Ok(id_of(&parse(raw)?)),
            None => Err(Error::Storage("A saved document is missing.".into())),
        })
        .collect()
}

/// Whether the stored documents equal one side of every pair, byte for byte.
async fn matches_side(
    collection: &Raw,
    session: &mut ClientSession,
    pairs: &[Pair],
    ids: &[Bson],
    side: fn(&Pair) -> &Option<RawDocumentBuf>,
) -> Result<bool> {
    let stored = by_ids(collection, session, ids).await?;
    for (pair, id) in pairs.iter().zip(ids) {
        if stored.get(&exact(id)?) != side(pair).as_ref() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// How many documents point to a value that the change took away.
async fn left_without(
    db: &Database,
    session: &mut ClientSession,
    link: &UserLink,
    pairs: &[Pair],
) -> Result<u64> {
    let mut gone: BTreeMap<Vec<u8>, Bson> = BTreeMap::new();
    let values = |raw: &Option<RawDocumentBuf>| -> Result<Option<Bson>> {
        let Some(raw) = raw else { return Ok(None) };
        let value = field(&parse(raw)?, &link.parent_column).cloned();
        Ok(value.filter(|v| *v != Bson::Null))
    };
    for (before, _) in pairs {
        if let Some(value) = values(before)? {
            gone.insert(exact(&value)?, value);
        }
    }
    for (_, after) in pairs {
        if let Some(value) = values(after)? {
            gone.remove(&exact(&value)?);
        }
    }
    let gone: Vec<Bson> = gone.into_values().collect();
    let parents: Collection<Document> = db.collection(&link.parent);
    let children: Collection<Document> = db.collection(&link.table);
    let changed = ids_of(pairs)?;
    let mut count = 0;
    for batch in gone.chunks(BATCH) {
        let mut lost: Vec<Bson> = batch.to_vec();
        if link.parent_column != "_id" {
            // Another document may still have the same value.
            let mut others = parents
                .find(doc! { &link.parent_column: { "$in": batch }, "_id": { "$nin": &changed } })
                .session(&mut *session)
                .await
                .reply()?;
            while let Some(other) = others.next(&mut *session).await.transpose().reply()? {
                lost.retain(|v| field(&other, &link.parent_column) != Some(v));
            }
        }
        count += children
            .count_documents(doc! { &link.column: { "$in": lost } })
            .session(&mut *session)
            .await
            .reply()?;
    }
    Ok(count)
}

async fn begin(client: &Client) -> Result<ClientSession> {
    let mut session = client.start_session().await.reply()?;
    let options = TransactionOptions::builder()
        .read_concern(ReadConcern::snapshot())
        .write_concern(WriteConcern::builder().w(Acknowledgment::Majority).build())
        .selection_criteria(SelectionCriteria::ReadPreference(
            mongodb::options::ReadPreference::Primary,
        ))
        .build();
    session
        .start_transaction()
        .with_options(options)
        .await
        .reply()?;
    Ok(session)
}

/// Commits, and tells a refused commit apart from a lost connection.
async fn commit(session: &mut ClientSession) -> Result<()> {
    match session.commit_transaction().await {
        Ok(()) => Ok(()),
        Err(e)
            if e.contains_label(UNKNOWN_TRANSACTION_COMMIT_RESULT)
                || !matches!(e.kind.as_ref(), ErrorKind::Command(_)) =>
        {
            Err(Error::Unknown(format!(
                "The connection was lost while saving: {}. Check the real documents.",
                db_error(e)
            )))
        }
        Err(e) => Err(db_error(e)),
    }
}

#[async_trait]
impl Connector for Mongo {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            undo: true,
            linked_impact: !self.target.links.is_empty(),
            copy_method: "a private local MongoDB server",
        }
    }

    fn check(&self, statement: &str) -> Result<Checked> {
        check(statement)
    }

    async fn problems(&self) -> Result<Vec<Problem>> {
        Ok(find_server().err().map(Problem::from).into_iter().collect())
    }

    async fn test(&self) -> Result<String> {
        let (_client, db) = self.connect().await?;
        let info = db.run_command(doc! { "buildInfo": 1 }).await.reply()?;
        can_roll_back(&db).await?;
        Ok(format!(
            "MongoDB {}",
            info.get_str("version").unwrap_or_default()
        ))
    }

    /// Fields come from a sample, because MongoDB does not require a schema.
    async fn read_schema(&self) -> Result<Vec<Table>> {
        let (_client, db) = self.connect().await?;
        let mut names = db.list_collection_names().await.reply()?;
        names.retain(|n| !n.starts_with("system."));
        names.sort();
        let mut tables = Vec::new();
        for name in names {
            let sample: Vec<Document> = db
                .collection::<Document>(&name)
                .find(doc! {})
                .limit(SCHEMA_SAMPLE)
                .await
                .reply()?
                .try_collect()
                .await
                .reply()?;
            let columns = columns_of(sample.iter())
                .into_iter()
                .map(|field| {
                    let values: Vec<_> = sample.iter().filter_map(|d| d.get(&field)).collect();
                    let kinds: BTreeSet<String> = values
                        .iter()
                        .filter(|v| ***v != Bson::Null)
                        .map(|v| format!("{:?}", v.element_type()))
                        .collect();
                    Column {
                        data_type: kinds.into_iter().collect::<Vec<_>>().join(" or "),
                        nullable: values.len() < sample.len()
                            || values.iter().any(|v| **v == Bson::Null),
                        primary_key: field == "_id",
                        name: field,
                    }
                })
                .collect();
            let links = self
                .target
                .links
                .iter()
                .filter(|l| l.table == name)
                .map(|l| Link {
                    columns: vec![l.column.clone()],
                    references_table: l.parent.clone(),
                })
                .collect();
            tables.push(Table {
                name,
                columns,
                links,
            });
        }
        Ok(tables)
    }

    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows> {
        let request = request_of(query)?;
        if query.kind() != Kind::Select {
            return blocked("Only find can read documents.");
        }
        let (_client, db) = self.connect().await?;
        let mut documents: Vec<Document> = db
            .collection::<Document>(&request.collection)
            .find(to_document(&request.filter)?)
            .sort(to_document(&request.sort)?)
            .limit(limit as i64 + 1)
            .max_time(WAIT)
            .await
            .reply()?
            .try_collect()
            .await
            .reply()?;
        let truncated = documents.len() > limit;
        documents.truncate(limit);
        let columns = columns_of(documents.iter());
        Ok(Rows {
            rows: documents.iter().map(|d| as_row(d, &columns)).collect(),
            columns,
            truncated,
        })
    }

    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        self.preview_now(change).await
    }

    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        let request = request_of(change.checked())?;
        let (client, db) = self.connect().await?;
        self.inspect(&db, &request.collection).await?;
        let mut session = begin(&client).await?;
        let checked = async {
            let kind = change.checked().kind();
            let applied = self
                .measure(&db, &mut session, request, kind, Some(change.preview()))
                .await?;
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
            // If this fails, the server drops the transaction by itself.
            let _ = session.abort_transaction().await;
            return Err(e);
        }
        commit(&mut session).await
    }

    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        let (client, db) = self.connect().await?;
        can_roll_back(&db).await?;
        let mut session = begin(&client).await?;
        if let Err(e) = self.undo_now(&db, &mut session, applied).await {
            let _ = session.abort_transaction().await;
            return Err(e);
        }
        commit(&mut session).await
    }

    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        let (client, db) = self.connect().await?;
        can_roll_back(&db).await?;
        // A transaction reads one moment, and only saved data.
        let mut session = begin(&client).await?;
        let (mut before, mut after) = (true, true);
        for change in &applied.tables {
            let collection: Raw = db.collection(&change.table);
            let pairs = originals(change)?;
            let ids = ids_of(&pairs)?;
            before &= matches_side(&collection, &mut session, &pairs, &ids, |p| &p.0).await?;
            after &= matches_side(&collection, &mut session, &pairs, &ids, |p| &p.1).await?;
        }
        let _ = session.abort_transaction().await;
        Ok(match (before, after) {
            (true, false) => RealState::Before,
            (false, true) => RealState::After,
            _ => RealState::Neither,
        })
    }

    async fn remove_leftovers(&self) -> Result<()> {
        let copies = self.copies.clone();
        tokio::task::spawn_blocking(move || remove_copies(&copies))
            .await
            .map_err(|e| Error::Database(e.to_string()))?
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    /// How every preview works on Windows. Needs `mongod`.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_copy_on_a_port_needs_its_password() {
        if find_server().is_err() {
            return;
        }
        let start = || LocalServer::start_with(TempDir::new()?, Some(Port::new()?));
        let server = tokio::task::spawn_blocking(start).await.unwrap().unwrap();
        let ours = server.open("shop").await.unwrap();
        let other = Mongo::new(
            Target {
                user: String::new(),
                ..ours.target.clone()
            },
            None,
            "",
        );
        let (client, db) = ours.connect().await.unwrap();
        db.list_collection_names().await.unwrap();
        let (stranger, db) = other.connect().await.unwrap(); // may only say hello
        assert!(db.list_collection_names().await.is_err());
        assert!(server.open("shop").await.is_err(), "no second first user");
        client.shutdown().immediate(true).await;
        stranger.shutdown().immediate(true).await;
        server.server.stop().unwrap();
    }
}
