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
