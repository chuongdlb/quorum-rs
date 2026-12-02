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
    let d = b.join(format!("lockdir-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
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
