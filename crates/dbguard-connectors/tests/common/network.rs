//! Servers, ports and certificates for tests.

use std::{
    fs,
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command},
    time::Duration,
};

pub struct Running(pub Child);
impl Drop for Running {
    fn drop(&mut self) {
        // A killed PostgreSQL leaves shared memory behind, of which macOS has
        // only 32 pieces. Asked like this, it cleans up first.
        // SAFETY: only sends a signal to our own child, not waited for yet.
        #[cfg(unix)]
        unsafe {
            libc::kill(self.0.id() as i32, libc::SIGQUIT);
        }
        #[cfg(not(unix))]
        let _ = self.0.kill();
        for _ in 0..500 {
            if !matches!(self.0.try_wait(), Ok(None)) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The folder of a database program, from Homebrew, a Linux package or `PATH`.
pub fn folder_of(program: &str) -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let brew = |name| format!("/opt/homebrew/opt/{name}/bin").into();
    let mut folders: Vec<PathBuf> = ["postgresql@18", "mysql", "mariadb"].map(brew).into();
    folders.extend((14..=30).map(|v| format!("/usr/lib/postgresql/{v}/bin").into()));
    folders.extend(std::env::split_paths(&path));
    folders.push("/usr/sbin".into());
    let found = folders.into_iter().find(|f| f.join(program).exists());
    found.unwrap_or_else(|| panic!("{program} is needed for this test"))
}

pub fn run(program: impl AsRef<std::ffi::OsStr>, args: &[&str], folder: &Path) {
    let output = Command::new(program)
        .args(args)
        .current_dir(folder)
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{args:?}: {error}");
}

pub fn wait_for(port: u16) {
    for _ in 0..100 {
        if TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("nothing listens on {port}");
}

/// Makes `{name}.pem` and `{name}.key`, signed by the folder's own `ca.pem`.
pub fn certificate(folder: &Path, name: &str, names: &str) {
    let openssl = |args: &str| run("openssl", &args.split(' ').collect::<Vec<_>>(), folder);
    if !folder.join("ca.pem").exists() {
        openssl(
            "req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.pem -subj /CN=TestCA -days 2",
        );
    }
    openssl(&format!(
        "req -newkey rsa:2048 -nodes -keyout {name}.key -out {name}.csr -subj /CN={name}"
    ));
    fs::write(folder.join("names"), format!("subjectAltName={names}")).unwrap();
    openssl(&format!(
        "x509 -req -in {name}.csr -CA ca.pem -CAkey ca.key -CAcreateserial -out {name}.pem \
         -days 2 -extfile names"
    ));
    let key = folder.join(format!("{name}.key"));
    only_mine(&key);
}

/// Servers refuse a key that others can read.
pub fn only_mine(file: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(file, fs::Permissions::from_mode(0o600)).unwrap();
    }
    #[cfg(not(unix))]
    let _ = file;
}
