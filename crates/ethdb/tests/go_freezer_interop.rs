//! Proves the freezer file formats are byte-compatible with Go: tables and the full
//! five-table freezer written by Go are read by Rust, and files written by Rust are
//! byte-identical to the ones Go writes for the same input (including snappy output) and
//! readable by Go.

mod common;

use std::path::Path;
use std::sync::Arc;

use common::*;
use quorum_ethdb::rawdb::{
    Freezer, FreezerMetrics, FreezerTable, FREEZER_BODIES_TABLE, FREEZER_DIFFICULTY_TABLE, FREEZER_HASH_TABLE,
    FREEZER_HEADER_TABLE, FREEZER_RECEIPT_TABLE,
};
use quorum_ethdb::{AncientReader, AncientWriter, Closer};
use tiny_keccak::Keccak;

fn rust_table(dir: &Path, name: &str, no_comp: bool, max: u32) -> FreezerTable {
    FreezerTable::new_custom(dir, name, Arc::new(FreezerMetrics::default()), max, no_comp).unwrap()
}

fn table_digest(t: &FreezerTable, n: usize) -> String {
    let mut h = Keccak::v256();
    for i in 0..n {
        write_kv(&mut h, i.to_string().as_bytes(), &t.retrieve(i as u64).unwrap());
    }
    format!("{} {}", t.items(), finish(h))
}

/// (name, noCompression, maxFileSize, items, truncate-to)
const TABLE_CASES: &[(&str, bool, u32, usize, Option<u64>)] = &[
    ("hashes", true, 500, 300, None),
    ("bodies", false, 1500, 400, None),
    ("headers", false, 700, 250, Some(120)),
    ("diffs", true, 3000, 200, Some(7)),
];

#[test]
fn freezer_table_matches_go() {
    for (name, no_comp, max, n, trunc) in TABLE_CASES.iter().copied() {
        let (go_dir, rs_dir) = (tempdir(&format!("ft-go-{name}")), tempdir(&format!("ft-rs-{name}")));
        let nc = if no_comp { "1" } else { "0" };
        let (maxs, ns) = (max.to_string(), n.to_string());
        let trunc_s = trunc.map(|t| t.to_string()).unwrap_or_default();
        // Go writes the table
        let go_out = run_oracle(&["ftable-write", go_dir.to_str().unwrap(), name, nc, &maxs, &ns, "5", &trunc_s]);
        // Rust writes the same table
        {
            let t = rust_table(&rs_dir, name, no_comp, max);
            for i in 0..n {
                t.append(i as u64, &blob(name, i, 5)).unwrap();
            }
            if let Some(to) = trunc {
                t.truncate(to).unwrap();
                for i in to as usize..n {
                    t.append(i as u64, &blob(name, i, 6)).unwrap();
                }
            }
            t.sync().unwrap();
            assert_eq!(format!("{} {}", t.items(), t.head_bytes()), go_out, "{name}: item/head counters");
            t.close().unwrap();
        }
        // byte identical files (index, data files, snappy output)
        assert_dirs_identical(&go_dir, &rs_dir);
        // Rust reads what Go wrote, Go reads what Rust wrote: all digests agree
        let seed_arg = "5";
        let rs_view = {
            let t = rust_table(&go_dir, name, no_comp, max);
            let d = table_digest(&t, n);
            t.close().unwrap();
            d
        };
        if trunc.is_none() {
            let go_view = run_oracle(&["ftable-read", rs_dir.to_str().unwrap(), name, nc, &maxs, &ns, seed_arg]);
            assert_eq!(go_view, rs_view, "{name}: Go reading the Rust table");
        } else {
            // same read through Go on the Rust directory
            let go_view = run_oracle(&["ftable-read", rs_dir.to_str().unwrap(), name, nc, &maxs, &ns, seed_arg]);
            assert_eq!(go_view, rs_view, "{name}: Go reading the truncated Rust table");
        }
        // reopening a Go written table with repair finds consistent state
        let t = rust_table(&go_dir, name, no_comp, max);
        assert_eq!(t.items(), n as u64);
        let _ = std::fs::remove_dir_all(&go_dir);
        let _ = std::fs::remove_dir_all(&rs_dir);
    }
}

fn freezer_view(f: &Freezer, n: usize, seed: usize) -> String {
    let mut h = Keccak::v256();
    for kind in ["hashes", "headers", "bodies", "receipts", "diffs"] {
        for i in 0..n {
            let got = f.ancient(kind, i as u64).unwrap();
            assert_eq!(got, blob(kind, i, seed), "{kind} item {i}");
            write_kv(&mut h, kind.as_bytes(), &got);
        }
    }
    let mut s = format!("{} {}", f.ancients().unwrap(), finish(h));
    for kind in ["hashes", "headers", "bodies", "receipts", "diffs"] {
        s.push_str(&format!(" {kind}={}", f.ancient_size(kind).unwrap()));
    }
    s
}

#[test]
fn full_freezer_matches_go() {
    let (n, seed) = (400usize, 9usize);
    let (go_dir, rs_dir) = (tempdir("fz-go"), tempdir("fz-rs"));
    let (gs, ns, ss) = (go_dir.to_str().unwrap().to_string(), n.to_string(), seed.to_string());
    // Go writes through rawdb, Rust reads and matches content and sizes
    let go_out = run_oracle(&["freezer-write", &gs, &ns, &ss]);
    {
        let f = Freezer::new(&go_dir, "", true).unwrap();
        assert_eq!(freezer_view(&f, n, seed), go_out);
        f.close().unwrap();
    }
    // Rust writes, Go verifies content and sizes
    {
        let f = Freezer::new(&rs_dir, "", false).unwrap();
        for i in 0..n {
            f.append_ancient(
                i as u64,
                &blob("hashes", i, seed),
                &blob("headers", i, seed),
                &blob("bodies", i, seed),
                &blob("receipts", i, seed),
                &blob("diffs", i, seed),
            )
            .unwrap();
        }
        f.sync().unwrap();
        let rs_view = freezer_view(&f, n, seed);
        f.close().unwrap();
        let go_view = run_oracle(&["freezer-read", rs_dir.to_str().unwrap(), &ns, &ss]);
        assert_eq!(go_view, rs_view);
        assert_eq!(rs_view, go_out);
    }
    assert_dirs_identical(&go_dir, &rs_dir);
    // the table set and their snappy settings
    for (table, no_snappy) in [
        (FREEZER_HEADER_TABLE, false),
        (FREEZER_HASH_TABLE, true),
        (FREEZER_BODIES_TABLE, false),
        (FREEZER_RECEIPT_TABLE, false),
        (FREEZER_DIFFICULTY_TABLE, true),
    ] {
        let ext = if no_snappy { "ridx" } else { "cidx" };
        assert!(rs_dir.join(format!("{table}.{ext}")).exists(), "{table}.{ext}");
    }
    let _ = std::fs::remove_dir_all(&go_dir);
    let _ = std::fs::remove_dir_all(&rs_dir);
}

/// The background freezer migration: Go and Rust move the same blocks out of the key-value
/// store, drop the same side chains and produce byte-identical ancient files and an
/// identical remaining key-value content.
#[test]
fn freezer_migration_matches_go() {
    use quorum_ethdb::rawdb::new_level_db_database_with_freezer;
    let base = tempdir("fz-migrate");
    let prepared = base.join("prepared");
    std::fs::create_dir_all(&prepared).unwrap();
    run_oracle(&["freeze-prepare", prepared.to_str().unwrap(), "120"]);
    for threshold in [20u64, 1, 119] {
        let (go_dir, rs_dir) = (base.join(format!("go-{threshold}")), base.join(format!("rs-{threshold}")));
        copy_dir(&prepared, &go_dir);
        copy_dir(&prepared, &rs_dir);
        let ts = threshold.to_string();
        run_oracle(&["freeze-run", go_dir.to_str().unwrap(), &ts]);
        {
            let db = new_level_db_database_with_freezer(
                rs_dir.join("chaindata"),
                16,
                16,
                rs_dir.join("ancient"),
                "",
                false,
            )
            .unwrap();
            db.freeze(threshold).unwrap();
            db.close().unwrap();
        }
        assert_dirs_identical(&go_dir.join("ancient"), &rs_dir.join("ancient"));
        let go_kv = run_oracle(&["digest", go_dir.join("chaindata").to_str().unwrap()]);
        let rs_kv = run_oracle(&["digest", rs_dir.join("chaindata").to_str().unwrap()]);
        assert_eq!(go_kv, rs_kv, "remaining key-value content after freezing with threshold {threshold}");
        // the freezer actually moved something (and not everything)
        let go_ancient = std::fs::metadata(go_dir.join("ancient/hashes.ridx")).unwrap().len() / 6 - 1;
        assert!(go_ancient > 0 || threshold >= 119, "threshold {threshold}: nothing frozen");
    }
    let _ = std::fs::remove_dir_all(&base);
}
