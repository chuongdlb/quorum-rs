//! Opens a LevelDB directory or a freezer directory, prints `ready` and keeps it open for the
//! given number of seconds (0: close at once). A failed open prints `error: ...` and exits 1.
//! Used by the CIFS acceptance rig with the Go oracle's `hold` / `fhold` commands to check that
//! Go and Rust processes exclude each other on the same and on a second mount of a share.
//!
//!   lockprobe leveldb <dir> <secs>      lockprobe freezer <dir> <secs>
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::rawdb::Freezer;
use quorum_ethdb::{Closer, KeyValueReader, KeyValueWriter};

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (kind, dir, secs) = (a[1].as_str(), a[2].as_str(), a[3].parse::<u64>().unwrap());
    match kind {
        "leveldb" => match LevelDb::new(dir, 16, 16, "", false) {
            Ok(db) => {
                db.put(b"probe", b"1").and_then(|_| db.get(b"probe").map(|_| ())).expect("write");
                println!("ready");
                std::thread::sleep(std::time::Duration::from_secs(secs));
                db.close().unwrap();
            }
            Err(e) => {
                println!("error: {e}");
                std::process::exit(1);
            }
        },
        "freezer" => match Freezer::new(dir, "", false) {
            Ok(f) => {
                println!("ready");
                std::thread::sleep(std::time::Duration::from_secs(secs));
                f.close().unwrap();
            }
            Err(e) => {
                println!("error: {e}");
                std::process::exit(1);
            }
        },
        _ => panic!("kind"),
    }
}
