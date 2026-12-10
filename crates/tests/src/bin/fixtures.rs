//! `fixtures`: runs the ethereum/tests suites the way `go test ./tests/` does and writes one
//! line per leaf test (`<go test id>\t<pass|skip|fail>\t<reason>`) for
//! `acceptance/tools/compare_fixture_outcomes.py`.
//!
//! Usage: fixtures [--tests DIR] [--suite state|vm|rlp|transaction|difficulty|blockchain|all] [--threads N] [--out FILE] [--filter REGEX]

use quorum_tests::runner::{run_blockchain_tests, run_difficulty_tests, run_matcher_whitelist_tests, run_rlp_tests, run_state_tests, run_transaction_tests, run_vm_tests, LeafResult, Outcome};
use std::io::Write;
use std::path::PathBuf;

fn main() {
    let mut tests = PathBuf::from("/Users/henry/source/quorum-rs-toolchain/ethereum-tests");
    let mut suite = "all".to_string();
    let mut threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut out: Option<PathBuf> = None;
    let mut filter: Option<regex::Regex> = None;
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--tests" => tests = PathBuf::from(args.next().expect("--tests DIR")),
            "--suite" => suite = args.next().expect("--suite NAME"),
            "--threads" => threads = args.next().expect("--threads N").parse().expect("threads"),
            "--out" => out = Some(PathBuf::from(args.next().expect("--out FILE"))),
            "--filter" => filter = Some(regex::Regex::new(&args.next().expect("--filter REGEX")).expect("regex")),
            other => {
                eprintln!("unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    let mut results: Vec<LeafResult> = Vec::new();
    if suite == "state" || suite == "all" {
        let roots = [tests.join("GeneralStateTests"), tests.join("LegacyTests/Constantinople/GeneralStateTests")];
        results.extend(run_state_tests(&roots, threads, filter.as_ref()));
    }
    if suite == "vm" || suite == "all" {
        results.extend(run_vm_tests(&tests.join("VMTests"), threads, filter.as_ref()));
    }
    if suite == "rlp" || suite == "all" {
        results.extend(run_rlp_tests(&tests.join("RLPTests"), threads, filter.as_ref()));
    }
    if suite == "rlp" || suite == "all" {
        results.extend(run_matcher_whitelist_tests(&tests.join("RLPTests"), threads, filter.as_ref()));
    }
    if suite == "difficulty" || suite == "all" {
        results.extend(run_difficulty_tests(&tests.join("BasicTests"), threads, filter.as_ref()));
    }
    if suite == "blockchain" || suite == "all" {
        results.extend(run_blockchain_tests(&tests.join("BlockchainTests"), threads, filter.as_ref()));
    }
    if suite == "transaction" || suite == "all" {
        results.extend(run_transaction_tests(&tests.join("TransactionTests"), threads, filter.as_ref()));
    }
    let (mut pass, mut skip, mut fail) = (0, 0, 0);
    let mut w: Box<dyn Write> = match &out {
        Some(p) => Box::new(std::io::BufWriter::new(std::fs::File::create(p).expect("create output"))),
        None => Box::new(std::io::sink()),
    };
    for r in &results {
        match r.outcome {
            Outcome::Pass => pass += 1,
            Outcome::Skip => skip += 1,
            Outcome::Fail => {
                fail += 1;
                eprintln!("FAIL {}: {}", r.id, r.reason.lines().next().unwrap_or(""));
            }
        }
        let reason = r.reason.replace(['\n', '\t'], " ");
        writeln!(w, "{}\t{}\t{}", r.id, r.outcome.as_str(), if r.outcome == Outcome::Pass { "" } else { &reason }).unwrap();
    }
    w.flush().unwrap();
    println!("leaf tests: {} pass: {pass} skip: {skip} fail: {fail}", results.len());
    if fail > 0 {
        std::process::exit(1);
    }
}
