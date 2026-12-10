//! The `<namespace>disk/*` and `<namespace>ancient/*` metrics of the chain database (Go `leveldb.meter`, `freezerTable`).
//! Own test binary: it switches the process wide metrics on.

use std::time::{Duration, Instant};

use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::rawdb::*;
use quorum_ethdb::*;
use quorum_metrics::{get_or_register_gauge, get_or_register_meter};

fn tempdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("quorum-ethdb-mx-{}-{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn iostats_property_counts_file_traffic() {
    let d = tempdir("io");
    let db = LevelDb::new(&d, 16, 16, "", false).unwrap();
    let parse = |s: String| -> (f64, f64) {
        let r = s.split(' ').next().unwrap().strip_prefix("Read(MB):").unwrap().parse().unwrap();
        let w = s.split(' ').nth(1).unwrap().strip_prefix("Write(MB):").unwrap().parse().unwrap();
        (r, w)
    };
    let (_, w0) = parse(db.stat("leveldb.iostats").unwrap());
    for i in 0..20000u32 {
        db.put(&i.to_be_bytes(), &[7u8; 200]).unwrap();
    }
    db.compact(&[], &[]).unwrap();
    for i in (0..20000u32).step_by(7) {
        db.get(&i.to_be_bytes()).unwrap();
    }
    let (r1, w1) = parse(db.stat("leveldb.iostats").unwrap());
    assert!(w1 - w0 > 3.0, "written {w1} MB after {w0} MB");
    assert!(r1 > 0.1, "read {r1} MB");
    db.close().unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn registered_metrics_follow_the_database_and_the_freezer() {
    quorum_metrics::set_enabled(true);
    let d = tempdir("reg");
    let ns = "test/mx/";
    let db = LevelDb::new_custom(&d.join("db"), ns, |_| {}).unwrap();
    for i in 0..20000u32 {
        db.put(&i.to_be_bytes(), &[7u8; 200]).unwrap();
    }
    db.compact(&[], &[]).unwrap();

    let fr = Freezer::new(d.join("ancient"), ns, false).unwrap();
    let before = get_or_register_gauge("test/mx/ancient/size", None).value();
    assert!(before > 0, "ancient/size after open: {before}");
    fr.append_ancient(0, &[7u8; 32], b"header", b"body", b"receipts", b"td").unwrap();
    let after = get_or_register_gauge("test/mx/ancient/size", None).value();
    assert!(after > before, "ancient/size {before} -> {after}");
    assert!(get_or_register_meter("test/mx/ancient/write", None).count() > 0);

    // the 3 s meter loop of the database
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let size = get_or_register_gauge("test/mx/disk/size", None).value();
        let wr = get_or_register_meter("test/mx/disk/write", None).count();
        if size > 100_000 && wr > 1_000_000 {
            break;
        }
        assert!(Instant::now() < deadline, "disk/size {size} disk/write {wr} after 10 s");
        std::thread::sleep(Duration::from_millis(200));
    }
    db.close().unwrap();
    fr.close().unwrap();
}
