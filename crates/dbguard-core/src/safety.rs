//! Second copies of what must not be lost: how to undo each applied change,
//! and the list of databases. They live in their own folder and are locked, so
//! that a command such as `rm -rf` on either folder does not remove them.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Serialize, de::DeserializeOwned};

use crate::{Result, vault::Vault};

pub struct Safety {
    folder: PathBuf,
    locked: bool,
}

#[cfg(target_os = "macos")]
fn lock(path: &Path, locked: bool) -> io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let flags = if locked { libc::UF_IMMUTABLE } else { 0 };
    // SAFETY: `path` is a valid C string for the whole call.
    match unsafe { libc::chflags(path.as_ptr(), flags) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Elsewhere only an administrator can lock a file, so it is made read-only.
#[cfg(not(target_os = "macos"))]
fn lock(path: &Path, locked: bool) -> io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(locked);
    fs::set_permissions(path, permissions)
}

impl Safety {
    /// Tests leave the files unlocked, so that they can be cleaned up.
    pub fn new(folder: PathBuf, locked: bool) -> Self {
        Self { folder, locked }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Where a backup file is kept. It is sealed like everything else here.
    pub fn backup_file(&self, id: &str) -> PathBuf {
        self.folder.join("backups").join(format!("{id}.backup"))
    }

    /// Makes the folder for backups, and deletes what a crash left unsealed.
    pub fn open_backups(&self) -> Result<()> {
        let folder = self.folder.join("backups");
        private_folder(&folder)?;
        for file in fs::read_dir(folder)?.flatten() {
            if file.path().extension().is_some_and(|e| e == "part") {
                self.delete(&file.path())?;
            }
        }
        Ok(())
    }

    /// Protects a finished backup file from being deleted by a command.
    pub fn keep(&self, path: &Path) -> Result<()> {
        if self.locked {
            lock(path, true)?;
        }
        Ok(())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.folder.join(format!("{name}.sealed"))
    }

    pub fn save<T: Serialize>(&self, vault: &Vault, name: &str, value: &T) -> Result<()> {
        private_folder(&self.folder)?;
        let sealed = vault.seal(name, value)?;
        // A new file takes the old one's place in one step, so a crash never
        // leaves half a file.
        let new = self.folder.join(format!("{name}.new"));
        self.delete(&new)?;
        let mut file = fs::File::create(&new)?;
        io::Write::write_all(&mut file, &sealed)?;
        file.sync_all()?;
        drop(file); // Windows does not rename an open one
        let path = self.path(name);
        if path.exists() {
            lock(&path, false)?;
        }
        fs::rename(&new, &path)?;
        if self.locked {
            lock(&path, true)?;
        }
        Ok(())
    }

    /// `Ok(None)` when there is no such file, or it cannot be read.
    pub fn load<T: DeserializeOwned>(&self, vault: &Vault, name: &str) -> Option<T> {
        vault.open_sealed(name, &fs::read(self.path(name)).ok()?)
    }

    pub fn remove(&self, name: &str) -> Result<()> {
        self.delete(&self.path(name))
    }

    pub fn delete(&self, path: &Path) -> Result<()> {
        if path.exists() {
            lock(path, false)?;
            fs::remove_file(path)?;
        }
        Ok(())
    }

    /// The names of all saved files.
    pub fn names(&self) -> Vec<String> {
        let Ok(files) = fs::read_dir(&self.folder) else {
            return Vec::new();
        };
        files
            .flatten()
            .filter_map(|f| {
                let name = f.file_name().into_string().ok()?;
                name.strip_suffix(".sealed").map(str::to_owned)
            })
            .collect()
    }
}

/// Makes a folder that only this user can open.
pub fn private_folder(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}
