//! Finds and runs programs such as `aws`. An app opened from the Finder gets a
//! very short `PATH`, so the usual folders are added.

use std::{
    ffi::{OsStr, OsString},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};

use dbguard_core::{Error, Result};
use tokio::process::Command;

/// How to get a program: a command for macOS, for Linux with `apt` or `snap`,
/// and for Windows, or a page that explains it.
pub struct Install(pub [&'static str; 3]);

impl std::fmt::Display for Install {
    /// `Problem` in the core takes the command out of this sentence again.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [mac, linux, windows] = self.0;
        let how = match std::env::consts::OS {
            "macos" => mac,
            "windows" => windows,
            _ => linux,
        };
        match how.starts_with("https://") {
            true => write!(f, "Install it from {how}"),
            false => write!(f, "Install it with: {how}"),
        }
    }
}

/// Without this, every program would flash a black window on Windows.
#[cfg(windows)]
const NO_WINDOW: u32 = 0x0800_0000;

pub fn program(path: impl AsRef<OsStr>) -> std::process::Command {
    #[allow(unused_mut)]
    let mut command = std::process::Command::new(path);
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut command, NO_WINDOW);
    dbguard_core::outside::clean(&mut command);
    command
}

/// Where installers on Windows put a program, such as
/// `C:\\Program Files\\MySQL\\MySQL Server 8.4\\bin`. The newest comes first.
pub fn windows_folders(maker: &str) -> Vec<PathBuf> {
    let Some(root) = std::env::var_os("ProgramFiles").map(PathBuf::from) else {
        return Vec::new();
    };
    let inside = |folder: PathBuf| {
        let list = std::fs::read_dir(folder).into_iter().flatten().flatten();
        list.map(|e| e.path()).filter(|p| p.is_dir())
    };
    let ours = inside(root).filter(|p| {
        p.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with(maker))
    });
    let mut found = Vec::new();
    for one in ours {
        for two in inside(one.clone()) {
            found.extend(inside(two.clone()).map(|three| three.join("bin")));
            found.push(two.join("bin"));
        }
        found.push(one.join("bin"));
    }
    found.sort();
    found.reverse();
    found
}

fn folders() -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|path| std::env::split_paths(&path).collect())
        .unwrap_or_default();
    for folder in [
        "/opt/homebrew/bin",
        "/usr/local/bin",
        "/opt/homebrew/share/google-cloud-sdk/bin",
        "/usr/local/share/google-cloud-sdk/bin",
        "/usr/local/sessionmanagerplugin/bin",
        "/usr/bin",
        "/bin",
    ] {
        folders.push(folder.into());
    }
    if let Some(home) = std::env::home_dir() {
        folders.extend([
            home.join("google-cloud-sdk/bin"),
            home.join(".local/bin"),
            home.join("bin"),
        ]);
    }
    folders
}

fn search_path() -> OsString {
    std::env::join_paths(folders()).unwrap_or_default()
}

pub fn find(name: &str) -> Option<PathBuf> {
    folders()
        .into_iter()
        .flat_map(|f| {
            // `gcloud` and `az` are scripts on Windows.
            let script = cfg!(windows).then(|| f.join(format!("{name}.cmd")));
            [
                Some(f.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))),
                script,
            ]
        })
        .flatten()
        .find(|p| p.is_file())
}

/// The program, ready for arguments.
pub fn command(name: &str, install: &Install) -> Result<Command> {
    let path = find(name).ok_or_else(|| {
        Error::Blocked(format!("The program {name} is needed for this. {install}"))
    })?;
    let mut command = Command::from(program(path));
    // These programs start others, which they look up themselves.
    command
        .env("PATH", search_path())
        .stdin(Stdio::null())
        .kill_on_drop(true);
    Ok(command)
}

/// The last lines that a program wrote, short enough to show.
pub fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let end = lines[lines.len().saturating_sub(3)..].join(" ");
    end.chars().take(400).collect()
}

/// Runs a program and returns its output, which is a secret. An error holds
/// only what the program wrote about its problem.
pub async fn secret_from(mut command: Command, what: &str) -> Result<String> {
    let work = command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let output = tokio::time::timeout(Duration::from_secs(40), work.output())
        .await
        .map_err(|_| Error::Blocked(format!("{what} took too long to answer.")))??;
    let secret = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if !output.status.success() || secret.is_empty() {
        let why = last_lines(&String::from_utf8_lossy(&output.stderr));
        return Err(Error::Blocked(format!(
            "{what} did not give a login. {why}"
        )));
    }
    Ok(secret)
}
