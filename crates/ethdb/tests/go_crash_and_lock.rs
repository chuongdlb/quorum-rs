//! Interop of the failure paths with Go: freezer table repair after an unclean shutdown
//! (torn/missing index and data files) must leave exactly the files and items Go leaves, and the
//! database / freezer directory locks must exclude Go and Rust from each other.

mod common;

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;

use common::*;
use quorum_ethdb::leveldb::LevelDb;
use quorum_ethdb::rawdb::{Freezer, FreezerMetrics, FreezerTable};
use quorum_ethdb::Closer;
use tiny_keccak::Keccak;

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        std::fs::copy(e.path(), to.join(e.file_name())).unwrap();
    }
}

fn rust_repair(dir: &Path, name: &str, no_comp: bool, max: u32) -> String {
    match FreezerTable::new_custom(dir, name, Arc::new(FreezerMetrics::default()), max, no_comp) {
        Err(e) => format!("error: {e}"),
        Ok(t) => {
            let mut h = Keccak::v256();
            let items = t.items();
            for i in 0..items {
                match t.retrieve(i) {
                    Ok(v) => write_kv(&mut h, i.to_string().as_bytes(), &v),
                    Err(e) => return format!("{items} retrieve error: {e}"),
                }
            }
            t.close().unwrap();
            format!("{items} {}", finish(h))
        }
    }
}

type Mutation = (&'static str, Box<dyn Fn(&Path, &str, bool)>);

fn idx_ext(no_comp: bool) -> &'static str {
    if no_comp {
        "ridx"
    } else {
        "cidx"
    }
}

fn files_of(dir: &Path, name: &str, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            let f = p.file_name().unwrap().to_string_lossy().to_string();
            f.starts_with(&format!("{name}.")) && f.ends_with(&format!(".{ext}"))
        })
        .collect();
    v.sort();
    v
}

fn shrink(p: &Path, by: u64) {
    let f = std::fs::OpenOptions::new().write(true).open(p).unwrap();
    let len = f.metadata().unwrap().len();
    f.set_len(len.saturating_sub(by)).unwrap();
}

fn mutations() -> Vec<Mutation> {
    let mut m: Vec<Mutation> = vec![];
    // index file torn in the middle of an entry (6 byte entries)
    for by in [1u64, 2, 5, 6, 7, 11, 12, 13, 60, 600] {
        m.push((
            Box::leak(format!("index shortened by {by}").into_boxed_str()),
            Box::new(move |d, n, nc| shrink(&d.join(format!("{n}.{}", idx_ext(nc))), by)),
        ));
    }
    // head data file lost its tail
    for by in [1u64, 3, 40, 100000] {
        m.push((
            Box::leak(format!("head data shortened by {by}").into_boxed_str()),
            Box::new(move |d, n, nc| {
                let _ = nc;
                let files = files_of(d, n, if nc { "rdat" } else { "cdat" });
                shrink(files.last().unwrap(), by)
            }),
        ));
    }
    // garbage appended to the head data file (index never got the entry)
    m.push((
        "garbage after head data",
        Box::new(|d, n, nc| {
            use std::io::Write;
            let files = files_of(d, n, if nc { "rdat" } else { "cdat" });
            let mut f = std::fs::OpenOptions::new().append(true).open(files.last().unwrap()).unwrap();
            f.write_all(&[0xab; 77]).unwrap();
        }),
    ));
    // the head data file was never created / was removed
    m.push((
        "head data file removed",
        Box::new(|d, n, nc| {
            let files = files_of(d, n, if nc { "rdat" } else { "cdat" });
            std::fs::remove_file(files.last().unwrap()).unwrap();
        }),
    ));
    // index grew past the data (crash between index sync and data sync)
    m.push((
        "index with an extra dangling entry",
        Box::new(|d, n, nc| {
            use std::io::Write;
            let p = d.join(format!("{n}.{}", idx_ext(nc)));
            let mut f = std::fs::OpenOptions::new().append(true).open(p).unwrap();
            f.write_all(&[0, 0, 0, 0, 0xff, 0xff]).unwrap();
        }),
    ));
    // index lost entirely
    m.push(("index removed", Box::new(|d, n, nc| std::fs::remove_file(d.join(format!("{n}.{}", idx_ext(nc)))).unwrap())));
    // index emptied
    m.push(("index emptied", Box::new(|d, n, nc| std::fs::File::create(d.join(format!("{n}.{}", idx_ext(nc)))).unwrap().set_len(0).unwrap())));
    // a data file in the middle is missing
    m.push((
        "middle data file removed",
        Box::new(|d, n, nc| {
            let files = files_of(d, n, if nc { "rdat" } else { "cdat" });
            std::fs::remove_file(&files[files.len() / 2]).unwrap();
        }),
    ));
    m
}

#[test]
fn freezer_table_repair_matches_go() {
    // (name, noCompression, maxFileSize, items)
    for (name, no_comp, max, n) in [("bodies", false, 700u32, 250usize), ("hashes", true, 500, 300)] {
        let base = tempdir(&format!("repair-{name}"));
        let pristine = base.join("pristine");
        std::fs::create_dir_all(&pristine).unwrap();
        let nc = if no_comp { "1" } else { "0" };
        let (maxs, ns) = (max.to_string(), n.to_string());
        run_oracle(&["ftable-write", pristine.to_str().unwrap(), name, nc, &maxs, &ns, "5"]);
        let (mut compared, mut both_failed) = (0, 0);
        for (what, mutate) in mutations() {
            let (go_dir, rs_dir) = (base.join("go"), base.join("rs"));
            let _ = std::fs::remove_dir_all(&go_dir);
            let _ = std::fs::remove_dir_all(&rs_dir);
            copy_dir(&pristine, &go_dir);
            mutate(&go_dir, name, no_comp);
            copy_dir(&go_dir, &rs_dir);
            let go = run_oracle(&["ftable-repair", go_dir.to_str().unwrap(), name, nc, &maxs]);
            let rs = rust_repair(&rs_dir, name, no_comp, max);
            if go.starts_with("error") || rs.starts_with("error") || go.contains("retrieve error") || rs.contains("retrieve error") {
                // Failure paths: both must fail (the texts are Go/Rust specific)
                assert_eq!(go.starts_with("error") || go.contains("retrieve error"), rs.starts_with("error") || rs.contains("retrieve error"), "{name}/{what}: go={go:?} rust={rs:?}");
                both_failed += 1;
                eprintln!("{name}/{what}: both fail: go={go:?} rust={rs:?}");
                continue;
            }
            compared += 1;
            assert_eq!(go, rs, "{name}/{what}: items/content after repair");
            assert_dirs_identical(&go_dir, &rs_dir);
        }
        eprintln!("{name}: {compared} repaired identically, {both_failed} rejected by both");
        assert!(compared >= 10, "{name}: only {compared} mutations were repaired and compared");
        let _ = std::fs::remove_dir_all(base);
    }
}

fn spawn_holder(cmd: &str, dir: &Path, secs: u32) -> (Child, String) {
    let mut child = Command::new(oracle_bin())
        .args([cmd, dir.to_str().unwrap(), &secs.to_string()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.as_mut().unwrap()).read_line(&mut line).unwrap();
    (child, line.trim().to_string())
}

/// Go has the chaindata open: Rust must refuse to open it (and the other way round).
#[test]
fn leveldb_lock_excludes_go_and_rust() {
    let dir = tempdir("lock-leveldb");
    let db = dir.join("chaindata");
    // Go holds
    let (mut go, ready) = spawn_holder("hold", &db, 20);
    assert_eq!(ready, "ready");
    let err = LevelDb::new(&db, 16, 16, "", false).err().expect("Rust opened a database Go has open");
    let msg = err.to_string();
    assert!(msg.contains("lock") || msg.contains("resource temporarily unavailable") || msg.contains("Resource temporarily unavailable"), "{msg}");
    go.kill().unwrap();
    let _ = go.wait();
    // after a Go crash (killed) the lock is gone and the database opens
    let rs = LevelDb::new(&db, 16, 16, "", false).expect("open after Go was killed");
    // Rust holds: Go refuses
    let out = Command::new(oracle_bin()).args(["digest", db.to_str().unwrap()]).output().unwrap();
    assert!(!out.status.success(), "Go opened a database Rust has open: {}", String::from_utf8_lossy(&out.stdout));
    rs.close().unwrap();
    let out = Command::new(oracle_bin()).args(["digest", db.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let _ = std::fs::remove_dir_all(dir);
}

/// The same for the ancient (freezer) directory (`FLOCK`).
#[test]
fn freezer_lock_excludes_go_and_rust() {
    let dir = tempdir("lock-freezer");
    let anc = dir.join("ancient");
    let (mut go, ready) = spawn_holder("fhold", &anc, 20);
    assert_eq!(ready, "ready");
    assert!(Freezer::new(&anc, "", false).is_err(), "Rust opened a freezer Go has open");
    go.kill().unwrap();
    let _ = go.wait();
    let f = Freezer::new(&anc, "", false).expect("open after Go was killed");
    let out = Command::new(oracle_bin()).args(["fhold", anc.to_str().unwrap(), "1"]).output().unwrap();
    assert!(!out.status.success(), "Go opened a freezer Rust has open: {}", String::from_utf8_lossy(&out.stdout));
    f.close().unwrap();
    let (mut go, ready) = spawn_holder("fhold", &anc, 1);
    assert_eq!(ready, "ready");
    let _ = go.wait();
    let _ = std::fs::remove_dir_all(dir);
}
