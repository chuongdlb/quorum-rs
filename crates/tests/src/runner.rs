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

/// `TestState`: both roots, each subtest run in the `/trie` configuration; the `/snap`
/// configuration needs the snapshot tree (not ported yet) and is reported as a skip.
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
            out.push(leaf(format!("{prefix}/{k}/snap"), Outcome::Skip, "snapshot layer not ported (SNAPSHOT HOOK in quorum-state)"));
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
