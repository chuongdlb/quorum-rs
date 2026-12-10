//! Rule 10/11: the Rust `geth` answers like Go on copies of the Go-produced datadirs
//! (`acceptance/compat`), and `geth init` writes a chaindata the Go geth accepts.
//!
//! The datadir archives and the Go binary live at their real locations
//! (`quorum-rs-toolchain/scratch/auditor/datadirs`, `quorum-rs-toolchain/gobin`); a missing
//! archive, binary or expected file FAILS the test. `QUORUM_NO_GO_ORACLE=1` skips them and says so.

use std::path::{Path, PathBuf};
use std::process::Command;

const GO_GETH: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/geth";
const GEN: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/inputs/gen1";

fn skipped(what: &str) -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        // written to the real stderr so that it shows even though the test harness captures `eprintln!`
        use std::io::Write;
        let _ = writeln!(std::io::stderr(), "SKIPPED {what}: QUORUM_NO_GO_ORACLE=1 (the Go oracle and the datadir archives are not used)");
        return true;
    }
    false
}

fn geth_dir() -> PathBuf {
    Path::new(env!("CARGO_BIN_EXE_geth")).parent().unwrap().to_path_buf()
}

fn replay(id: &str) {
    if skipped(&format!("compat replay {id}")) {
        return;
    }
    let driver = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/compat_replay.py");
    let out = Command::new("python3").arg(&driver).args(["--id", id, "--candidate"]).arg(geth_dir()).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "compat replay {id} failed (exit {:?}):\n{stdout}\n{}", out.status.code(), String::from_utf8_lossy(&out.stderr));
    // every answer is compared (admin_nodeInfo `protocols` excepted, see the driver), including debug_traceTransaction
    assert!(stdout.contains("\"pass\": true"), "{stdout}");
}

#[test]
fn replay_d1_clique_freezer() {
    replay("D1-clique-freezer");
}
#[test]
fn replay_d2_qbft_full_snap() {
    replay("D2-qbft-full-snap");
}
#[test]
fn replay_d3_ibft() {
    replay("D3-ibft");
}
#[test]
fn replay_d5_private() {
    replay("D5-private-pe");
}
#[test]
fn replay_d6_mps() {
    replay("D6-mps");
}
#[test]
fn replay_d7_archive() {
    replay("D7-qbft-archive");
}
#[test]
fn replay_d8_nosnap() {
    replay("D8-qbft-nosnap");
}
#[test]
fn replay_d9_unclean() {
    replay("D9-qbft-unclean");
}
#[test]
fn replay_d9b_unclean_snap() {
    replay("D9b-qbft-unclean-snap");
}
#[test]
fn replay_d10_keystore_txjournal() {
    replay("D10-keystore-txjournal");
}

fn tmp(name: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("quorum-geth-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    p
}

fn inspect(datadir: &Path) -> String {
    let o = Command::new(GO_GETH).args(["--datadir"]).arg(datadir).args(["--ipcdisable", "db", "inspect"]).env("PRIVATE_CONFIG", "ignore").output().expect("run go geth");
    assert!(o.status.success(), "go db inspect failed: {}", String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).lines().filter(|l| l.starts_with('|')).collect::<Vec<_>>().join("\n")
}

/// `geth init` of the Rust binary and of Go give the same genesis hash and the same chaindata
/// content (`db inspect`: item counts and byte sizes of every category), and Go opens it.
#[test]
fn init_matches_go() {
    if skipped("geth init vs Go") {
        return;
    }
    assert!(Path::new(GO_GETH).exists(), "Go oracle missing: {GO_GETH}");
    for g in ["genesis-qbft1.json", "genesis-clique.json", "genesis-ibft1.json", "genesis-qbft1-private.json"] {
        let genesis = Path::new(GEN).join(g);
        assert!(genesis.exists(), "genesis input missing: {}", genesis.display());
        let (r, o) = (tmp("r"), tmp("o"));
        let ro = Command::new(env!("CARGO_BIN_EXE_geth")).arg("--datadir").arg(&r).arg("init").arg(&genesis).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert!(ro.status.success(), "rust init: {}", String::from_utf8_lossy(&ro.stderr));
        let go = Command::new(GO_GETH).arg("--datadir").arg(&o).arg("init").arg(&genesis).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert!(go.status.success(), "go init: {}", String::from_utf8_lossy(&go.stderr));
        // the log line prints the (shortened) genesis hash: `hash=1a2629..824f5b`
        let hash = |b: &[u8]| String::from_utf8_lossy(b).lines().find(|l| l.contains("Successfully wrote genesis state") && l.contains("chaindata")).and_then(|l| l.split("hash=").nth(1)).map(|h| h.split_whitespace().next().unwrap_or("").to_string()).unwrap_or_default();
        let (rh, oh) = (hash(&ro.stderr), hash(&go.stderr));
        // Go prints the terminal string (`1a2629..824f5b`), Rust the full hash
        let full = rh.trim_start_matches("0x");
        assert!(full.len() == 64 && oh == format!("{}..{}", &full[..6], &full[58..]), "{g}: genesis hash rust {rh:?} go {oh:?}");
        let (ri, oi) = (inspect(&r), inspect(&o));
        assert!(ri.lines().count() > 5, "{g}: db inspect printed no table: {ri:?}");
        assert_eq!(ri, oi, "{g}: db inspect differs");
        // Go opens the chain the Rust init wrote and serves the same bytes as from its own init
        let (re, oe) = (tmp("re").with_extension("rlp"), tmp("oe").with_extension("rlp"));
        for (dir, out) in [(&r, &re), (&o, &oe)] {
            let e = Command::new(GO_GETH).arg("--datadir").arg(dir).args(["--ipcdisable", "export"]).arg(out).env("PRIVATE_CONFIG", "ignore").output().unwrap();
            assert!(e.status.success(), "{g}: go export: {}", String::from_utf8_lossy(&e.stderr));
        }
        assert!(std::fs::metadata(&re).map(|m| m.len() > 0).unwrap_or(false), "{g}: empty export");
        assert_eq!(sha(&re), sha(&oe), "{g}: Go exports a different chain from the Rust-initialised datadir");
        let _ = std::fs::remove_file(&re);
        let _ = std::fs::remove_file(&oe);
        let _ = std::fs::remove_dir_all(&r);
        let _ = std::fs::remove_dir_all(&o);
    }
}

const ARCHIVES: &str = "/Users/henry/source/quorum-rs-toolchain/scratch/auditor/datadirs";

fn sha(p: &Path) -> String {
    let o = Command::new("shasum").args(["-a", "256"]).arg(p).output().expect("shasum");
    String::from_utf8_lossy(&o.stdout).split_whitespace().next().unwrap_or("").to_string()
}

/// `geth export` writes the same bytes as Go (whole chain and a range), and `geth import` of the
/// Go export gives a chain that Go exports to the same bytes again.
#[test]
fn export_import_match_go() {
    if skipped("geth export/import vs Go") {
        return;
    }
    let archive = Path::new(ARCHIVES).join("D2-qbft-full-snap.tar.gz");
    assert!(archive.exists(), "datadir archive missing: {}", archive.display());
    assert!(Path::new(GO_GETH).exists(), "Go oracle missing: {GO_GETH}");
    let work = tmp("exp");
    std::fs::create_dir_all(&work).unwrap();
    let (a, b) = (work.join("a"), work.join("b"));
    for d in [&a, &b] {
        std::fs::create_dir_all(d).unwrap();
        assert!(Command::new("tar").arg("-xzf").arg(&archive).arg("-C").arg(d).status().unwrap().success());
    }
    let data = |d: &Path| d.join("D2-qbft-full-snap").join("data");
    let common = ["--networkid", "2026", "--ipcdisable", "--nodiscover"];
    let run = |bin: &str, datadir: &Path, extra: &[&str]| {
        let o = Command::new(bin).arg("--datadir").arg(datadir).args(common).args(extra).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert!(o.status.success(), "{bin} {extra:?}: {}", String::from_utf8_lossy(&o.stderr));
    };
    let (rf, gf) = (work.join("rust.rlp"), work.join("go.rlp"));
    run(env!("CARGO_BIN_EXE_geth"), &data(&a), &["export", rf.to_str().unwrap()]);
    run(GO_GETH, &data(&b), &["export", gf.to_str().unwrap()]);
    assert_eq!(sha(&rf), sha(&gf), "full export differs");
    let (rr, gr) = (work.join("rust-r.rlp"), work.join("go-r.rlp"));
    run(env!("CARGO_BIN_EXE_geth"), &data(&a), &["export", rr.to_str().unwrap(), "10", "20"]);
    run(GO_GETH, &data(&b), &["export", gr.to_str().unwrap(), "10", "20"]);
    assert_eq!(sha(&rr), sha(&gr), "range export differs");
    // import the Go export with the Rust binary into a Rust-initialised datadir, Go re-exports it
    let imp = work.join("imp");
    let genesis = Path::new(GEN).join("genesis-qbft1.json");
    assert!(Command::new(env!("CARGO_BIN_EXE_geth")).arg("--datadir").arg(&imp).arg("init").arg(&genesis).env("PRIVATE_CONFIG", "ignore").output().unwrap().status.success());
    run(env!("CARGO_BIN_EXE_geth"), &imp, &["import", gf.to_str().unwrap()]);
    let re = work.join("re.rlp");
    run(GO_GETH, &imp, &["export", re.to_str().unwrap()]);
    assert_eq!(sha(&re), sha(&gf), "Go's re-export of the Rust-imported chain differs");
    let _ = std::fs::remove_dir_all(&work);
}

/// The TOML Go's own `dumpconfig` writes loads in the Rust binary, and every field the Rust
/// `dumpconfig` writes has the value Go wrote (the fields the port supports).
#[test]
fn go_dumpconfig_loads() {
    if skipped("go dumpconfig loads") {
        return;
    }
    assert!(Path::new(GO_GETH).exists(), "Go oracle missing: {GO_GETH}");
    let dir = tmp("dumpconfig");
    std::fs::create_dir_all(&dir).unwrap();
    let go = Command::new(GO_GETH)
        .arg("--datadir")
        .arg(dir.join("d"))
        .args(["--networkid", "4242", "--cache", "1500", "--http", "--http.port", "9999", "--txpool.pricelimit", "7", "--nodiscover", "dumpconfig"])
        .env("PRIVATE_CONFIG", "ignore")
        .env("HOME", &dir)
        .output()
        .unwrap();
    assert!(go.status.success(), "{}", String::from_utf8_lossy(&go.stderr));
    let go_toml = dir.join("go.toml");
    std::fs::write(&go_toml, &go.stdout).unwrap();
    let rs = Command::new(env!("CARGO_BIN_EXE_geth")).arg("--config").arg(&go_toml).arg("--datadir").arg(dir.join("d")).arg("dumpconfig").env("PRIVATE_CONFIG", "ignore").env("HOME", &dir).output().unwrap();
    assert!(rs.status.success(), "rust could not load Go's dumpconfig: {}", String::from_utf8_lossy(&rs.stderr));
    let parse = |b: &[u8]| String::from_utf8_lossy(b).parse::<toml::Table>().expect("toml");
    let (g, r) = (parse(&go.stdout), parse(&rs.stdout));
    // every key the Rust dump has is in Go's dump with the same value
    fn cmp(path: &str, g: &toml::Table, r: &toml::Table, checked: &mut usize) {
        for (k, v) in r {
            let gv = g.get(k).unwrap_or_else(|| panic!("{path}{k}: Rust writes a key Go does not"));
            match (gv, v) {
                (toml::Value::Table(gt), toml::Value::Table(rt)) => cmp(&format!("{path}{k}."), gt, rt, checked),
                (a, b) if a.is_float() || b.is_float() => {
                    assert_eq!(a.as_float(), b.as_float(), "{path}{k}");
                    *checked += 1;
                }
                (a, b) => {
                    assert_eq!(a, b, "{path}{k}");
                    *checked += 1;
                }
            }
        }
    }
    let mut checked = 0;
    cmp("", &g, &r, &mut checked);
    assert!(checked >= 36, "only {checked} values compared");
    assert_eq!(r["Eth"]["NetworkId"].as_integer(), Some(4242));
    assert_eq!(r["Node"]["HTTPPort"].as_integer(), Some(9999));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The write paths of the API (sendTransaction, signing, filters, txpool, resend) answer like Go
/// on a copy of D2, including the methods that need the miner's pending block (`pending` tag,
/// no-gas estimation): the allow-list of differing methods is empty.
#[test]
fn write_paths_match_go() {
    if skipped("write paths vs Go") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_write_paths.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["compared"], 56, "{last}");
    assert_eq!(v["diffs"], serde_json::json!([]), "{}", String::from_utf8_lossy(&out.stderr));
}

/// `eth_subscribe` (newHeads, logs, newPendingTransactions) of a mining node on a copy of D1
/// has the same envelope, keys and value shapes as Go's, and the same values for the fields that do
/// not depend on the time of mining.
#[test]
fn subscriptions_match_go() {
    if skipped("eth_subscribe vs Go") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_subscribe.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["diffs"], serde_json::json!([]), "{}", String::from_utf8_lossy(&out.stderr));
    for k in ["newHeads", "logs", "pending"] {
        assert!(v["got"][k][0].as_u64().unwrap() > 0 && v["got"][k][1].as_u64().unwrap() > 0, "{k}: {last}");
    }
}

/// `eth_sendTransactionAsync` callbacks (numeric id, string id, notification without id, explicit `"id":null`, failure)
/// are byte-identical to Go's. In Go the panic on a context without an id is not reachable from
/// RPC: `runMethod` always stores `&msg.ID`, which is empty for a notification.
#[test]
fn send_transaction_async_callbacks_match_go() {
    if skipped("sendTransactionAsync callbacks vs Go") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_async.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["n"], serde_json::json!([5, 5]), "{last}");
    assert_eq!(v["diffs"], serde_json::json!([]), "{}", String::from_utf8_lossy(&out.stderr));
    // the notification's body has no id
    assert!(v["callbacks"][2][1].as_str().unwrap().starts_with("{\"txHash\""), "{last}");
}

/// A genesis without clique/istanbul/ibft/qbft (plain ethash) and no `--raft`: Go's
/// `quorumValidateConsensus` is fatal ("Consensus not specified. Exiting!!"), also with `--mine`,
/// so `--mine` on ethash cannot be run on Quorum. The Rust binary must stop the same way.
#[test]
fn consensus_not_specified_is_fatal_like_go() {
    if skipped("consensus not specified vs Go") {
        return;
    }
    let genesis = r#"{"config":{"chainId":1337,"homesteadBlock":0,"eip150Block":0,"eip155Block":0,"eip158Block":0,"byzantiumBlock":0,"constantinopleBlock":0,"petersburgBlock":0,"istanbulBlock":0},"difficulty":"0x1","gasLimit":"0x47b760","alloc":{}}"#;
    let gpath = tmp("ns-genesis").with_extension("json");
    std::fs::write(&gpath, genesis).unwrap();
    let mut results = Vec::new();
    for (label, bin) in [("go", GO_GETH), ("rust", env!("CARGO_BIN_EXE_geth"))] {
        assert!(Path::new(bin).exists(), "missing {bin}");
        let d = tmp(&format!("ns-{label}"));
        let i = Command::new(bin).arg("--datadir").arg(&d).arg("init").arg(&gpath).env("PRIVATE_CONFIG", "ignore").output().unwrap();
        assert!(i.status.success(), "{label} init: {}", String::from_utf8_lossy(&i.stderr));
        let o = Command::new(bin)
            .arg("--datadir").arg(&d)
            .args(["--nodiscover", "--ipcdisable", "--nat", "none", "--networkid", "1337", "--port", "0", "--mine", "--miner.threads", "1", "--miner.etherbase", "0x0000000000000000000000000000000000000001", "--nousb"])
            .env("PRIVATE_CONFIG", "ignore")
            .output().unwrap();
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        results.push((label, o.status.code(), err.lines().any(|l| l.contains("Fatal: Consensus not specified. Exiting!!"))));
        let _ = std::fs::remove_dir_all(&d);
    }
    let _ = std::fs::remove_file(&gpath);
    assert_eq!(results[0].1, results[1].1, "exit codes differ: {results:?}");
    assert!(results.iter().all(|r| r.2 && r.1 != Some(0)), "{results:?}");
}

/// The `eth` service's debug API (dumpBlock, privateStateRoot, defaultStateRoot, accountRange,
/// dumpAddress, preimage, getBadBlocks, storageRangeAt, getModifiedAccountsBy*) answers like Go on the private (D5) and the MPS (D6) datadirs, for the
/// default PSI and for PS1/PS2, at latest, past, pending and missing blocks (errors included).
#[test]
fn eth_debug_api_matches_go() {
    if skipped("eth debug API vs Go") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_debug.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let last = stdout.lines().last().unwrap_or("");
    let v: serde_json::Value = serde_json::from_str(last).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["diffs"], serde_json::json!(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(v["answers"].as_u64().unwrap() > 100, "{last}");
}

/// Every method of the public API services of the Go sources (`func (x *PublicXxxAPI) Method`
/// of internal/ethapi, eth, eth/filters, miner) exists on the Rust node. The only Go method that
/// is a Gap is `debug_printBlock` (a `spew` dump of the Go struct, not reproducible).
#[test]
fn every_go_rpc_method_exists() {
    if skipped("RPC method presence vs Go sources") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_methods.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert!(v["methods"].as_u64().unwrap() > 100, "{stdout}");
    assert_eq!(v["missing"], serde_json::json!(["debug_printBlock"]), "{stdout}");
}

/// A single Rust validator crosses the validator-contract transition (block 20) of the auditor's
/// genesis-qbft4contract and keeps sealing: the BFT engine reaches the contract through the node's
/// own `eth_call` (Go `RegisterEthService`: `cfg.Istanbul.Client = ethclient.NewClient(...)`).
/// Without that client the node stops at block 20 with "invalid validator smart contract".
#[test]
fn qbft_validator_contract_transition_keeps_sealing() {
    if skipped("QBFT contract transition (needs the auditor's interop inputs)") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_contract_transition.py");
    let out = Command::new("python3").arg(&script).arg(geth_dir()).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert!(v["head"].as_u64().unwrap() >= 30, "{stdout}");
    assert_eq!(v["validators"], serde_json::json!(["0xcbad4513dd85131c804fc2b0d494b29aa0073ac4"]), "{stdout}");
    assert!(v["sealed_after_transition"].as_u64().unwrap() >= 10, "{stdout}");
    assert_eq!(v["log_errors"], serde_json::json!([]), "{stdout}");
}

/// A Rust geth that starts on an empty datadir with `--syncmode fast` syncs the 3000 block clique
/// chain of a Go node (state sync of the pivot, then full blocks): hashes, state roots and receipt
/// roots of every height, head state reads and `eth_syncing` equal Go's. The log must show the state sync.
#[test]
fn fast_sync_from_a_go_node_matches_go() {
    if skipped("fast sync against the Go node") {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_fast_sync.py");
    let work = std::env::temp_dir().join(format!("geth-fast-{}", std::process::id()));
    let out = Command::new("python3").arg(&script).arg(geth_dir()).arg(&work).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let _ = std::fs::remove_dir_all(&work);
    assert!(out.status.success(), "{stdout}{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["verdict"], "PASS", "{stdout}");
    assert!(v["checks"].as_u64().unwrap() >= 6, "{stdout}");
    assert!(!v["fast_sync_log"].as_array().unwrap().is_empty(), "{stdout}");
}

/// Runs `smoke_snap_sync.py <scenario>`: the interop row I-SYNC-SNAP with the Rust geth as the
/// `--syncmode snap` syncer (the row's checks: same hash/root/receipts at every height, head state
/// proofs/balances/calls, no state below the pivot of an archive syncer).
fn snap_sync_scenario(scenario: &str) {
    if skipped(&format!("snap sync scenario {scenario}")) {
        return;
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/smoke_snap_sync.py");
    let work = std::env::temp_dir().join(format!("geth-snap-{scenario}-{}", std::process::id()));
    let out = Command::new("python3").arg(&script).arg(scenario).arg(geth_dir()).arg(&work).output().expect("run python3");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{stdout}{}\nworkdir kept at {}", String::from_utf8_lossy(&out.stderr), work.display());
    let _ = std::fs::remove_dir_all(&work);
    let v: serde_json::Value = serde_json::from_str(stdout.lines().last().unwrap_or("")).unwrap_or_else(|e| panic!("{e}: {stdout}"));
    assert_eq!(v["verdict"], "PASS", "{stdout}");
    assert!(v["checks"].as_u64().unwrap() >= 6, "{stdout}");
}

/// A Rust geth started on an empty datadir with `--syncmode snap` snap-syncs the 3000 block clique
/// chain of a Go signer (the interop row I-SYNC-SNAP with Rust as the syncer).
#[test]
fn snap_sync_from_a_go_node_matches_go() {
    snap_sync_scenario("go-source");
}

/// The same with a Rust signer as the source (Rust serves `snap/1` to Rust).
#[test]
fn snap_sync_from_a_rust_node_matches_go() {
    snap_sync_scenario("rust-source");
}

/// The Rust syncer is stopped while its snap sync is under way (pending account tasks persisted
/// in `SnapshotSyncStatus`, read with Go's `db get`) and started again on the same datadir: the
/// sync resumes and ends with the same chain and state as the source.
#[test]
fn snap_sync_resumes_after_a_restart() {
    snap_sync_scenario("resume");
}
