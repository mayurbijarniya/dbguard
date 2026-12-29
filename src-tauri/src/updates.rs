//! Tells the user about a newer version. DBGuard never installs one by itself.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime},
};

use dbguard_connectors::updates::{NEWEST, is_newer, newest};
use dbguard_core::engine::Engine;
use tauri::{AppHandle, Emitter, Manager};

use crate::{
    DAY, HOUR,
    commands::{Reply, open_outside},
};

const MINE: &str = env!("CARGO_PKG_VERSION");

/// The newer version that was found, if any.
#[derive(Default)]
pub struct Newer(Mutex<Option<String>>);

impl Newer {
    pub fn get(&self) -> Option<String> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

async fn look(app: &AppHandle) -> dbguard_core::Result<Option<String>> {
    let found = newest(NEWEST).await?;
    let found = is_newer(&found, MINE).then_some(found);
    let newer = app.state::<Newer>();
    *newer.0.lock().unwrap_or_else(|e| e.into_inner()) = found.clone();
    Ok(found)
}

/// Looks soon after the start and then once a day, if the user wants that.
pub fn keep_looking(app: AppHandle, engine: Arc<Engine>) {
    tauri::async_runtime::spawn(async move {
        // The network is often not there yet right after login.
        tokio::time::sleep(Duration::from_secs(20)).await;
        // By the clock, because a sleeping computer does not count the hours.
        let mut last: Option<SystemTime> = None;
        loop {
            let due = last.is_none_or(|t| t.elapsed().is_ok_and(|e| e > DAY));
            if due && engine.settings().is_ok_and(|s| s.check_updates) {
                // Being offline is normal, so nobody is told.
                if let Ok(found) = look(&app).await {
                    last = Some(SystemTime::now());
                    if found.is_some() {
                        let _ = app.emit("changed", "");
                    }
                }
            }
            tokio::time::sleep(HOUR).await;
        }
    });
}

#[tauri::command]
pub async fn check_updates(app: AppHandle) -> Reply<Option<String>> {
    look(&app).await.map_err(|e| e.to_string())
}

/// Where this AppImage lies. The new file has to take its place.
pub fn app_image() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").map(PathBuf::from)
}

/// The installer for this computer. The address is built in, and never comes from
/// the network. Which package a Linux system takes is not known here, so the
/// website shows them all.
fn download() -> String {
    let chip = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        _ => "x64",
    };
    let file = match std::env::consts::OS {
        "macos" => format!("DBGuard-mac-{chip}.dmg"),
        "windows" => "DBGuard-windows-x64-setup.exe".into(),
        _ if app_image().is_some() => format!("DBGuard-linux-{chip}.AppImage"),
        _ => return "https://dbguard.mayur.app/#download".into(),
    };
    format!("{NEWEST}/download/{file}")
}

#[tauri::command]
pub fn download_update(app: AppHandle) -> Reply<()> {
    open_outside(&app, &download())
}
