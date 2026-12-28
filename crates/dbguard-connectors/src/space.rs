//! A full disk harms the whole computer, so DBGuard looks before it copies.

use std::{
    path::Path,
    sync::atomic::{AtomicI64, Ordering},
};

use dbguard_core::{Error, Result};

const MB: u64 = 1024 * 1024;
const GB: i64 = 1024 * 1024 * 1024;

/// The largest database that is copied, in GB.
static LARGEST: AtomicI64 = AtomicI64::new(1);

pub fn set_largest_copy(gb: u32) {
    LARGEST.store(i64::from(gb.max(1)), Ordering::Relaxed);
}

/// Whether a database with this many bytes may be copied.
pub fn fits(size: i64) -> bool {
    size <= LARGEST.load(Ordering::Relaxed) * GB
}

/// `what` is such as "This database is".
pub fn too_big(what: &str, size: i64) -> Error {
    Error::Blocked(format!(
        "{what} {} MB. Copies are limited to {} GB. You can raise that in DBGuard's settings.",
        size / 1024 / 1024,
        LARGEST.load(Ordering::Relaxed)
    ))
}
/// Stays free in any case.
const REST: u64 = 300 * MB;

/// Free bytes on the disk of `folder`, which does not have to exist yet.
#[cfg(unix)]
fn free(folder: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let folder = folder.ancestors().find(|f| f.exists())?;
    let folder = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    let mut found = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `folder` is a valid C string, and `found` is only read if the
    // call says that it was filled.
    unsafe {
        if libc::statvfs(folder.as_ptr(), found.as_mut_ptr()) != 0 {
            return None;
        }
        let found = found.assume_init();
        // The first number has 32 bits on a Mac and 64 on Linux.
        #[allow(clippy::useless_conversion)]
        Some(u64::from(found.f_bavail) * found.f_frsize)
    }
}

#[cfg(windows)]
fn free(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let folder = folder.ancestors().find(|f| f.exists())?;
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut found = 0;
    // SAFETY: `folder` ends with a zero, `found` lives for the whole call, and
    // the two other answers are not asked for.
    let worked = unsafe {
        windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            folder.as_ptr(),
            &mut found,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (worked != 0).then_some(found)
}

/// `size` is that of the database, and `times` how often it is written down.
pub fn check(folder: &Path, size: u64, times: u64) -> Result<()> {
    match free(folder) {
        Some(free) => enough(free, size, times),
        None => Ok(()), // the copy itself then says what is wrong
    }
}

fn enough(free: u64, size: u64, times: u64) -> Result<()> {
    let needed = size * times + REST;
    if free < needed {
        return Err(Error::Blocked(format!(
            "This computer has {} MB of free space, and a private copy of this database needs {} MB. \
             Free some space and try again. Nothing was changed.",
            free / MB,
            needed / MB
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_up_to_the_chosen_size() {
        assert!(fits(GB) && !fits(GB + 1));
        let why = too_big("This database is", 2 * GB).to_string();
        assert!(why.contains("2048 MB") && why.contains("1 GB"), "{why}");
    }

    #[test]
    fn keeps_some_space_free() {
        assert!(enough(1000 * MB, 200 * MB, 3).is_ok());
        let full = enough(899 * MB, 200 * MB, 3).unwrap_err().to_string();
        assert!(full.contains("899 MB") && full.contains("900 MB"), "{full}");
        assert!(free(Path::new("/no/such/folder")).unwrap() > 0);
    }
}
