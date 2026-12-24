//! Waiting for the disk. A debug build counts these calls for the tests, and
//! can make one of them fail.
use std::{fs::File, io, os::fd::AsRawFd};

/// Wait until the file is on the disk, with its size and its times.
pub fn sync_file(file: &File) -> io::Result<()> {
    #[cfg(debug_assertions)]
    count("file")?;
    file.sync_all()
}
/// Wait until the bytes of a file are on the disk.
pub fn sync_data(file: &File) -> io::Result<()> {
    #[cfg(debug_assertions)]
    count("data")?;
    file.sync_data()
}
/// Wait until everything on the filesystem that `file` is on is on the disk,
/// also what other programs wrote there.
pub fn sync_filesystem(file: &File) -> io::Result<()> {
    #[cfg(debug_assertions)]
    count("filesystem")?;
    // SAFETY: the descriptor is live, and syncfs takes nothing else.
    super::cv(unsafe { libc::syncfs(file.as_raw_fd()) }).map(|_| ())
}

/// `SAQTA_TEST_COUNT_SYNCS` names a file that gets a line for each call.
/// `SAQTA_TEST_FAIL_SYNC` is the number of the call that fails.
#[cfg(debug_assertions)]
fn count(what: &str) -> io::Result<()> {
    use std::{
        io::Write,
        sync::atomic::{AtomicU64, Ordering},
    };
    static CALLS: AtomicU64 = AtomicU64::new(0);
    let call = CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    if let Some(path) = std::env::var_os("SAQTA_TEST_COUNT_SYNCS") {
        let mut log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(log, "{what}")?;
    }
    let failing = std::env::var("SAQTA_TEST_FAIL_SYNC").ok();
    if failing.and_then(|n| n.parse().ok()) == Some(call) {
        // A test tells what was written before from what was written after by
        // the time of a file, which moves in steps of up to 10 ms.
        std::thread::sleep(std::time::Duration::from_millis(20));
        return Err(io::Error::from_raw_os_error(libc::EIO));
    }
    Ok(())
}
