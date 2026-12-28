//! The LevelDB `LOCK` file is locked exactly once, with flock like goleveldb does. LevelDB's own
//! fcntl lock on the same file must not be taken: on CIFS without `nobrl` (Azure Files) both
//! locks become server side byte-range locks and the fcntl one is refused (EACCES), so the
//! database could not be opened. Set `QUORUM_LOCK_TEST_DIR` to a directory on such a mount to
//! run the test there; it uses a temporary directory otherwise.

use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::{Closer, KeyValueReader, KeyValueWriter};

fn base() -> std::path::PathBuf {
    let b = match std::env::var("QUORUM_LOCK_TEST_DIR") {
        Ok(d) if !d.is_empty() => std::path::PathBuf::from(d),
        _ => std::env::temp_dir(),
    };
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let d = b.join(format!("lockdir-{}-{}", std::process::id(), COUNTER.fetch_add(1, std::sync::atomic::Ordering::SeqCst)));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn open_write_reopen_and_refuse_a_second_open() {
    let dir = base();
    let path = dir.join("chaindata");
    let db = LevelDb::new(&path, 16, 16, "", false).unwrap_or_else(|e| panic!("open {}: {e}", path.display()));
    db.put(b"k", b"v").unwrap();
    // a second open of the same directory in this process is refused, not blocked
    let second = LevelDb::new(&path, 16, 16, "", false);
    assert!(second.is_err(), "a second open of a locked database succeeded");
    println!("second open: {}", second.err().unwrap());
    assert_eq!(db.get(b"k").unwrap(), b"v");
    db.close().unwrap();
    // the lock is released by close: reopen sees the data
    let db = LevelDb::new(&path, 16, 16, "", false).unwrap();
    assert_eq!(db.get(b"k").unwrap(), b"v");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn read_only_open_does_not_create_and_excludes_a_second_open() {
    let dir = base();
    let path = dir.join("chaindata");
    // goleveldb OpenFile(path, readOnly) on a missing directory: "stat <path>: no such file or directory"
    let e = LevelDb::new(&path, 16, 16, "", true).err().expect("read only open of a missing database succeeded");
    assert!(e.to_string().starts_with("stat ") && e.to_string().contains("no such file or directory"), "{e}");
    assert!(!path.exists(), "a read only open created the database directory");

    let db = LevelDb::new(&path, 16, 16, "", false).unwrap();
    db.put(b"k", b"v").unwrap();
    db.close().unwrap();

    // a read only open recovers the database like any other open (it writes the directory), so it
    // is exclusive as well: neither a second read only open nor a writer may run beside it
    let ro = LevelDb::new(&path, 16, 16, "", true).unwrap();
    assert_eq!(ro.get(b"k").unwrap(), b"v");
    assert!(ro.put(b"x", b"y").is_err());
    assert!(LevelDb::new(&path, 16, 16, "", true).is_err(), "two read only opens of one database");
    assert!(LevelDb::new(&path, 16, 16, "", false).is_err(), "a writer beside a read only open");
    ro.close().unwrap();
    assert!(ro.close().is_err(), "double close");
    // released by close, also after the failed attempts above
    let db = LevelDb::new(&path, 16, 16, "", false).unwrap();
    assert_eq!(db.get(b"k").unwrap(), b"v");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// A child forked while the database is open inherits the LOCK descriptor; an `flock` lock
/// belongs to the open file description, so the lock outlives the parent closing the database
/// until the child execs (all descriptors are close-on-exec) or exits. A concurrent process
/// spawn in another thread must not make the next open fail with EWOULDBLOCK: the open waits
/// for the unexeced child's inherited copy and then succeeds.
#[cfg(target_os = "linux")]
#[test]
fn open_waits_for_lock_inherited_by_an_unexeced_child() {
    let dir = base();
    let path = dir.join("chaindata");
    let db = LevelDb::new(&path, 16, 16, "", false).unwrap();
    db.put(b"k", b"v").unwrap();
    let pid = unsafe { libc::fork() };
    assert!(pid >= 0, "fork failed");
    if pid == 0 {
        unsafe {
            libc::usleep(300_000);
            libc::_exit(0);
        }
    }
    db.close().unwrap();
    let started = std::time::Instant::now();
    let db = match LevelDb::new(&path, 16, 16, "", false) {
        Ok(db) => db,
        Err(e) => {
            unsafe {
                libc::kill(pid, libc::SIGKILL);
                libc::waitpid(pid, std::ptr::null_mut(), 0);
            }
            panic!("open failed while only an unexeced child held the inherited lock: {e}");
        }
    };
    let waited = started.elapsed();
    let mut status = 0;
    unsafe {
        libc::waitpid(pid, &mut status, 0);
    }
    assert!(waited >= std::time::Duration::from_millis(100), "the open did not wait for the child ({waited:?})");
    assert_eq!(db.get(b"k").unwrap(), b"v");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

/// Genuine contention is still refused without waiting: another live handle of this process
/// (and a child that has exec'd and holds the lock itself) fail immediately.
#[cfg(target_os = "linux")]
#[test]
fn live_lock_holders_are_refused_immediately() {
    let dir = base();
    let path = dir.join("chaindata");
    let db = LevelDb::new(&path, 16, 16, "", false).unwrap();
    let started = std::time::Instant::now();
    assert!(LevelDb::new(&path, 16, 16, "", false).is_err(), "a second open of a live handle succeeded");
    assert!(started.elapsed() < std::time::Duration::from_millis(500), "a live handle was waited for: {:?}", started.elapsed());
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
