//! Memory and disk while something runs. Only macOS tells how much memory a
//! process really uses in the way Activity Monitor shows it, so memory is
//! measured there and left out elsewhere.

use std::{fs, path::Path};

/// The memory of a process and of everything it started, in bytes.
#[cfg(target_os = "macos")]
pub fn memory(process: u32) -> Option<u64> {
    let mut total = 0;
    let mut next = vec![process as libc::c_int];
    while let Some(process) = next.pop() {
        let mut found = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: `found` has the layout that this number asks for.
        let done = unsafe {
            libc::proc_pid_rusage(process, libc::RUSAGE_INFO_V4, found.as_mut_ptr().cast())
        };
        if done == 0 {
            // SAFETY: the call filled it.
            total += unsafe { found.assume_init() }.ri_phys_footprint;
        }
        let mut children = [0 as libc::c_int; 512];
        let size = std::mem::size_of_val(&children) as libc::c_int;
        // SAFETY: the list lives for the whole call and `size` is its length.
        let count =
            unsafe { libc::proc_listchildpids(process, children.as_mut_ptr().cast(), size) };
        next.extend(
            children
                .iter()
                .take(count.max(0) as usize)
                .filter(|&&c| c > 0),
        );
    }
    Some(total)
}

#[cfg(not(target_os = "macos"))]
pub fn memory(_: u32) -> Option<u64> {
    None
}

/// The bytes that the files in a folder take on the disk right now.
pub fn disk(folder: &Path) -> u64 {
    let Ok(files) = fs::read_dir(folder) else {
        return 0;
    };
    files
        .flatten()
        .map(|file| match file.metadata() {
            Ok(m) if m.is_dir() => disk(&file.path()),
            #[cfg(unix)]
            Ok(m) => std::os::unix::fs::MetadataExt::blocks(&m) * 512,
            #[cfg(not(unix))]
            Ok(m) => m.len(),
            Err(_) => 0,
        })
        .sum()
}

/// Makes the system forget a file that it keeps in memory, so that the next
/// read comes from the disk. Says whether that worked.
#[cfg(target_os = "macos")]
pub fn forget(file: &Path) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    let file = fs::File::open(file)?;
    file.sync_all()?;
    let length = file.metadata()?.len() as usize;
    // SAFETY: the map is only read, stays inside the file, and ends below.
    unsafe {
        let map = libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        );
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error());
        }
        libc::msync(map, length, libc::MS_SYNC | libc::MS_INVALIDATE);
        let pages = length.div_ceil(libc::sysconf(libc::_SC_PAGESIZE) as usize);
        let mut kept = vec![0_i8; pages];
        libc::mincore(map, length, kept.as_mut_ptr());
        libc::munmap(map, length);
        let left = kept.iter().filter(|&&page| page & 1 != 0).count();
        Ok(left * 100 < pages * 5)
    }
}

#[cfg(not(target_os = "macos"))]
pub fn forget(_: &Path) -> std::io::Result<bool> {
    Ok(false)
}
