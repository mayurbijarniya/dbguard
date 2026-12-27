//! Gets to a database that needs more than an address and a password: a private
//! network behind SSH, AWS Session Manager or Google's proxy, or a cloud login
//! that hands out a new password every few minutes.
//!
//! All of it runs through the programs that people already use for this. They
//! know the user's keys and cloud account, so DBGuard never sees those.

use std::{
    net::TcpListener,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use async_trait::async_trait;
use dbguard_core::{
    Error, Result,
    check::Checked,
    connector::{ApprovedChange, Capabilities, Connector, Login, RealState, SaveUndo},
    migration::Bundle,
    model::{Auth, BackedUp, ChangeSet, DatabaseKind, Problem, Rows, Table, Target},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, BufReader},
    net::TcpStream,
    process::{Child, Command},
};

use crate::tools::{self, Install};

type Make = Box<dyn Fn(Target, Login) -> Result<Box<dyn Connector>> + Send + Sync>;
/// Names a file about a running gateway, so that a crash leaves a trace of it.
const NOTE: &str = "gateway-";

/// Opens the way in for each piece of work and closes it afterwards.
pub struct Reach {
    kind: DatabaseKind,
    target: Target,
    login: Login,
    /// For work that needs no connection.
    plain: Box<dyn Connector>,
    make: Make,
    copies: PathBuf,
}

fn blocked<T>(message: impl Into<String>) -> Result<T> {
    Err(Error::Blocked(message.into()))
}

/// Anything else could be read by a program as an option.
fn plain_word(text: &str, extra: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// `us-east-1` in `shop.abc.us-east-1.rds.amazonaws.com`.
fn aws_region(host: &str) -> Result<&str> {
    let labels: Vec<&str> = host.split('.').collect();
    labels
        .iter()
        .position(|l| *l == "rds" || *l == "docdb")
        .and_then(|i| match labels.get(i + 1) {
            // China: shop.abc.rds.cn-north-1.amazonaws.com.cn
            Some(next) if next.starts_with("cn-") => Some(*next),
            _ => labels.get(i.checked_sub(1)?).copied(),
        })
        .filter(|region| plain_word(region, "-") && region.contains('-'))
        .ok_or_else(|| {
            Error::Blocked(
                "An AWS login needs the database's own address, which ends in \
                 .rds.amazonaws.com."
                    .into(),
            )
        })
}

pub fn needed(target: &Target) -> bool {
    target.auth != Auth::Password
        || [&target.ssh, &target.aws_instance, &target.google_instance]
            .iter()
            .any(|way| !way.is_empty())
}

/// The process that holds a tunnel open. Dropping it closes the tunnel.
struct Gateway {
    process: Child,
    group: u32,
    said: Arc<Mutex<String>>,
    note: PathBuf,
}

const AWS: Install = Install([
    "brew install awscli",
    "sudo snap install aws-cli --classic",
    "winget install Amazon.AWSCLI",
]);
const SESSION_MANAGER: Install = Install([
    "brew install --cask session-manager-plugin",
    "https://docs.aws.amazon.com/systems-manager/latest/userguide/session-manager-working-with-install-plugin.html",
    "winget install Amazon.SessionManagerPlugin",
]);
const GCLOUD: Install = Install([
    "brew install --cask gcloud-cli",
    "sudo snap install google-cloud-cli --classic",
    "winget install Google.CloudSDK",
]);
const ALLOY_PROXY: Install = Install(["gcloud components install alloydb-auth-proxy"; 3]);
const SQL_PROXY: Install = Install([
    "brew install cloud-sql-proxy",
    "https://cloud.google.com/sql/docs/mysql/sql-proxy",
    "https://cloud.google.com/sql/docs/mysql/sql-proxy",
]);
const AZ: Install = Install([
    "brew install azure-cli",
    "https://learn.microsoft.com/cli/azure/install-azure-cli-linux",
    "winget install Microsoft.AzureCLI",
]);
const SSH: Install = Install([
    "brew install openssh",
    "sudo apt install openssh-client",
    "https://learn.microsoft.com/windows-server/administration/openssh/openssh_install_firstuse",
]);

fn listen(pipe: impl AsyncRead + Unpin + Send + 'static, said: Arc<Mutex<String>>) {
    tokio::spawn(async move {
        let mut lines = BufReader::new(pipe).lines();
        // Reading on keeps the program from stopping on a full pipe.
        while let Ok(Some(line)) = lines.next_line().await {
            if let Ok(mut said) = said.lock()
                && said.len() < 8000
            {
                said.push_str(&line);
                said.push('\n');
            }
        }
    });
}

impl Gateway {
    async fn open(mut command: Command, port: u16, copies: &Path, name: &str) -> Result<Self> {
        // Its own group, because `aws` starts a second program.
        #[cfg(unix)]
        command.process_group(0);
        let mut process = command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let said = Arc::new(Mutex::new(String::new()));
        if let Some(pipe) = process.stdout.take() {
            listen(pipe, said.clone());
        }
        if let Some(pipe) = process.stderr.take() {
            listen(pipe, said.clone());
        }
        std::fs::create_dir_all(copies)?;
        let note = copies.join(format!("{NOTE}{}", process.id().unwrap_or(0)));
        std::fs::write(&note, port.to_string())?;
        let mut gateway = Self {
            group: process.id().unwrap_or(0),
            process,
            said,
            note,
        };
        for _ in 0..300 {
            if gateway.process.try_wait()?.is_some() {
                tokio::time::sleep(Duration::from_millis(100)).await; // last words
                return blocked(format!("{name} did not open. {}", gateway.last_words()));
            }
            if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
                return Ok(gateway);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        let words = gateway.last_words();
        gateway.close().await;
        blocked(format!("{name} did not open in 30 seconds. {words}"))
    }

    fn last_words(&self) -> String {
        self.said
            .lock()
            .map(|said| tools::last_lines(&said))
            .unwrap_or_default()
    }

    #[cfg(unix)]
    fn signal(&self, number: i32) {
        if self.group > 1 {
            // SAFETY: a plain system call on the group that this started.
            unsafe { libc::kill(-(self.group as i32), number) };
        }
    }

    /// The program and what it started. Windows has no groups for this.
    #[cfg(windows)]
    fn end_tree(&self) {
        let _ = tools::program("taskkill")
            .args(["/T", "/F", "/PID", &self.group.to_string()])
            .output();
    }

    /// Asks first, so that AWS ends its session at once instead of after
    /// twenty minutes. Then makes sure.
    async fn close(mut self) {
        #[cfg(unix)]
        {
            self.signal(libc::SIGINT);
            let _ = tokio::time::timeout(Duration::from_secs(3), self.process.wait()).await;
            self.signal(libc::SIGKILL);
        }
        #[cfg(windows)]
        self.end_tree();
        let _ = self.process.kill().await;
    }
}

impl Drop for Gateway {
    fn drop(&mut self) {
        #[cfg(unix)]
        if self.process.id().is_some() {
            self.signal(libc::SIGKILL); // not closed yet
        }
        #[cfg(windows)]
        if self.process.id().is_some() {
            self.end_tree();
        }
        let _ = self.process.start_kill();
        let _ = std::fs::remove_file(&self.note);
    }
}

/// Stops gateways that outlived a crash. Their old number may now belong to
/// another program, so the port must be in its command line too.
pub fn stop_leftovers(copies: &Path) {
    let Ok(list) = std::fs::read_dir(copies) else {
        return;
    };
    for entry in list.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_prefix(NOTE) else {
            continue;
        };
        let port = std::fs::read_to_string(entry.path()).unwrap_or_default();
        if let Ok(number) = id.parse::<i32>()
            && number > 1
            && !port.is_empty()
            && crate::server::command_line(id).contains(&port)
        {
            #[cfg(unix)]
            // SAFETY: a plain system call on the group checked above.
            unsafe {
                libc::kill(-number, libc::SIGKILL);
            }
            #[cfg(windows)]
            let _ = tools::program("taskkill")
                .args(["/T", "/F", "/PID", id])
                .output();
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

impl Reach {
    pub fn new(
        kind: DatabaseKind,
        target: Target,
        login: Login,
        copies: &Path,
        make: Make,
    ) -> Result<Self> {
        let ways = [&target.ssh, &target.aws_instance, &target.google_instance];
        if ways.iter().filter(|w| !w.is_empty()).count() > 1 {
            return blocked("Choose only one way to reach the database.");
        }
        if !target.ssh.is_empty() && !plain_word(&target.ssh, "@._-:") {
            return blocked("Write the SSH server as name@example.com or name@example.com:22.");
        }
        if !target.aws_instance.is_empty()
            && !(plain_word(&target.aws_instance, "-_:.")
                && ["i-", "mi-", "ecs:"]
                    .iter()
                    .any(|start| target.aws_instance.starts_with(start)))
        {
            return blocked("Write the id of the EC2 instance, such as i-0123456789abcdef0.");
        }
        let google = &target.google_instance;
        if !google.is_empty() {
            if !plain_word(google, "-_:./") {
                return blocked("The name of the Google instance is not valid.");
            }
            let cloud_sql = google.split(':').filter(|p| !p.is_empty()).count() >= 3;
            let alloy = google.starts_with("projects/") && google.contains("/instances/");
            if !cloud_sql && !alloy {
                return blocked(
                    "Write the Google instance as project:region:instance, or as \
                     projects/.../instances/... for AlloyDB.",
                );
            }
        } else if !ways.iter().all(|w| w.is_empty()) {
            if target.srv || target.host.contains(',') || target.host.starts_with('/') {
                return blocked("A tunnel needs the address of exactly one server.");
            }
            if !plain_word(&target.host, "._-:") {
                return blocked("The host is not valid.");
            }
        }
        if !target.aws_profile.is_empty() && !plain_word(&target.aws_profile, "@._-+=/ ") {
            return blocked("The name of the AWS profile is not valid.");
        }
        let supported = match target.auth {
            Auth::Password => true,
            Auth::Aws => matches!(
                kind,
                DatabaseKind::Postgres | DatabaseKind::Mysql | DatabaseKind::Mariadb
            ),
            Auth::Google => matches!(kind, DatabaseKind::Postgres | DatabaseKind::Mysql),
            Auth::Azure => matches!(
                kind,
                DatabaseKind::Postgres | DatabaseKind::Mysql | DatabaseKind::Sqlserver
            ),
        };
        if !supported {
            return blocked("This cloud login does not exist for this kind of database.");
        }
        if target.auth != Auth::Password {
            if !target.tls && google.is_empty() {
                return blocked("A cloud login needs an encrypted connection.");
            }
            if !plain_word(&target.user, "@._-+") {
                return blocked("The user name is not valid for a cloud login.");
            }
        }
        Ok(Self {
            kind,
            plain: make(target.clone(), login.clone())?,
            target,
            login,
            make,
            copies: copies.to_owned(),
        })
    }

    fn aws(&self) -> Result<Command> {
        let mut aws = tools::command("aws", &AWS)?;
        if !self.target.aws_profile.is_empty() {
            aws.args(["--profile", &self.target.aws_profile]);
        }
        Ok(aws)
    }

    /// A password that works for a few minutes, from the user's cloud account.
    async fn token(&self) -> Result<Option<String>> {
        let t = &self.target;
        let secret = match t.auth {
            Auth::Password => return Ok(self.login.password.clone()),
            // Google's proxy signs in by itself.
            Auth::Google if !t.google_instance.is_empty() => return Ok(None),
            Auth::Aws => {
                let mut aws = self.aws()?;
                aws.args(["rds", "generate-db-auth-token"])
                    // Signed for the real address, also behind a tunnel.
                    .args(["--hostname", &t.host, "--port", &t.port.to_string()])
                    .args(["--region", aws_region(&t.host)?, "--username", &t.user]);
                tools::secret_from(aws, "AWS").await?
            }
            Auth::Google => {
                let mut gcloud = tools::command("gcloud", &GCLOUD)?;
                gcloud.args(["sql", "generate-login-token", "--quiet"]);
                tools::secret_from(gcloud, "Google Cloud").await?
            }
            Auth::Azure => {
                let mut az = tools::command("az", &AZ)?;
                az.args(["account", "get-access-token", "--query", "accessToken"])
                    .args(["--output", "tsv"]);
                match self.kind {
                    DatabaseKind::Sqlserver => {
                        az.args(["--resource", "https://database.windows.net/"])
                    }
                    _ => az.args(["--resource-type", "oss-rdbms"]),
                };
                tools::secret_from(az, "Azure").await?
            }
        };
        Ok(Some(secret))
    }

    async fn gateway(&self) -> Result<Option<(Gateway, Target)>> {
        let t = &self.target;
        if !needed(&Target {
            auth: Auth::Password,
            ..t.clone()
        }) {
            return Ok(None);
        }
        // Free again at once. If another program takes it first, the gateway
        // stops with an error.
        let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
        let mut target = Target {
            host: "127.0.0.1".into(),
            port,
            ssh: String::new(),
            aws_instance: String::new(),
            google_instance: String::new(),
            tunnel_to: t.host.clone(),
            ..t.clone()
        };
        let (command, name) = if !t.ssh.is_empty() {
            let mut ssh = tools::command("ssh", &SSH)?;
            let address = match t.ssh.contains(':') {
                true => format!("ssh://{}", t.ssh),
                false => t.ssh.clone(),
            };
            ssh.args(["-N", "-T", "-o", "BatchMode=yes"])
                .args(["-o", "ExitOnForwardFailure=yes", "-o", "ConnectTimeout=10"])
                .args(["-o", "ServerAliveInterval=15", "-o", "ControlPath=none"])
                .args(["-L", &format!("127.0.0.1:{port}:{}:{}", t.host, t.port)])
                .args(["--", &address]);
            let hint = format!(
                "The SSH tunnel (check that \"ssh {}\" works in the Terminal without a password)",
                t.ssh
            );
            (ssh, hint)
        } else if !t.aws_instance.is_empty() {
            if tools::find("session-manager-plugin").is_none() {
                return blocked(format!(
                    "AWS's Session Manager plugin is needed for this. {SESSION_MANAGER}"
                ));
            }
            let mut aws = self.aws()?;
            if let Ok(region) = aws_region(&t.host) {
                aws.args(["--region", region]);
            }
            let parameters = serde_json::json!({
                "host": [t.host],
                "portNumber": [t.port.to_string()],
                "localPortNumber": [port.to_string()],
            });
            aws.args(["ssm", "start-session", "--target", &t.aws_instance])
                .args([
                    "--document-name",
                    "AWS-StartPortForwardingSessionToRemoteHost",
                ])
                .args(["--parameters", &parameters.to_string()]);
            (aws, "AWS Session Manager".to_owned())
        } else {
            // The proxy encrypts and checks the server, so the last step on
            // this computer is plain.
            target.tls = false;
            target.ca_file = String::new();
            target.tunnel_to = String::new();
            let alloy = t.google_instance.starts_with("projects/");
            let mut proxy = match alloy {
                true => tools::command("alloydb-auth-proxy", &ALLOY_PROXY)?,
                false => tools::command("cloud-sql-proxy", &SQL_PROXY)?,
            };
            proxy.args(["--address", "127.0.0.1", "--port", &port.to_string()]);
            match (alloy, t.private_ip) {
                (true, false) => proxy.arg("--public-ip"),
                (false, true) => proxy.arg("--private-ip"),
                _ => &mut proxy,
            };
            if t.auth == Auth::Google {
                proxy.arg("--auto-iam-authn");
            }
            proxy.arg(&t.google_instance);
            (proxy, "Google's proxy".to_owned())
        };
        let gateway = Gateway::open(command, port, &self.copies, &name).await?;
        Ok(Some((gateway, target)))
    }

    async fn open(&self) -> Result<(Option<Gateway>, Box<dyn Connector>)> {
        let password = self.token().await?;
        let (gateway, target) = match self.gateway().await? {
            Some((gateway, target)) => (Some(gateway), target),
            None => (None, self.target.clone()),
        };
        let login = Login {
            password,
            token: self.login.token.clone(),
        };
        Ok((gateway, (self.make)(target, login)?))
    }
}

macro_rules! through {
    ($self:ident, $db:ident => $work:expr) => {{
        let (gateway, $db) = $self.open().await?;
        let mut result = $work.await;
        if let Some(gateway) = gateway {
            // The gateway often knows better why a connection was refused.
            if let Err(Error::Database(why)) = &mut result {
                let words = gateway.last_words();
                if !words.is_empty() {
                    *why = format!("{why} (The gateway said: {words})");
                }
            }
            gateway.close().await;
        }
        result
    }};
}

#[async_trait]
impl Connector for Reach {
    fn capabilities(&self) -> Capabilities {
        self.plain.capabilities()
    }
    fn check(&self, statement: &str) -> Result<Checked> {
        self.plain.check(statement)
    }
    async fn test(&self) -> Result<String> {
        through!(self, db => db.test())
    }
    async fn problems(&self) -> Result<Vec<Problem>> {
        through!(self, db => db.problems())
    }
    async fn pending(&self, bundle: Bundle) -> Result<Bundle> {
        through!(self, db => db.pending(bundle))
    }
    async fn back_up(&self, file: &Path) -> Result<BackedUp> {
        through!(self, db => db.back_up(file))
    }
    async fn restore(&self, backup: &BackedUp, file: &Path, name: &str) -> Result<String> {
        through!(self, db => db.restore(backup, file, name))
    }
    async fn erase_backup(&self, backup: &BackedUp) -> Result<()> {
        through!(self, db => db.erase_backup(backup))
    }
    async fn read_schema(&self) -> Result<Vec<Table>> {
        through!(self, db => db.read_schema())
    }
    async fn read_rows(&self, query: &Checked, limit: usize) -> Result<Rows> {
        through!(self, db => db.read_rows(query, limit))
    }
    async fn preview(&self, change: &Checked) -> Result<ChangeSet> {
        through!(self, db => db.preview(change))
    }
    async fn apply(&self, change: ApprovedChange, save_undo: SaveUndo) -> Result<()> {
        through!(self, db => db.apply(change, save_undo))
    }
    async fn undo(&self, applied: &ChangeSet) -> Result<()> {
        through!(self, db => db.undo(applied))
    }
    async fn real_state(&self, applied: &ChangeSet) -> Result<RealState> {
        through!(self, db => db.real_state(applied))
    }
    async fn remove_leftovers(&self) -> Result<()> {
        // SQL Server keeps its copies on the server, so it has to be reached.
        if self.kind == DatabaseKind::Sqlserver {
            return through!(self, db => db.remove_leftovers());
        }
        self.plain.remove_leftovers().await
    }
}

#[cfg(test)]
mod tests {
    use super::aws_region;

    #[test]
    fn reads_the_region_from_the_address() {
        let region = |host| aws_region(host).ok();
        assert_eq!(
            region("shop.abc.us-east-1.rds.amazonaws.com"),
            Some("us-east-1")
        );
        assert_eq!(
            region("c.cluster-abc.eu-west-3.docdb.amazonaws.com"),
            Some("eu-west-3")
        );
        assert_eq!(
            region("shop.abc.rds.cn-north-1.amazonaws.com.cn"),
            Some("cn-north-1")
        );
        assert_eq!(region("db.example.com"), None);
        assert_eq!(region("rds.amazonaws.com"), None);
    }
}
