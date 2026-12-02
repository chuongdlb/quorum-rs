//! `fileutil.Flock` of prometheus/tsdb as used for the instance directory lock: a non-blocking
//! exclusive `flock(2)` on the `LOCK` file (opened `O_RDWR|O_CREATE`, mode 0666).

use std::fs::{File, OpenOptions};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::path::Path;

/// The lock is released when the returned file is dropped (or explicitly unlocked).
pub fn flock(path: &Path) -> std::io::Result<File> {
    let f = OpenOptions::new().read(true).write(true).create(true).mode(0o666).open(path)?;
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(f)
}

/// Go `Releaser.Release`: unlocks and closes the file.
pub fn release(f: File) -> std::io::Result<()> {
    let rc = unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_UN) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}
