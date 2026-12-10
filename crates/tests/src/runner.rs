//! Fixture suites as run by `go test ./tests/`: `TestState` and `TestVM` with the same skip
//! lists and the same leaf test ids as `go test -json`.

use crate::matcher::{TestMatcher, UniqueNames};
use crate::state_test_util::StateTest;
use crate::vm_test_util::VmTest;
use quorum_vm::interpreter::Config as VmConfig;
use serde_json::Value;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    Pass,
    Skip,
    Fail,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Pass => "pass",
            Outcome::Skip => "skip",
            Outcome::Fail => "fail",
        }
    }
}

/// One leaf test: `go test` id, outcome, skip reason / failure text.
#[derive(Clone, Debug)]
pub struct LeafResult {
    pub id: String,
    pub outcome: Outcome,
    pub reason: String,
}

fn leaf(id: String, outcome: Outcome, reason: impl Into<String>) -> LeafResult {
    LeafResult { id, outcome, reason: reason.into() }
}

/// What a worker does for one file.
struct Job {
    /// unique go test name of the file (`TestState/<this>`)
    name: String,
    /// name used for patterns (`name` before uniquing)
    pattern_name: String,
    path: PathBuf,
}

fn state_matcher() -> TestMatcher {
    let mut st = TestMatcher::new();
    // Long tests:
    st.slow(r"^stAttackTest/ContractCreationSpam");
    st.slow(r"^stBadOpcode/badOpcodes");
    st.slow(r"^stPreCompiledContracts/modexp");
    st.slow(r"^stQuadraticComplexityTest/");
    st.slow(r"^stStaticCall/static_Call50000");
    st.slow(r"^stStaticCall/static_Return50000");
    st.slow(r"^stSystemOperationsTest/CallRecursiveBomb");
    st.slow(r"^stTransactionTest/Opcodes_TransactionInit");

    // Very time consuming
    st.skip_load(r"^stTimeConsuming/");

    // Uses 1GB RAM per tested fork
    st.skip_load(r"^stStaticCall/static_Call1MB");
    st
}

fn vm_matcher() -> TestMatcher {
    let mut vmt = TestMatcher::new();
    vmt.slow("^vmPerformance");
    vmt.fails(r"^vmSystemOperationsTest.json/createNameRegistrator$", "fails without parallel execution");
    vmt
}

/// Runs `f` on `threads` workers over `jobs`, collecting the results in job order.
fn run_parallel<J: Send + Sync + 'static>(
    jobs: Vec<J>,
    threads: usize,
    f: impl Fn(&J) -> Vec<LeafResult> + Send + Sync + 'static,
) -> Vec<LeafResult> {
    let jobs = Arc::new(jobs);
    let f = Arc::new(f);
    let next = Arc::new(AtomicUsize::new(0));
    let results: Arc<Mutex<Vec<Option<Vec<LeafResult>>>>> = Arc::new(Mutex::new((0..jobs.len()).map(|_| None).collect()));
    let mut handles = Vec::new();
    for _ in 0..threads.max(1) {
        let (jobs, f, next, results) = (jobs.clone(), f.clone(), next.clone(), results.clone());
        let h = std::thread::Builder::new()
            .stack_size(256 << 20)
            .spawn(move || loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= jobs.len() {
                    break;
                }
                let r = f(&jobs[i]);
                results.lock().unwrap()[i] = Some(r);
            })
            .unwrap();
        handles.push(h);
    }
    for h in handles {
        h.join().unwrap();
    }
    let mut out = Vec::new();
    for r in results.lock().unwrap().iter_mut() {
        out.extend(r.take().unwrap());
    }
    out
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        format!("panic: {s}")
    } else if let Some(s) = p.downcast_ref::<String>() {
        format!("panic: {s}")
    } else {
        "panic".to_string()
    }
}

fn read_json(path: &Path) -> Result<serde_json::Map<String, Value>, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let v: Value = serde_json::from_slice(&data).map_err(|e| format!("{e} in file {}", path.display()))?;
    match v {
        Value::Object(m) => Ok(m),
        _ => Err(format!("json: cannot unmarshal non-object into map in file {}", path.display())),
    }
}

/// `TestState`: both roots, each subtest run in the `/trie` and the `/snap` (snapshot tree,
/// journalled afterwards) configurations.
pub fn run_state_tests(roots: &[PathBuf], threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let tm = Arc::new(state_matcher());
    let mut names = UniqueNames::new();
    let mut jobs = Vec::new();
    for dir in roots {
        let files = match tm.walk(dir) {
            Ok(f) => f,
            Err(e) => {
                eprintln!("can't find test files in {}: {e}", dir.display());
                continue;
            }
        };
        for (name, path) in files {
            let uname = names.unique(&name);
            if let Some(f) = filter {
                if !f.is_match(&format!("TestState/{uname}")) {
                    continue;
                }
            }
            jobs.push(Job { name: uname, pattern_name: name, path });
        }
    }
    let tm2 = tm.clone();
    run_parallel(jobs, threads, move |job| run_state_file(&tm2, job))
}

fn run_state_file(tm: &TestMatcher, job: &Job) -> Vec<LeafResult> {
    let file_id = format!("TestState/{}", job.name);
    let (reason, _) = tm.find_skip(&job.pattern_name);
    if !reason.is_empty() {
        return vec![leaf(file_id, Outcome::Skip, reason)];
    }
    if !tm.whitelisted(&job.pattern_name) {
        return vec![leaf(file_id, Outcome::Skip, "Skipped by whitelist")];
    }
    let m = match read_json(&job.path) {
        Ok(m) => m,
        Err(e) => return vec![leaf(file_id, Outcome::Fail, e)],
    };
    let mut keys: Vec<&String> = m.keys().collect();
    keys.sort();
    let mut out = Vec::new();
    let single = keys.len() == 1;
    let mut key_names = UniqueNames::new();
    for key in keys {
        let (prefix, pattern_name) = if single {
            (file_id.clone(), job.pattern_name.clone())
        } else {
            let k = key_names.unique(key);
            let pn = format!("{}/{}", job.pattern_name, key);
            let (r, _) = tm.find_skip(&pn);
            if !r.is_empty() {
                out.push(leaf(format!("{file_id}/{k}"), Outcome::Skip, r));
                continue;
            }
            (format!("{file_id}/{k}"), pn)
        };
        let test = match StateTest::from_value(&m[key]) {
            Ok(t) => t,
            Err(e) => {
                out.push(leaf(prefix, Outcome::Fail, e));
                continue;
            }
        };
        for sub in test.subtests() {
            let k = format!("{}/{}", sub.fork, sub.index);
            let res = catch_unwind(AssertUnwindSafe(|| test.run(&sub, VmConfig::default()).map(|_| ()).map_err(|(_, e)| e)));
            let err = match res {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e),
                Err(p) => Some(panic_text(p)),
            };
            let checked = tm.check_failure(&format!("{pattern_name}/{k}/trie"), err);
            match checked {
                Ok(()) => out.push(leaf(format!("{prefix}/{k}/trie"), Outcome::Pass, "")),
                Err(e) => out.push(leaf(format!("{prefix}/{k}/trie"), Outcome::Fail, e)),
            }
            let res = catch_unwind(AssertUnwindSafe(|| {
                let (snaps, statedb, err) = match test.run_snap(&sub, VmConfig::default(), true) {
                    Ok((snaps, statedb)) => (snaps, Some(statedb), None),
                    Err((snaps, statedb, e)) => (snaps, statedb, Some(e)),
                };
                if let (Some(snaps), Some(statedb)) = (&snaps, &statedb) {
                    let root = statedb.intermediate_root(false);
                    if let Err(e) = snaps.journal(&root) {
                        return Some(e.to_string());
                    }
                }
                err
            }));
            let err = match res {
                Ok(e) => e,
                Err(p) => Some(panic_text(p)),
            };
            match tm.check_failure(&format!("{pattern_name}/{k}/snap"), err) {
                Ok(()) => out.push(leaf(format!("{prefix}/{k}/snap"), Outcome::Pass, "")),
                Err(e) => out.push(leaf(format!("{prefix}/{k}/snap"), Outcome::Fail, e)),
            }
        }
    }
    out
}

/// `TestVM`.
pub fn run_vm_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let tm = Arc::new(vm_matcher());
    let mut names = UniqueNames::new();
    let mut jobs = Vec::new();
    let files = match tm.walk(dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("can't find test files in {}: {e}", dir.display());
            return Vec::new();
        }
    };
    for (name, path) in files {
        let uname = names.unique(&name);
        if let Some(f) = filter {
            if !f.is_match(&format!("TestVM/{uname}")) {
                continue;
            }
        }
        jobs.push(Job { name: uname, pattern_name: name, path });
    }
    let tm2 = tm.clone();
    run_parallel(jobs, threads, move |job| run_vm_file(&tm2, job))
}

fn run_vm_file(tm: &TestMatcher, job: &Job) -> Vec<LeafResult> {
    let file_id = format!("TestVM/{}", job.name);
    let (reason, _) = tm.find_skip(&job.pattern_name);
    if !reason.is_empty() {
        return vec![leaf(file_id, Outcome::Skip, reason)];
    }
    let m = match read_json(&job.path) {
        Ok(m) => m,
        Err(e) => return vec![leaf(file_id, Outcome::Fail, e)],
    };
    let mut keys: Vec<&String> = m.keys().collect();
    keys.sort();
    let single = keys.len() == 1;
    let mut out = Vec::new();
    for key in keys {
        let (id, pattern_name) = if single {
            (file_id.clone(), job.pattern_name.clone())
        } else {
            (format!("{file_id}/{}", crate::matcher::rewrite(key)), format!("{}/{}", job.pattern_name, key))
        };
        let test = match VmTest::from_value(&m[key]) {
            Ok(t) => t,
            Err(e) => {
                out.push(leaf(id, Outcome::Fail, e));
                continue;
            }
        };
        let res = catch_unwind(AssertUnwindSafe(|| test.run(VmConfig::default())));
        let err = match res {
            Ok(Ok(())) => None,
            Ok(Err(e)) => Some(e),
            Err(p) => Some(panic_text(p)),
        };
        match tm.check_failure(&format!("{pattern_name}/trie"), err) {
            Ok(()) => out.push(leaf(id, Outcome::Pass, "")),
            Err(e) => out.push(leaf(id, Outcome::Fail, e)),
        }
    }
    out
}

/// A suite of single-function tests over json files: `TestRLP` and `TestTransaction`.
fn run_simple_suite(
    prefix: &'static str,
    dir: &Path,
    tm: TestMatcher,
    threads: usize,
    filter: Option<&regex::Regex>,
    test: fn(&str, &Value) -> Result<(), String>,
) -> Vec<LeafResult> {
    let tm = Arc::new(tm);
    let mut names = UniqueNames::new();
    let mut jobs = Vec::new();
    let files = match tm.walk(dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("can't find test files in {}: {e}", dir.display());
            return Vec::new();
        }
    };
    for (name, path) in files {
        let uname = names.unique(&name);
        if let Some(f) = filter {
            if !f.is_match(&format!("{prefix}/{uname}")) {
                continue;
            }
        }
        jobs.push(Job { name: uname, pattern_name: name, path });
    }
    let tm2 = tm.clone();
    run_parallel(jobs, threads, move |job| {
        let file_id = format!("{prefix}/{}", job.name);
        let (reason, _) = tm2.find_skip(&job.pattern_name);
        if !reason.is_empty() {
            return vec![leaf(file_id, Outcome::Skip, reason)];
        }
        if !tm2.whitelisted(&job.pattern_name) {
            return vec![leaf(file_id, Outcome::Skip, "Skipped by whitelist")];
        }
        let m = match read_json(&job.path) {
            Ok(m) => m,
            Err(e) => return vec![leaf(file_id, Outcome::Fail, e)],
        };
        let mut keys: Vec<&String> = m.keys().collect();
        keys.sort();
        let single = keys.len() == 1;
        let mut out = Vec::new();
        for key in keys {
            let (id, pattern_name) = if single {
                (file_id.clone(), job.pattern_name.clone())
            } else {
                (format!("{file_id}/{}", crate::matcher::rewrite(key)), format!("{}/{}", job.pattern_name, key))
            };
            let res = catch_unwind(AssertUnwindSafe(|| test(&pattern_name, &m[key])));
            let err = match res {
                Ok(Ok(())) => None,
                Ok(Err(e)) => {
                    if let Some(reason) = e.strip_prefix("SKIP:") {
                        out.push(leaf(id, Outcome::Skip, reason));
                        continue;
                    }
                    Some(e)
                }
                Err(p) => Some(panic_text(p)),
            };
            match tm2.check_failure(&pattern_name, err) {
                Ok(()) => out.push(leaf(id, Outcome::Pass, "")),
                Err(e) => out.push(leaf(id, Outcome::Fail, e)),
            }
        }
        out
    })
}

/// `TestRLP`
pub fn run_rlp_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    run_simple_suite("TestRLP", dir, TestMatcher::new(), threads, filter, |_, v| crate::rlp_test_util::run(v))
}

/// `TestTransaction`
pub fn run_transaction_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let mut txt = TestMatcher::new();
    // These can't be parsed, invalid hex in RLP
    txt.skip_load("^ttWrongRLP/.*");
    // We don't allow more than uint64 in gas amount
    txt.skip_load("^ttGasLimit/TransactionWithGasLimitxPriceOverflow.json");
    // Quorum - skip the tests below as they have V=37/38 for transactions being tested and it
    // is causing quorum to use quorum private signer for public transactions
    txt.skip_load("^ttGasLimit/TransactionWithHihghGasLimit63m1.json");
    txt.skip_load("^ttVValue/V_equals38.json");
    txt.skip_load("^ttVValue/V_equals37.json");
    for n in ["9", "8", "7", "6", "5", "4", "3", "2", "11", "10", "1"] {
        txt.skip_load(&format!("^ttSignature/Vitalik_{n}.json"));
    }
    // We _do_ allow more than uint64 in gas price, as opposed to the tests
    txt.skip_load(".*TransactionWithGasPriceOverflow.*");
    // The nonce is too large for uint64.
    txt.skip_load("^ttNonce/TransactionWithHighNonce256.json");
    // The value is larger than uint64, which according to the test is invalid.
    txt.skip_load("^ttValue/TransactionWithHighValueOverflow.json");
    run_simple_suite("TestTransaction", dir, txt, threads, filter, |_, v| {
        crate::transaction_test_util::run(v, quorum_params::MAINNET_CHAIN_CONFIG.chain_id)
    })
}

/// `TestMatcherWhitelist`: walks the RLP tests with the whitelist `invalid*`; the test body
/// only checks that no file outside `invalidRLPTest.json` is run.
pub fn run_matcher_whitelist_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let mut tm = TestMatcher::new();
    tm.whitelist("invalid*");
    run_simple_suite("TestMatcherWhitelist", dir, tm, threads, filter, |_, _| Ok(()))
}

/// `TestDifficulty`
pub fn run_difficulty_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let mut dt = TestMatcher::new();
    // Not difficulty-tests
    dt.skip_load("hexencodetest.*");
    dt.skip_load("crypto.*");
    dt.skip_load("blockgenesistest\\.json");
    dt.skip_load("genesishashestest\\.json");
    dt.skip_load("keyaddrtest\\.json");
    dt.skip_load("txtest\\.json");
    // files are 2 years old, contains strange values
    dt.skip_load("difficultyCustomHomestead\\.json");
    dt.skip_load("difficultyMorden\\.json");
    dt.skip_load("difficultyOlimpic\\.json");
    run_simple_suite("TestDifficulty", dir, dt, threads, filter, |name, v| {
        use crate::difficulty_test_util::{config_table, DifficultyTest};
        use std::sync::OnceLock;
        static TABLE: OnceLock<Vec<(regex::Regex, quorum_params::ChainConfig)>> = OnceLock::new();
        let table = TABLE.get_or_init(config_table);
        let cfg = table.iter().find(|(p, _)| p.is_match(name)).map(|(_, c)| c.clone()).unwrap_or_default();
        let test = DifficultyTest::from_value(v)?;
        if test.parent_difficulty < quorum_common::math::num_bigint::BigInt::from(131072) {
            return Err("SKIP:difficulty below minimum".to_string());
        }
        test.run(&cfg)
    })
}

fn blockchain_matcher() -> TestMatcher {
    let mut bt = TestMatcher::new();
    // General state tests are 'exported' as blockchain tests, but we can run them natively.
    // For speedier CI-runs, the line below can be uncommented, so those are skipped.
    // For now, in hardfork-times (Berlin), we run the tests both as StateTests and
    // as blockchain tests, since the latter also covers things like receipt root
    bt.skip_load(r"^GeneralStateTests/");

    // Skip random failures due to selfish mining test
    bt.skip_load(r".*bcForgedTest/bcForkUncle\.json");

    // Slow tests
    bt.slow(r".*bcExploitTest/DelegateCallSpam.json");
    bt.slow(r".*bcExploitTest/ShanghaiLove.json");
    bt.slow(r".*bcExploitTest/SuicideIssue.json");
    bt.slow(r".*/bcForkStressTest/");
    bt.slow(r".*/bcGasPricerTest/RPC_API_Test.json");
    bt.slow(r".*/bcWalletTest/");

    // Very slow test
    bt.skip_load(r".*/stTimeConsuming/.*");

    // test takes a lot for time and goes easily OOM because of sha3 calculation on a huge range,
    // using 4.6 TGas
    bt.skip_load(r".*randomStatetest94.json.*");

    // Quorum - uncles are not in scope for quorum
    bt.skip_load(r".*bcUncleSpecialTests/futureUncleTimestampDifficultyDrop4\.json");
    bt.skip_load(r".*bcUncleSpecialTests/futureUncleTimestampDifficultyDrop3\.json");
    bt.skip_load(r".*bcUncleSpecialTests/futureUncleTimestampDifficultyDrop2\.json");
    bt.skip_load(r".*bcUncleSpecialTests/futureUncleTimestampDifficultyDrop\.json");
    bt
}

/// `TestBlockchain`: every test case runs in the `/trie` and the `/snap` (snapshot tree)
/// configurations; the leaf id is the test case (the two configurations only feed
/// `checkFailure`, as in Go).
pub fn run_blockchain_tests(dir: &Path, threads: usize, filter: Option<&regex::Regex>) -> Vec<LeafResult> {
    let tm = Arc::new(blockchain_matcher());
    let mut names = UniqueNames::new();
    let mut jobs = Vec::new();
    let files = match tm.walk(dir) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("can't find test files in {}: {e}", dir.display());
            return Vec::new();
        }
    };
    for (name, path) in files {
        let uname = names.unique(&name);
        if let Some(f) = filter {
            if !f.is_match(&format!("TestBlockchain/{uname}")) {
                continue;
            }
        }
        jobs.push(Job { name: uname, pattern_name: name, path });
    }
    let tm2 = tm.clone();
    run_parallel(jobs, threads, move |job| run_blockchain_file(&tm2, job))
}

fn run_blockchain_file(tm: &TestMatcher, job: &Job) -> Vec<LeafResult> {
    use crate::block_test_util::BlockTest;
    let file_id = format!("TestBlockchain/{}", job.name);
    let (reason, _) = tm.find_skip(&job.pattern_name);
    if !reason.is_empty() {
        return vec![leaf(file_id, Outcome::Skip, reason)];
    }
    if !tm.whitelisted(&job.pattern_name) {
        return vec![leaf(file_id, Outcome::Skip, "Skipped by whitelist")];
    }
    let m = match read_json(&job.path) {
        Ok(m) => m,
        Err(e) => return vec![leaf(file_id, Outcome::Fail, e)],
    };
    let mut keys: Vec<&String> = m.keys().collect();
    keys.sort();
    let single = keys.len() == 1;
    let mut out = Vec::new();
    let mut key_names = UniqueNames::new();
    for key in keys {
        let (id, pattern_name) = if single {
            (file_id.clone(), job.pattern_name.clone())
        } else {
            let k = key_names.unique(key);
            let pn = format!("{}/{}", job.pattern_name, key);
            let (r, _) = tm.find_skip(&pn);
            if !r.is_empty() {
                out.push(leaf(format!("{file_id}/{k}"), Outcome::Skip, r));
                continue;
            }
            (format!("{file_id}/{k}"), pn)
        };
        let test = match BlockTest::from_value(&m[key]) {
            Ok(t) => t,
            Err(e) => {
                out.push(leaf(id, Outcome::Fail, e));
                continue;
            }
        };
        let mut failed: Option<String> = None;
        for (snap, suffix) in [(false, "trie"), (true, "snap")] {
            let res = catch_unwind(AssertUnwindSafe(|| test.run(snap)));
            let err = match res {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(e),
                Err(p) => Some(panic_text(p)),
            };
            if let Err(e) = tm.check_failure(&format!("{pattern_name}/{suffix}"), err) {
                if failed.is_none() {
                    failed = Some(format!("test with{} snapshotter failed: {e}", if snap { "" } else { "out" }));
                }
            }
        }
        match failed {
            None => out.push(leaf(id, Outcome::Pass, "")),
            Some(e) => out.push(leaf(id, Outcome::Fail, e)),
        }
    }
    out
}
