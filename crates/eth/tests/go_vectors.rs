//! Byte-identical encoding of every `eth/65` and `eth/66` message against the Go `ethvec`
//! oracle (built from `eth/protocols/eth` of the Go tree):
//!
//! 1. the Go encoding of fixed fixtures equals the Rust encoding of the same fixtures,
//! 2. the Go decoder accepts the Rust encoding and re-encodes it unchanged,
//! 3. the Rust decoder accepts the Go encoding and re-encodes it unchanged,
//! 4. malformed inputs are rejected by both with the same error text where the text is part of
//!    the protocol (`HashOrNumber`).
//!
//! The oracle is versioned with the test: its Go source is `tests/oracle/ethvec` (+ `go.mod`,
//! `go.sum`), the test builds it into `target/tmp/ethvec-<hash of the source>/ethvec` (a binary
//! of another source cannot be picked up; `QUORUM_ETHVEC` may name a prebuilt one, which must
//! report the hash of the checked-in source via `ethvec version`), and the vectors the oracle
//! produced are checked in (`tests/oracle/vectors/`), so the comparison with the fixed files also
//! runs without Go (and at any commit): `fixed_*` tests. The oracle tests additionally require
//! the checked-in files to equal the oracle's current output; `QUORUM_REGEN_VECTORS=1`
//! rewrites them. `QUORUM_NO_GO_ORACLE=1` is the only opt-out of the live oracle (printed).
//! The Go module `replace`s `github.com/ethereum/go-ethereum` with the GoQuorum tree at
//! `/Users/henry/source/quorum` (edit `tests/oracle/go.mod` for another location).

use quorum_common::{Address, Hash, U256};
use quorum_core::forkid;
use quorum_eth::protocols::eth::*;
use quorum_eth::protocols::snap as snap;
use quorum_rlp::{Decodable, Encodable};
use quorum_types::{Block, Body, Bloom, Header, Log, Receipt, Transaction};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

const ORACLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle");
const GO_ROOT: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go";
const GO_TOOLCHAIN: &str = "/Users/henry/source/quorum-rs-toolchain";

fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Hash of the oracle source: what the binary's version must be.
fn source_hash() -> String {
    let mut all = Vec::new();
    for f in ["ethvec/main.go", "go.mod", "go.sum"] {
        let b = std::fs::read(Path::new(ORACLE_DIR).join(f)).unwrap_or_else(|e| panic!("oracle source {f}: {e}"));
        all.extend_from_slice(&(b.len() as u64).to_be_bytes());
        all.extend_from_slice(&b);
    }
    hex::encode(&quorum_common::keccak256(&all).0[..8])
}

fn ethvec_version(bin: &Path) -> String {
    let out = Command::new(bin).arg("version").output().unwrap_or_else(|e| panic!("cannot run {}: {e}", bin.display()));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The oracle binary of the checked-in source (built on first use), `None` only for the explicit
/// opt-out.
fn oracle() -> Option<String> {
    // The tests in this binary run in parallel: build the shared oracle once per process and
    // install it with an atomic rename, so no thread can exec a binary that is being written
    // (ETXTBSY) and no half-built binary can be observed.
    static BIN: OnceLock<Option<String>> = OnceLock::new();
    BIN.get_or_init(|| {
        if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
            eprintln!("QUORUM_NO_GO_ORACLE=1: SKIPPING the live Go ethvec comparison (only the fixed vector files were checked)");
            return None;
        }
        let want = source_hash();
        if let Ok(p) = std::env::var("QUORUM_ETHVEC") {
            let got: String = ethvec_version(Path::new(&p)).chars().take(40).collect();
            assert_eq!(got, want, "QUORUM_ETHVEC={p} was built from other source (reports {got:?}, tests/oracle has {want}); rebuild it from tests/oracle or unset QUORUM_ETHVEC");
            return Some(p);
        }
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("ethvec-{want}"));
        let bin = dir.join("ethvec");
        if !bin.is_file() {
            std::fs::create_dir_all(&dir).unwrap();
            let tmp = dir.join(format!("ethvec.tmp.{}", std::process::id()));
            let go = std::env::var("QUORUM_GO").unwrap_or_else(|_| format!("{GO_ROOT}/bin/go"));
            let st = Command::new(&go)
                .current_dir(ORACLE_DIR)
                .env("GOROOT", GO_ROOT)
                .env("GOPATH", format!("{GO_TOOLCHAIN}/gopath"))
                .env("GOCACHE", gocache_dir())
                .env("GOFLAGS", "-mod=mod")
                .env("GOPROXY", "off")
                .args(["build", "-ldflags", &format!("-X main.srcHash={want}"), "-o"])
                .arg(&tmp)
                .arg("./ethvec")
                .output()
                .unwrap_or_else(|e| panic!("cannot run the Go toolchain {go}: {e} (set QUORUM_GO, or QUORUM_NO_GO_ORACLE=1 to opt out)"));
            assert!(st.status.success(), "building the ethvec oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
            std::fs::rename(&tmp, &bin).expect("installing the ethvec oracle binary");
        }
        assert_eq!(ethvec_version(&bin), want, "built oracle reports another source version");
        Some(bin.to_string_lossy().into_owned())
    })
    .clone()
}

fn vector_file(name: &str) -> PathBuf {
    Path::new(ORACLE_DIR).join("vectors").join(name)
}

/// Compares `got` (the oracle's current output) with the checked-in vector file, or rewrites the
/// file with `QUORUM_REGEN_VECTORS=1`.
fn check_or_regen(name: &str, got: &str) {
    let path = vector_file(name);
    if std::env::var("QUORUM_REGEN_VECTORS").as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(got, want, "the oracle's output differs from the checked-in {} (run with QUORUM_REGEN_VECTORS=1 if the oracle source changed on purpose)", path.display());
}

fn hash(n: u64) -> Hash {
    let mut h = Hash::default();
    h.0[24..].copy_from_slice(&n.to_be_bytes());
    h
}

fn bloom(b: &[u8]) -> Bloom {
    let mut out = Bloom::default();
    let n = out.0.len();
    out.0[n - b.len()..].copy_from_slice(b);
    out
}

fn hdr(n: u64) -> Header {
    Header {
        parent_hash: hash(n),
        uncle_hash: quorum_types::EMPTY_UNCLE_HASH,
        coinbase: Address::from_slice(&[n as u8, 1]),
        root: hash(n + 100),
        tx_hash: hash(n + 200),
        receipt_hash: hash(n + 300),
        bloom: bloom(&[1, 2, 3, n as u8]),
        difficulty: U256::from(2222 + n),
        number: U256::from(3333 + n),
        gas_limit: 4444,
        gas_used: 5555,
        time: 6666,
        extra: vec![0x77, 0x88, n as u8],
        mix_digest: hash(n + 400),
        nonce: quorum_types::encode_nonce(n + 1),
    }
}

fn from_hex(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap()
}

/// Rust fixtures: name -> encoding.
fn fixtures() -> Vec<(String, Vec<u8>)> {
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();
    let mut add = |name: &str, v: &dyn Encodable| out.push((name.to_string(), quorum_rlp::encode(v)));
    let mut txs: Vec<Arc<Transaction>> = Vec::new();
    let mut tx_rlps: Vec<Vec<u8>> = Vec::new();
    for h in [
        "f867088504a817c8088302e2489435353535353535353535353535353535353535358202008025a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c12a064b1702d9298fee62dfeccc57d322a463ad55ca201256d01f62b45b2e1c21c10",
        "f867098504a817c809830334509435353535353535353535353535353535353535358202d98025a052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afba052f8f61201b2b11a78d6e866abc9c3db2ae8631fa656bfe5cb53668255367afb",
    ] {
        let b = from_hex(h);
        txs.push(Arc::new(quorum_rlp::decode::<Transaction>(&b).unwrap()));
        tx_rlps.push(b);
    }
    // typed (EIP-2930) and contract creation transactions
    let addr2 = Address::from_slice(&[0xaa, 0xbb]);
    let atx = Transaction::new(quorum_types::AccessListTx {
        chain_id: U256::from(2026u64),
        nonce: 7,
        gas_price: U256::from(1000u64),
        gas: 50000,
        to: Some(addr2),
        value: U256::from(5u64),
        data: vec![1, 2, 3],
        access_list: quorum_types::AccessList(vec![quorum_types::AccessTuple { address: addr2, storage_keys: vec![hash(1), hash(2)] }, quorum_types::AccessTuple { address: Address::from_slice(&[9]), storage_keys: vec![] }]),
        v: U256::from(1u64),
        r: U256::from(0x1234u64),
        s: U256::from(0x5678u64),
    });
    let create = Transaction::new(quorum_types::LegacyTx { nonce: 8, gas_price: U256::from(1u64), gas: 100000, to: None, value: U256::ZERO, data: vec![0x60, 0x00], v: U256::from(37u64), r: U256::from(3u64), s: U256::from(4u64) });
    for t in [atx, create] {
        tx_rlps.push(quorum_rlp::encode(&t));
        txs.push(Arc::new(t));
    }
    let headers = vec![hdr(1), hdr(2), hdr(3)];
    let body = Body { transactions: txs.clone(), uncles: vec![hdr(9)] };
    let body_rlp = quorum_rlp::encode(&body);
    let hashes = vec![hash(0xdeadc0de), hash(0xfeedbeef), hash(7)];
    let receipts = vec![
        Receipt {
            status: 0,
            cumulative_gas_used: 1,
            bloom: bloom(&[9, 8, 7]),
            logs: vec![Log { address: Address::from_slice(&[0x11]), topics: vec![hash(0xdead), hash(0xbeef)], data: vec![1, 0, 0xff], ..Default::default() }],
            tx_hash: hashes[0],
            contract_address: Address::from_slice(&[1, 0x11, 0x11]),
            gas_used: 111111,
            ..Default::default()
        },
        Receipt { status: 1, cumulative_gas_used: 21000, gas_used: 21000, ..Default::default() },
        Receipt { post_state: hash(0xaabbcc).0.to_vec(), cumulative_gas_used: 5, ..Default::default() },
        Receipt { tx_type: 1, status: 1, cumulative_gas_used: 77, bloom: bloom(&[5]), logs: vec![Log { address: Address::from_slice(&[0x22]), topics: vec![hash(3)], data: vec![], ..Default::default() }], gas_used: 77, ..Default::default() },
    ];
    let mut receipts_rlp = Vec::new();
    quorum_rlp::encode_slice(&mut receipts_rlp, &receipts);
    let block = Block::new_with_header(&hdr(5)).with_body(&txs, &[hdr(6)]);
    let fid = forkid::ID { hash: [0xde, 0xad, 0xbe, 0xef], next: 12345 };

    add("Status", &StatusPacket { protocol_version: 66, network_id: 1337, td: U256::from(1u64) << 70, head: hash(1), genesis: hash(2), fork_id: ForkId(fid) });
    add("NewBlockHashes", &NewBlockHashesPacket(vec![NewBlockHash { hash: hash(1), number: 1 }, NewBlockHash { hash: hash(2), number: 1 << 40 }]));
    add("Transactions", &TransactionsPacket(txs.clone()));
    add("NewBlock", &NewBlockPacket { block, td: U256::from(0xabcdefu64) });
    add("NewPooledTransactionHashes", &NewPooledTransactionHashesPacket(hashes.clone()));

    // each of the following in the eth/65 (bare) and eth/66 (request id) framing
    fn both<T: Encodable + Clone>(add: &mut dyn FnMut(&str, &dyn Encodable), name: &str, id: u64, v: T) {
        add(&format!("{name}/65"), &v);
        add(&format!("{name}/66"), &Packet66 { request_id: id, packet: v });
    }
    both(&mut add, "GetBlockHeaders/hash", 1111, GetBlockHeadersPacket { origin: HashOrNumber { hash: hashes[0], number: 0 }, amount: 5, skip: 6, reverse: true });
    both(&mut add, "GetBlockHeaders/number", 1 << 40, GetBlockHeadersPacket { origin: HashOrNumber { hash: Hash::default(), number: 1 << 33 }, amount: 1024, skip: 0, reverse: false });
    both(&mut add, "BlockHeaders", 1111, BlockHeadersPacket(headers));
    both(&mut add, "GetBlockBodies", 1111, GetBlockBodiesPacket(hashes.clone()));
    both(&mut add, "BlockBodies", 1111, BlockBodiesPacket(vec![body, Body::default()]));
    both(&mut add, "BlockBodiesRLP", 1111, RawList(vec![body_rlp]));
    both(&mut add, "GetNodeData", 1111, GetNodeDataPacket(hashes.clone()));
    both(&mut add, "NodeData", 1111, NodeDataPacket(vec![vec![0xde, 0xad], vec![], vec![0; 100]]));
    both(&mut add, "GetReceipts", 1111, GetReceiptsPacket(hashes.clone()));
    both(&mut add, "Receipts", 1111, ReceiptsPacket(vec![receipts, vec![]]));
    both(&mut add, "ReceiptsRLP", 1111, RawList(vec![receipts_rlp]));
    both(&mut add, "GetPooledTransactions", 1111, GetPooledTransactionsPacket(hashes.clone()));
    both(&mut add, "PooledTransactions", 1111, TransactionsPacket(txs));
    both(&mut add, "PooledTransactionsRLP", 1111, RawList(tx_rlps));

    // snap/1 messages
    use snap::*;
    let rv = |s: &str| quorum_rlp::RawValue(from_hex(s));
    add("snap/GetAccountRange", &GetAccountRangePacket { id: 1 << 40, root: hash(1), origin: hash(2), limit: hash(3), bytes: 2 << 20 });
    add(
        "snap/AccountRange",
        &AccountRangePacket {
            id: 7,
            accounts: vec![AccountData { hash: hash(1), body: rv("c3010203") }, AccountData { hash: hash(2), body: rv("80") }],
            proof: vec![vec![1, 2, 3], vec![], vec![0; 40]],
        },
    );
    add("snap/AccountRange/empty", &AccountRangePacket { id: 8, ..Default::default() });
    add(
        "snap/GetStorageRanges",
        &GetStorageRangesPacket { id: 9, root: hash(1), accounts: vec![hash(2), hash(3)], origin: hash(4).0.to_vec(), limit: vec![0xff, 0xee], bytes: 1000 },
    );
    add("snap/GetStorageRanges/empty", &GetStorageRangesPacket { id: 10, root: hash(1), ..Default::default() });
    add(
        "snap/StorageRanges",
        &StorageRangesPacket {
            id: 11,
            slots: vec![
                SlotList(vec![StorageData { hash: hash(1), body: vec![1] }, StorageData { hash: hash(2), body: vec![2, 3] }]),
                SlotList(vec![]),
                SlotList(vec![StorageData { hash: hash(9), body: vec![] }]),
            ],
            proof: vec![vec![9, 9], vec![8]],
        },
    );
    add("snap/GetByteCodes", &GetByteCodesPacket { id: 12, hashes: vec![hash(1), hash(2)], bytes: 5000 });
    add("snap/ByteCodes", &ByteCodesPacket { id: 13, codes: vec![vec![0x60, 0x00], vec![], vec![0; 300]] });
    add(
        "snap/GetTrieNodes",
        &GetTrieNodesPacket { id: 14, root: hash(5), paths: vec![ByteList(vec![vec![1, 2]]), ByteList(vec![vec![3], vec![4, 5], vec![]])], bytes: 4096 },
    );
    add("snap/TrieNodes", &TrieNodesPacket { id: 15, nodes: vec![vec![1], vec![], vec![0; 70]] });
    out
}

fn run_go(oracle: &str, args: &[&str], stdin: &str) -> String {
    let mut c = Command::new(oracle).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("run ethvec");
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "ethvec {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn parse(s: &str) -> BTreeMap<String, String> {
    s.lines().filter_map(|l| l.split_once(' ')).map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

/// Decodes `bytes` as the Rust type of the message `name` and re-encodes it.
fn rust_roundtrip(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    fn rt<T: Decodable + Encodable>(b: &[u8]) -> Result<Vec<u8>, String> {
        quorum_rlp::decode::<T>(b).map(|v| quorum_rlp::encode(&v)).map_err(|e| e.to_string())
    }
    fn rt66<T: Decodable + Encodable>(b: &[u8]) -> Result<Vec<u8>, String> {
        rt::<Packet66<T>>(b)
    }
    if let Some(rest) = name.strip_prefix("snap/") {
        use snap::*;
        return match rest.split('/').next().unwrap() {
            "GetAccountRange" => rt::<GetAccountRangePacket>(bytes),
            "AccountRange" => rt::<AccountRangePacket>(bytes),
            "GetStorageRanges" => rt::<GetStorageRangesPacket>(bytes),
            "StorageRanges" => rt::<StorageRangesPacket>(bytes),
            "GetByteCodes" => rt::<GetByteCodesPacket>(bytes),
            "ByteCodes" => rt::<ByteCodesPacket>(bytes),
            "GetTrieNodes" => rt::<GetTrieNodesPacket>(bytes),
            "TrieNodes" => rt::<TrieNodesPacket>(bytes),
            _ => panic!("unknown snap message {name}"),
        };
    }
    let is66 = name.ends_with("/66");
    let base = name.split('/').next().unwrap();
    macro_rules! pick {
        ($t:ty) => {
            if is66 {
                rt66::<$t>(bytes)
            } else {
                rt::<$t>(bytes)
            }
        };
    }
    match base {
        "Status" => rt::<StatusPacket>(bytes),
        "NewBlockHashes" => rt::<NewBlockHashesPacket>(bytes),
        "Transactions" => rt::<TransactionsPacket>(bytes),
        "NewBlock" => rt::<NewBlockPacket>(bytes),
        "NewPooledTransactionHashes" => rt::<NewPooledTransactionHashesPacket>(bytes),
        "GetBlockHeaders" => pick!(GetBlockHeadersPacket),
        "BlockHeaders" => pick!(BlockHeadersPacket),
        "GetBlockBodies" => pick!(GetBlockBodiesPacket),
        "BlockBodies" => pick!(BlockBodiesPacket),
        "BlockBodiesRLP" | "ReceiptsRLP" | "PooledTransactionsRLP" => pick!(RawList),
        "GetNodeData" => pick!(GetNodeDataPacket),
        "NodeData" => pick!(NodeDataPacket),
        "GetReceipts" => pick!(GetReceiptsPacket),
        "Receipts" => pick!(ReceiptsPacket),
        "GetPooledTransactions" => pick!(GetPooledTransactionsPacket),
        "PooledTransactions" => pick!(TransactionsPacket),
        _ => panic!("unknown message {name}"),
    }
}

/// The malformed inputs: all must be rejected by both decoders (or decoded identically).
fn malformed_cases() -> Vec<(&'static str, String)> {
    let cases: Vec<(&str, String)> = vec![
        // origin of 5 bytes: "invalid input size 5 for origin"
        ("GetBlockHeaders/65", "c985aabbccddee0500".to_string() + "80"),
        // origin of 33 bytes
        ("GetBlockHeaders/65", format!("e6a1{}0500{}", "11".repeat(33), "80").replace("e6a1", "e7a1")),
        // trailing element missing
        ("GetBlockHeaders/65", "c3820457".to_string()),
        // not a list
        ("GetBlockBodies/65", "80".to_string()),
        ("Status", "c0".to_string()),
        // oversized length prefix
        ("BlockHeaders/65", "f9ffff".to_string()),
        // wrong inner type
        ("GetBlockBodies/65", format!("e1a0{}", "11".repeat(31))),
        ("GetBlockBodies/66", "c20102".to_string()),
    ];
    // a receipt whose status/post-state field is neither 0, 1 nor 32 bytes
    let bad_receipt = Receipt { post_state: from_hex("aabbcc"), cumulative_gas_used: 5, ..Default::default() };
    cases.into_iter().chain([("Receipts/65", hex::encode(quorum_rlp::encode(&ReceiptsPacket(vec![vec![bad_receipt]]))))]).collect()
}

fn malformed_input(cases: &[(&str, String)]) -> String {
    cases.iter().map(|(n, h)| format!("{n} {h}\n")).collect()
}

fn check_malformed(cases: &[(&str, String)], go: &[String]) {
    assert_eq!(go.len(), cases.len());
    for ((name, h), g) in cases.iter().zip(go) {
        let r = rust_roundtrip(name, &from_hex(h));
        let go_err = g.split_once(" ERR ").map(|x| x.1.to_string());
        match (&r, &go_err) {
            (Err(re), Some(ge)) => println!("{name} {h}: go={ge:?} rust={re:?}"),
            (Ok(_), Some(ge)) => panic!("{name} {h}: Go rejects ({ge}) but Rust accepts"),
            (Err(re), None) => panic!("{name} {h}: Go accepts ({g}) but Rust rejects ({re})"),
            (Ok(a), None) => assert_eq!(g.split_once(' ').unwrap().1, hex::encode(a)),
        }
    }
}

// ---- against the checked-in vector files: no Go needed, reproducible at any commit ----

#[test]
fn fixed_encodings_match_the_checked_in_go_vectors() {
    let rust = fixtures();
    let go = parse(&std::fs::read_to_string(vector_file("encodings.txt")).expect("tests/oracle/vectors/encodings.txt"));
    assert_eq!(go.len(), rust.len(), "different message counts: file {:?}", go.keys().collect::<Vec<_>>());
    for (name, enc) in &rust {
        let want = go.get(name).unwrap_or_else(|| panic!("the vector file has no fixture {name}"));
        assert_eq!(&hex::encode(enc), want, "encoding of {name} differs from the Go vector");
    }
    // Rust decodes + re-encodes what Go wrote
    for (name, h) in &go {
        let again = rust_roundtrip(name, &from_hex(h)).unwrap_or_else(|e| panic!("Rust cannot decode Go's {name}: {e}"));
        assert_eq!(&hex::encode(again), h, "Rust decode+encode of Go {name} differs");
    }
    println!("{} messages byte-identical to the checked-in Go vectors", rust.len());
}

#[test]
fn fixed_malformed_messages_are_rejected_like_the_checked_in_go_answers() {
    let cases = malformed_cases();
    let go: Vec<String> = std::fs::read_to_string(vector_file("malformed.txt")).expect("tests/oracle/vectors/malformed.txt").lines().map(|s| s.to_string()).collect();
    check_malformed(&cases, &go);
}

// ---- against the live oracle built from tests/oracle ----

#[test]
fn encodings_match_go_for_every_message() {
    let Some(oracle) = oracle() else { return };
    let rust = fixtures();
    let out = run_go(&oracle, &[], "");
    check_or_regen("encodings.txt", &out);
    let go = parse(&out);
    assert_eq!(go.len(), rust.len(), "different message counts: go {:?}", go.keys().collect::<Vec<_>>());
    for (name, enc) in &rust {
        let want = go.get(name).unwrap_or_else(|| panic!("Go has no fixture {name}"));
        assert_eq!(&hex::encode(enc), want, "encoding of {name} differs from Go");
    }
    println!("{} messages byte-identical to Go", rust.len());
}

#[test]
fn go_decodes_rust_encodings_and_rust_decodes_go_encodings() {
    let Some(oracle) = oracle() else { return };
    let rust = fixtures();
    // Go decodes + re-encodes what Rust wrote
    let input: String = rust.iter().map(|(n, e)| format!("{n} {}\n", hex::encode(e))).collect();
    let back = parse(&run_go(&oracle, &["decode"], &input));
    for (name, enc) in &rust {
        assert_eq!(back.get(name), Some(&hex::encode(enc)), "Go decode+encode of Rust {name} differs");
    }
    // Rust decodes + re-encodes what Go wrote
    let go = parse(&run_go(&oracle, &[], ""));
    for (name, h) in &go {
        let bytes = from_hex(h);
        let again = rust_roundtrip(name, &bytes).unwrap_or_else(|e| panic!("Rust cannot decode Go's {name}: {e}"));
        assert_eq!(&hex::encode(again), h, "Rust decode+encode of Go {name} differs");
    }
}

#[test]
fn malformed_messages_rejected_like_go() {
    let Some(oracle) = oracle() else { return };
    let cases = malformed_cases();
    let out = run_go(&oracle, &["decode"], &malformed_input(&cases));
    check_or_regen("malformed.txt", &out);
    let go: Vec<String> = out.lines().map(|s| s.to_string()).collect();
    check_malformed(&cases, &go);
}

#[test]
fn origin_with_hash_and_number_cannot_be_encoded() {
    let o = HashOrNumber { hash: hash(1), number: 314 };
    assert!(o.check().is_err());
}

