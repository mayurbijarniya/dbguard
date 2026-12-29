//! Runs a database server that exists only for one preview.
//!
//! On macOS and Linux it listens on a socket in a private folder. The drivers
//! cannot do that on Windows, so there it listens on a port that only this
//! computer can reach, and asks for a password that is made for this one copy.

use std::{
    collections::HashSet,
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Mutex,
    time::Duration,
};

use dbguard_core::{Error, Result};
use tempfile::TempDir;
use uuid::Uuid;

use crate::tools::program;

/// Names the folder with the server's socket, so a crash leaves a trace of it.
pub const SOCKET_NOTE: &str = "socket-folder";
const PID_FILE: &str = "server.pid";

/// Folders whose server this program is starting or running right now. Their
/// server deletes them when it ends. Cleaning them up from outside would take
/// the files away while it still starts, and it could then not end properly.
static IN_USE: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

fn in_use<T>(work: impl FnOnce(&mut HashSet<PathBuf>) -> T) -> T {
    let mut list = IN_USE.lock().unwrap_or_else(|p| p.into_inner());
    work(list.get_or_insert_default())
}

/// Makes the folder for one copy that gets a server.
pub fn copy_folder(copies: &Path) -> Result<TempDir> {
    std::fs::create_dir_all(copies)?;
    let folder = TempDir::with_prefix_in(crate::sqlite::COPY_PREFIX, copies)?;
    in_use(|list| list.insert(folder.path().to_owned()));
    Ok(folder)
}

pub fn is_in_use(folder: &Path) -> bool {
    in_use(|list| list.contains(folder))
}

/// Deletes the folders of a server that has ended. Whatever cannot be deleted
/// now is not in use any more, so the next cleaning tries it again.
pub fn delete_folders(folders: [Option<TempDir>; 2]) -> Result<()> {
    let mut result = Ok(());
    for folder in folders.into_iter().flatten() {
        let path = folder.path().to_owned();
        result = result.and(folder.close());
        in_use(|list| list.remove(&path));
    }
    Ok(result?)
}

/// Makes a short folder for the socket, because socket paths are limited to
/// about 100 characters. The note lets a later start delete it.
pub fn socket_folder(folder: &TempDir) -> Result<TempDir> {
    #[cfg(unix)]
    let socket = TempDir::with_prefix_in("dbguard-socket-", "/tmp")?;
    #[cfg(not(unix))]
    let socket = TempDir::with_prefix("dbguard-socket-")?;
    std::fs::write(
        folder.path().join(SOCKET_NOTE),
        socket.path().to_string_lossy().as_bytes(),
    )?;
    Ok(socket)
}

/// How to reach a server by its port. None when it listens on a socket.
#[derive(Clone)]
pub struct Port {
    pub number: u16,
    pub password: String,
}

/// What Windows needs. A test build can ask for it on other systems too.
pub fn needs_port() -> bool {
    cfg!(windows) || (cfg!(debug_assertions) && std::env::var_os("DBGUARD_USE_PORT").is_some())
}

impl Port {
    /// Free again at once. If another program takes it first, the server stops
    /// with an error.
    pub fn new() -> Result<Self> {
        let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        Ok(Self {
            number: free.local_addr()?.port(),
            password: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        })
    }

    fn answers(&self) -> bool {
        TcpStream::connect((Ipv4Addr::LOCALHOST, self.number)).is_ok()
    }
}

pub fn pid_file(folder: &TempDir) -> PathBuf {
    folder.path().join(PID_FILE)
}

pub struct Server {
    process: Child,
    folder: Option<TempDir>,
    socket: Option<TempDir>,
}

impl Server {
    /// Starts `command` and waits until `file` in the socket folder answers, or
    /// the port.
    pub fn start(
        mut command: Command,
        folder: TempDir,
        socket: TempDir,
        file: &str,
        port: Option<&Port>,
    ) -> Result<Self> {
        #[cfg(unix)]
        let path = socket.path().join(file);
        #[cfg(not(unix))]
        let _ = file;
        let process = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let mut server = Self {
            process,
            folder: Some(folder),
            socket: Some(socket),
        };
        for _ in 0..600 {
            if server.process.try_wait()?.is_some() {
                return Err(Error::Blocked(
                    "The preview server stopped while starting.".into(),
                ));
            }
            if let Some(port) = port {
                if port.answers() {
                    return Ok(server);
                }
            } else {
                #[cfg(unix)]
                if std::os::unix::net::UnixStream::connect(&path).is_ok() {
                    return Ok(server);
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Err(Error::Blocked(
            "The preview server did not start in time.".into(),
        ))
    }

    pub fn socket(&self, file: &str) -> PathBuf {
        self.socket
            .as_ref()
            .map_or(Path::new(""), TempDir::path)
            .join(file)
    }

    /// The folder with the server's files.
    pub fn folder(&self) -> &Path {
        self.folder.as_ref().map_or(Path::new(""), TempDir::path)
    }

    pub fn stop(mut self) -> Result<()> {
        self.shut_down();
        delete_folders([self.folder.take(), self.socket.take()])
    }

    /// The data is thrown away, so there is no need to stop gently.
    fn shut_down(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        if self.folder.is_some() {
            self.shut_down();
            let _ = delete_folders([self.folder.take(), self.socket.take()]);
        }
    }
}

/// How the process with this number was started. Empty if there is none.
pub fn command_line(pid: &str) -> String {
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return String::new();
    }
    let output = if cfg!(windows) {
        let ask = format!("(Get-CimInstance Win32_Process -Filter 'ProcessId={pid}').CommandLine");
        program("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", &ask])
            .output()
    } else {
        program("ps")
            .args(["-ww", "-o", "command=", "-p", pid])
            .output()
    };
    output.map_or_else(
        |_| String::new(),
        |o| String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

/// The programs that were started with this folder in their command.
fn started_in(folder: &Path) -> Vec<String> {
    let folder = folder.to_string_lossy();
    let output = if cfg!(windows) {
        let list = "Get-CimInstance Win32_Process | ForEach-Object \
                    { \"$($_.ProcessId) $($_.CommandLine)\" }";
        program("powershell")
            .args(["-NoProfile", "-NonInteractive", "-Command", list])
            .output()
    } else {
        program("ps")
            .args(["-axww", "-o", "pid=,command="])
            .output()
    };
    let Ok(output) = output else {
        return Vec::new();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| line.contains(&*folder))
        .filter_map(|line| line.split_whitespace().next())
        .filter(|pid| pid.bytes().all(|b| b.is_ascii_digit()))
        .map(str::to_owned)
        .collect()
}

/// Stops what outlived a crash: the server, and also the programs that fill its
/// folder before it starts. They have no file with their number, and MySQL's
/// never ends when the folder is gone. The folder's name is random, so no other
/// program has it in its command.
pub fn stop_leftover(folder: &Path) {
    // Again, because a script may have started its next step meanwhile.
    for _ in 0..10 {
        let left = started_in(folder);
        if left.is_empty() {
            return;
        }
        for pid in left {
            let _ = match cfg!(windows) {
                true => program("taskkill").args(["/F", "/PID", &pid]).output(),
                false => program("kill").args(["-9", &pid]).output(),
            };
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
