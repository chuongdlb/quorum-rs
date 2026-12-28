//! Go interop for the block-typed rawdb accessors, in both directions.
//!
//! The Go oracle (`testdata/chain_oracle_main.go.txt`, built against the GoQuorum sources)
//! creates a LevelDB chain database with Go's own rawdb functions: a genesis committed from
//! a genesis JSON (the same path as `geth init`), eight synthetic blocks with legacy,
//! EIP-2930 and private transactions, per-PSI receipts and revert reasons, a side block, bad
//! blocks, bloom bits, snapshot markers, metadata and an unclean shutdown marker.
//!
//! 1. Rust opens that database and reads everything through the typed accessors; the text
//!    dump must equal the one Go printed for the same database.
//! 2. Rust rewrites the whole chain into a fresh LevelDB through the typed *writers*; every
//!    key/value (except trie nodes and the time dependent shutdown marker) must be
//!    byte-identical to Go's, and Go must print the identical dump when it reads Rust's
//!    database.
//! 3. The unclean shutdown marker pushed by Rust is decoded by Go.
//!
//! Also runs `geth init` (the real binary) and reads the typed genesis data back.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, OnceLock};

use quorum_common::Hash;
use quorum_types::Receipt;

use super::chain_test_util::tempdir;
use super::*;
use crate::leveldb::LevelDb;
use crate::{Closer, Database};

const GO_BIN_DIR: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go/bin";
const GOPATH: &str = "/Users/henry/source/quorum-rs-toolchain/gopath";
fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}
const GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";

const ORACLE_MAIN: &str = include_str!("testdata/chain_oracle_main.go.txt");
const ORACLE_MOD: &str = include_str!("testdata/chain_oracle_go.mod.txt");
const ORACLE_SUM: &str = include_str!("testdata/chain_oracle_go.sum.txt");

fn oracle_bin() -> &'static Path {
    static BIN: OnceLock<PathBuf> = OnceLock::new();
    BIN.get_or_init(|| {
        let dir = tempdir("oracle-src");
        std::fs::write(dir.join("main.go"), ORACLE_MAIN).unwrap();
        std::fs::write(dir.join("go.mod"), ORACLE_MOD).unwrap();
        std::fs::write(dir.join("go.sum"), ORACLE_SUM).unwrap();
        let out = dir.join("chainoracle");
        let path = format!("{GO_BIN_DIR}:{}", std::env::var("PATH").unwrap_or_default());
        let st = Command::new("go")
            .args(["build", "-o"])
            .arg(&out)
            .arg(".")
            .current_dir(&dir)
            .env("PATH", path)
            .env("GOPATH", GOPATH)
            .env("GOCACHE", gocache_dir())
            .env("GOFLAGS", "-mod=mod")
            .output()
            .expect("go toolchain not found");
        assert!(st.status.success(), "building the Go chain oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
        out
    })
}

fn run_oracle(cmd: &str, dir: &Path) -> String {
    let out = Command::new(oracle_bin()).arg(cmd).arg(dir).output().unwrap();
    assert!(out.status.success(), "oracle {cmd} failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn open(dir: &Path) -> (Arc<LevelDb>, Arc<dyn Database>) {
    let kv = Arc::new(LevelDb::new(dir, 16, 16, "", false).unwrap());
    let db = new_database(kv.clone());
    (kv, db)
}

fn hx(b: &[u8]) -> String {
    hex::encode(b)
}

fn opt<T: ToString>(v: Option<T>) -> String {
    v.map_or("nil".to_string(), |x| x.to_string())
}

fn dump_log(l: &quorum_types::Log) -> String {
    let ts: Vec<String> = l.topics.iter().map(|t| hx(t.as_bytes())).collect();
    format!(
        "{{{} [{}] {} bn={} tx={} ti={} bh={} idx={} rm={} psi={}}}",
        hx(l.address.as_bytes()),
        ts.join(","),
        hx(&l.data),
        l.block_number,
        hx(l.tx_hash.as_bytes()),
        l.tx_index,
        hx(l.block_hash.as_bytes()),
        l.index,
        l.removed,
        l.psi
    )
}

fn dump_receipt(r: &Receipt) -> String {
    let logs: Vec<String> = r.logs.iter().map(dump_log).collect();
    let bn = r.block_number.map_or("nil".to_string(), |n| n.to_string());
    let mut s = format!(
        "type={} status={} post={} cum={} bloom={} logs=[{}] tx={} ca={} gu={} bh={} bn={} ti={} rr={}",
        r.tx_type,
        r.status,
        hx(&r.post_state),
        r.cumulative_gas_used,
        hx(r.bloom.as_bytes()),
        logs.join(" "),
        hx(r.tx_hash.as_bytes()),
        hx(r.contract_address.as_bytes()),
        r.gas_used,
        hx(r.block_hash.as_bytes()),
        bn,
        r.transaction_index,
        hx(r.revert_reason.as_deref().unwrap_or_default())
    );
    if let Some(ps) = &r.ps_receipts {
        for (k, v) in ps {
            let _ = write!(s, " ps[{}]={{{}}}", k.0, dump_receipt(v));
        }
    }
    s
}

fn dump_receipts(prefix: &str, n: u64, rs: Option<&[Receipt]>) -> String {
    let Some(rs) = rs else { return format!("{prefix}.{n}=nil\n") };
    let mut b = format!("{prefix}.{n}.len={}\n", rs.len());
    for (i, r) in rs.iter().enumerate() {
        let _ = writeln!(b, "{prefix}.{n}.{i}={}", dump_receipt(r));
        let mut storage = Vec::new();
        r.encode_for_storage(&mut storage);
        let extra = QuorumReceiptExtraData { ps_receipts: r.ps_receipts.clone(), revert_reason: r.revert_reason.clone() };
        let _ = writeln!(b, "{prefix}.{n}.{i}.storage={} extra={}", hx(&storage), hx(&quorum_rlp::encode(&extra)));
    }
    b
}

use quorum_types::QuorumReceiptExtraData;

/// The Rust counterpart of the Go oracle's `dump`.
fn dump(db: &dyn Database) -> String {
    let mut b = String::new();
    macro_rules! p {
        ($($a:tt)*) => {{ let _ = writeln!(b, $($a)*); }};
    }
    p!("version={}", opt(read_database_version(db)));
    p!(
        "heads header={} block={} fast={}",
        hx(read_head_header_hash(db).as_bytes()),
        hx(read_head_block_hash(db).as_bytes()),
        hx(read_head_fast_block_hash(db).as_bytes())
    );
    match read_head_header(db) {
        Some(h) => p!("headheader={}", hx(h.hash().as_bytes())),
        None => p!("headheader=nil"),
    }
    match read_head_block(db) {
        Some(hb) => p!("headblock={} number={} txs={} uncles={}", hx(hb.hash().as_bytes()), hb.number_u64(), hb.transactions().len(), hb.uncles().len()),
        None => p!("headblock=nil"),
    }
    let genesis = read_canonical_hash(db, 0);
    let cfg = read_chain_config(db, &genesis);
    p!("config={}", serde_json::to_string(&cfg).unwrap());
    p!("eip155={}", get_is_quorum_eip155_activated(db));
    p!(
        "tail={} fastlimit={} pivot={} trieprogress={}",
        opt(read_tx_index_tail(db)),
        opt(read_fast_tx_lookup_limit(db)),
        opt(read_last_pivot_number(db)),
        read_fast_trie_progress(db)
    );
    let cfg = cfg.expect("chain config");
    for n in 0..=10u64 {
        let h = read_canonical_hash(db, n);
        p!("canon.{n}={}", hx(h.as_bytes()));
        let mut all: Vec<String> = read_all_hashes(db, n).iter().map(|x| hx(x.as_bytes())).collect();
        all.sort();
        p!("all.{n}={}", all.join(","));
        if h == Hash::default() {
            continue;
        }
        let hdr = read_header(db, &h, n).unwrap();
        p!("header.{n}={}", hx(&quorum_rlp::encode(&hdr)));
        p!(
            "headerrlp.{n}={} has={} number={}",
            hx(&read_header_rlp(db, &h, n)),
            has_header(db, &h, n),
            opt(read_header_number(db, &h))
        );
        let body = read_body(db, &h, n);
        match &body {
            Some(bd) => p!("body.{n}={} has={}", hx(&quorum_rlp::encode(bd)), has_body(db, &h, n)),
            None => p!("body.{n}={} has={}", hx(&[0xc0]), has_body(db, &h, n)),
        }
        p!("bodyrlp.{n}={} canonbodyrlp={}", hx(&read_body_rlp(db, &h, n)), hx(&read_canonical_body_rlp(db, n)));
        match read_td(db, &h, n) {
            Some(td) => p!("td.{n}={td} rlp={}", hx(&read_td_rlp(db, &h, n))),
            None => p!("td.{n}=nil"),
        }
        match read_block(db, &h, n) {
            Some(blk) => p!("block.{n}={} txs={} uncles={} size={:.0}", hx(blk.hash().as_bytes()), blk.transactions().len(), blk.uncles().len(), blk.size()),
            None => p!("block.{n}=nil"),
        }
        p!("hasreceipts.{n}={} receiptsrlp={}", has_receipts(db, &h, n), hx(&read_receipts_rlp(db, &h, n)));
        b.push_str(&dump_receipts("raw", n, read_raw_receipts(db, &h, n).as_deref()));
        b.push_str(&dump_receipts("rec", n, read_receipts(db, &h, n, &cfg).as_deref()));
        if let Some(body) = &body {
            for tx in &body.transactions {
                let th = tx.hash();
                match read_transaction(db, &th) {
                    None => p!("tx.{}=nil", hx(th.as_bytes())),
                    Some((t, bh, bn, idx)) => p!(
                        "tx.{}={}/{bn}/{idx} rlp={} lookup={}",
                        hx(th.as_bytes()),
                        hx(bh.as_bytes()),
                        hx(&quorum_rlp::encode(&*t)),
                        opt(read_tx_lookup_entry(db, &th))
                    ),
                }
                match read_receipt(db, &th, &cfg) {
                    None => p!("receipt.{}=nil", hx(th.as_bytes())),
                    Some((r, rbh, rbn, ridx)) => p!("receipt.{}={}/{rbn}/{ridx} {}", hx(th.as_bytes()), hx(rbh.as_bytes()), dump_receipt(&r)),
                }
            }
        }
        p!("pbloom.{n}={}", hx(get_private_block_bloom(db, n).as_bytes()));
    }
    let bad: Vec<String> =
        read_all_bad_blocks(db).iter().map(|bb| format!("{}:{}:{}", bb.number_u64(), hx(bb.hash().as_bytes()), has_bad_block(db, &bb.hash()))).collect();
    p!("badblocks={}", bad.join(","));
    p!("hasbad(genesis)={}", has_bad_block(db, &genesis));
    let bits = read_bloom_bits(db, 3, 1, &genesis);
    p!("bloombits={} err={}", hx(bits.as_deref().unwrap_or_default()), bits.is_err());
    let q = |v: Vec<u8>| format!("{:?}", String::from_utf8_lossy(&v));
    p!(
        "snapshot disabled={} root={} account={} storage={} storage3={} recovery={} journal={} generator={} sync={}",
        read_snapshot_disabled(db),
        hx(read_snapshot_root(db).as_bytes()),
        q(read_account_snapshot(db, &acct_hash())),
        q(read_storage_snapshot(db, &acct_hash(), &sh(2))),
        q(read_storage_snapshot(db, &acct_hash(), &sh(3))),
        opt(read_snapshot_recovery_number(db)),
        q(read_snapshot_journal(db)),
        q(read_snapshot_generator(db)),
        q(read_snapshot_sync_status(db))
    );
    let mut it = iterate_storage_snapshots(db, &acct_hash());
    let mut cnt = 0;
    while it.next() {
        cnt += 1;
    }
    it.release();
    p!("storagesnapshots={cnt}");
    b
}

/// `common.Hash{b}`: first byte set.
fn sh(b: u8) -> Hash {
    let mut h = Hash::default();
    h.0[0] = b;
    h
}

fn acct_hash() -> Hash {
    sh(1)
}

/// All key/values except trie nodes (32 byte keys written by the genesis state commit) and
/// the time dependent unclean shutdown marker, as `"hexkey hexvalue\n"` lines.
fn kv_dump(db: &dyn Database) -> String {
    let mut out = String::new();
    let mut it = db.new_iterator(&[], &[]);
    while it.next() {
        if it.key() == UNCLEAN_SHUTDOWN_KEY {
            continue;
        }
        let _ = writeln!(out, "{} {}", hx(it.key()), hx(it.value()));
    }
    it.release();
    out
}

/// Rewrites the chain read from `src` into `dst` using only the typed writers.
fn copy_chain(src: &dyn Database, dst: &dyn Database) {
    if let Some(v) = read_database_version(src) {
        write_database_version(dst, v);
    }
    let genesis = read_canonical_hash(src, 0);
    write_chain_config(dst, &genesis, read_chain_config(src, &genesis).as_ref());
    if get_is_quorum_eip155_activated(src) {
        write_quorum_eip155_activation(dst).unwrap();
    }
    for n in 0..=10u64 {
        let canon = read_canonical_hash(src, n);
        for h in read_all_hashes(src, n) {
            let hdr = read_header(src, &h, n).unwrap();
            write_header(dst, &hdr);
            if let Some(body) = read_body(src, &h, n) {
                write_body(dst, &h, n, &body);
            }
            if let Some(td) = read_td(src, &h, n) {
                write_td(dst, &h, n, &td);
            }
            if let Some(rs) = read_raw_receipts(src, &h, n) {
                write_receipts(dst, &h, n, &rs);
                if h == canon && n >= 1 {
                    write_private_block_bloom(dst, n, &rs).unwrap();
                }
            }
            if h == canon {
                write_canonical_hash(dst, &h, n);
                write_tx_lookup_entries_by_block(dst, &read_block(src, &h, n).unwrap());
            }
        }
    }
    // the genesis state commit also stored the preimage of the only allocated account
    let acct = quorum_common::keccak256(quorum_common::Address::from_slice(&[1]).as_bytes());
    write_preimages(dst, &std::collections::HashMap::from([(acct, read_preimage(src, &acct))]));
    write_head_block_hash(dst, &read_head_block_hash(src));
    write_head_header_hash(dst, &read_head_header_hash(src));
    write_head_fast_block_hash(dst, &read_head_fast_block_hash(src));
    write_tx_index_tail(dst, read_tx_index_tail(src).unwrap());
    write_fast_tx_lookup_limit(dst, read_fast_tx_lookup_limit(src).unwrap());
    write_last_pivot_number(dst, read_last_pivot_number(src).unwrap());
    write_fast_trie_progress(dst, read_fast_trie_progress(src));
    for bb in read_all_bad_blocks(src).iter().rev() {
        write_bad_block(dst, bb);
    }
    write_bloom_bits(dst, 3, 1, &genesis, &read_bloom_bits(src, 3, 1, &genesis).unwrap());
    write_snapshot_root(dst, &read_snapshot_root(src));
    write_account_snapshot(dst, &acct_hash(), &read_account_snapshot(src, &acct_hash()));
    for s in [2u8, 3] {
        write_storage_snapshot(dst, &acct_hash(), &sh(s), &read_storage_snapshot(src, &acct_hash(), &sh(s)));
    }
    write_snapshot_recovery_number(dst, read_snapshot_recovery_number(src).unwrap());
    if read_snapshot_disabled(src) {
        write_snapshot_disabled(dst);
    }
    write_snapshot_journal(dst, &read_snapshot_journal(src));
    write_snapshot_generator(dst, &read_snapshot_generator(src));
    write_snapshot_sync_status(dst, &read_snapshot_sync_status(src));
}

#[test]
fn go_written_chain_is_read_by_rust_and_rust_written_chain_is_read_by_go() {
    let base = tempdir("interop");
    let go_dir = base.join("go");
    let rs_dir = base.join("rust");

    // Go creates the database and prints what its own accessors read.
    let go_dump = run_oracle("gen", &go_dir);
    assert!(go_dump.contains("canon.8=") && go_dump.lines().count() > 150);
    // the private tx of block 4 really exercised the per-PSI receipt paths
    assert!(go_dump.contains("ps[psi1]=") && go_dump.contains(&hx(b"reverted: boom")));
    let go_kv = run_oracle("kv", &go_dir);

    // 1. Rust reads Go's database
    {
        let (kv, db) = open(&go_dir);
        let rust_dump = dump(&*db);
        assert_dump_eq(&rust_dump, &go_dump, "Rust reading the Go database");
        assert_eq!(kv_dump(&*db), go_kv);

        // 2. Rust rewrites the chain with the typed writers; contents must be byte-identical
        {
            let (kv2, db2) = open(&rs_dir);
            copy_chain(&*db, &*db2);
            let rust_kv = kv_dump(&*db2);
            let strip = |s: &str| -> String { s.lines().filter(|l| l.split(' ').next().unwrap().len() != 64).map(|l| format!("{l}\n")).collect() };
            let (rk, gk) = (strip(&rust_kv), strip(&go_kv));
            for (a, b) in rk.lines().zip(gk.lines()) {
                assert_eq!(a, b, "first differing key/value");
            }
            let rset: std::collections::BTreeSet<&str> = rk.lines().map(|l| l.split(' ').next().unwrap()).collect();
            let missing: Vec<&str> = gk.lines().map(|l| l.split(' ').next().unwrap()).filter(|k| !rset.contains(k)).collect();
            assert!(missing.is_empty(), "keys Go wrote that Rust did not: {missing:?}");
            assert_eq!(rk.lines().count(), gk.lines().count(), "key count");
            kv2.close().unwrap();
        }
        // 3. Rust pushes an unclean shutdown marker after Go's one
        let (prev, discarded) = push_unclean_shutdown_marker(&*kv).unwrap();
        assert_eq!(prev.len(), 1);
        assert_eq!(discarded, 0);
        kv.close().unwrap();
        let go_prev = run_oracle("unclean", &go_dir);
        assert_eq!(go_prev.trim(), format!("previous=[{} {}] discarded=0 err=<nil>", prev[0], read_back_marker(&go_dir, 1)));
    }
    // Go reads the database Rust wrote: identical dump (the chain config JSON, headers,
    // bodies, receipts incl. extra data, lookups, bad blocks, snapshot data, ...)
    let go_view_of_rust = run_oracle("dump", &rs_dir);
    assert_dump_eq(&go_view_of_rust, &go_dump, "Go reading the Rust database");
    let _ = std::fs::remove_dir_all(&base);
}

/// Go-written *legacy* encodings (database v3/v4 receipts, the MPS-release receipt, v3 and
/// v4/v5 tx lookup entries, an old database version marker) that current Go still reads:
/// Rust must read them to the identical dump, and the fallback decoders must really have
/// been used (the stored bytes are not in the current layout).
#[test]
fn go_written_legacy_formats_are_read_by_rust() {
    let base = tempdir("interop-legacy");
    let go_dir = base.join("go");
    let go_dump = run_oracle("genlegacy", &go_dir);
    assert!(go_dump.starts_with("version=4\n"), "{}", &go_dump[..20]);
    let (kv, db) = open(&go_dir);
    // the receipts of blocks 2..=4 are stored in the legacy layouts
    let cur = |n: u64| {
        let h = read_canonical_hash(&*db, n);
        let rs = read_raw_receipts(&*db, &h, n).unwrap();
        let mut v = Vec::new();
        for r in &rs {
            let mut e = Vec::new();
            r.encode_for_storage(&mut e);
            v.push(e);
        }
        (read_receipts_rlp(&*db, &h, n), v)
    };
    for n in [2u64, 3, 4] {
        let (stored, current) = cur(n);
        // the stored list is not the list of current-layout encodings
        let mut cur_list = Vec::new();
        quorum_rlp::encode_list(&mut cur_list, |o| {
            for e in &current {
                o.extend_from_slice(e);
            }
        });
        assert_ne!(stored, cur_list, "block {n} must be stored in a legacy layout");
    }
    // lookups: block 5/7 store a hash (32 bytes), block 6 an RLP list, block 2 the v6 number
    let tx_key = |n: u64| {
        let h = read_canonical_hash(&*db, n);
        let body = read_body(&*db, &h, n).unwrap();
        let t = body.transactions[0].hash();
        let mut k = vec![b'l'];
        k.extend_from_slice(t.as_bytes());
        db.get(&k).unwrap()
    };
    assert_eq!(tx_key(5).len(), 32);
    assert_eq!(tx_key(7).len(), 32);
    assert!(tx_key(6).len() > 32);
    assert!(tx_key(2).len() < 32);
    assert_dump_eq(&dump(&*db), &go_dump, "Rust reading legacy Go formats");
    kv.close().unwrap();
    let _ = std::fs::remove_dir_all(&base);
}

/// The marker Rust pushed is the second element Go printed; recover it independently.
fn read_back_marker(dir: &Path, idx: usize) -> u64 {
    let (kv, db) = open(dir);
    let (prev, _) = push_unclean_shutdown_marker(&*db).unwrap();
    // `prev` now has Go's, Rust's first and Rust's second push; element `idx` is Rust's first
    let v = prev[idx];
    // undo our extra push so the Go call above is the last writer
    pop_unclean_shutdown_marker(&*db);
    kv.close().unwrap();
    v
}

fn assert_dump_eq(have: &str, want: &str, what: &str) {
    for (i, (h, w)) in have.lines().zip(want.lines()).enumerate() {
        assert_eq!(h, w, "{what}: dump line {i} differs");
    }
    assert_eq!(have.lines().count(), want.lines().count(), "{what}: dump length differs");
}

/// `geth init` with the real binary, then the typed accessors read the genesis back.
#[test]
fn geth_init_genesis_through_typed_accessors() {
    let dir = tempdir("geth-init");
    let genesis = dir.join("genesis.json");
    std::fs::write(
        &genesis,
        r#"{
  "config": {"chainId": 1337, "homesteadBlock": 0, "eip150Block": 0, "eip155Block": 0, "eip158Block": 0,
             "byzantiumBlock": 0, "constantinopleBlock": 0, "petersburgBlock": 0, "istanbulBlock": 0,
             "isQuorum": true, "txnSizeLimit": 64, "maxCodeSizeConfig": [{"block": 0, "size": 35}]},
  "nonce": "0x0", "timestamp": "0x0", "gasLimit": "0x47b760", "difficulty": "0x1",
  "mixHash": "0x0000000000000000000000000000000000000000000000000000000000000000",
  "coinbase": "0x0000000000000000000000000000000000000000",
  "alloc": {"0x0000000000000000000000000000000000000001": {"balance": "0x1"}}
}"#,
    )
    .unwrap();
    let datadir = dir.join("data");
    let out = Command::new(GETH).arg("--datadir").arg(&datadir).arg("init").arg(&genesis).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let (kv, db) = open(&datadir.join("geth/chaindata"));
    let want = Hash::from_hex_lossy("9450e35809e4938640f32866bcf8d64d41ccc07e7eb7af4881d2a217f3755f25");
    assert_eq!(read_head_block_hash(&*db), want);
    assert_eq!(read_head_header_hash(&*db), want);
    assert_eq!(read_head_fast_block_hash(&*db), want);
    assert_eq!(read_canonical_hash(&*db, 0), want);
    let head = read_head_block(&*db).unwrap();
    assert_eq!((head.hash(), head.number_u64(), head.transactions().len()), (want, 0, 0));
    assert_eq!(read_head_header(&*db).unwrap().hash(), want);
    assert_eq!(read_td(&*db, &want, 0), Some(quorum_common::U256::from(1u64)));
    assert_eq!(read_header_number(&*db, &want), Some(0));
    assert_eq!(read_raw_receipts(&*db, &want, 0).map(|r| r.len()), Some(0));
    let cfg = read_chain_config(&*db, &want).unwrap();
    assert_eq!(cfg.chain_id.unwrap(), quorum_common::U256::from(1337u64));
    assert!(cfg.is_quorum);
    assert_eq!(cfg.max_code_size_config.len(), 1);
    // the config re-serialises to exactly the bytes geth stored
    let stored = db.get(&config_key(&want)).unwrap();
    assert_eq!(serde_json::to_vec(&cfg).unwrap(), stored);
    kv.close().unwrap();
}
