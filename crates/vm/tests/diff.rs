//! Differential test against the Go oracle (`evm --json ... run`, GoQuorum 24.4.1).
//!
//! `tests/data/diff/vectors.jsonl.gz` holds generated programs (see `tests/gen/gen_vectors.py`)
//! together with the oracle's complete stdout: one JSON line per executed step (pc, op, gas,
//! gasCost, memory, stack, returnData, depth, refund, error) and the final output/gasUsed line.
//! The Rust EVM must reproduce that output byte for byte (the wall-clock `time` field of the
//! last line is the only thing normalised).

use quorum_common::{Address, Hash, U256};
use quorum_params::{ChainConfig, ALL_ETHASH_PROTOCOL_CHANGES};
use quorum_vm::interface::{MinimalApiState, StateDB};
use quorum_vm::interpreter::Config as VmConfig;
use quorum_vm::logger::{JsonLogger, LogConfig};
use quorum_vm::memstate::MemoryStateDB;
use quorum_vm::runtime::{self, Config};
use serde_json::Value;
use std::io::{Read, Write};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct SharedBuf(Arc<Mutex<Vec<u8>>>);

impl Write for SharedBuf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn parse_u256(s: &str) -> U256 {
    let s = s.strip_prefix("0x").unwrap_or(s);
    if s.is_empty() {
        return U256::ZERO;
    }
    U256::from_str_radix(s, 16).unwrap()
}

fn parse_u256_dec(s: &str) -> U256 {
    U256::from_str_radix(s, 10).unwrap()
}

fn parse_addr(s: &str) -> Address {
    let b = hex::decode(s.strip_prefix("0x").unwrap_or(s)).unwrap();
    let mut a = [0u8; 20];
    a[20 - b.len()..].copy_from_slice(&b);
    Address(a)
}

fn parse_hash(s: &str) -> Hash {
    let v = parse_u256(s);
    Hash(v.to_be_bytes::<32>())
}

fn bytes_to_address(b: &[u8]) -> Address {
    let mut a = [0u8; 20];
    a[20 - b.len()..].copy_from_slice(b);
    Address(a)
}

/// Mirrors `cmd/evm/runner.go: runCmd` for the flags the vectors use.
fn run_vector(v: &Value) -> String {
    let mut sender = bytes_to_address(b"sender");
    let mut receiver = bytes_to_address(b"receiver");
    let state = Rc::new(MemoryStateDB::new());

    let genesis = &v["genesis"];
    let mut chain_config: Arc<ChainConfig> = Arc::new(ALL_ETHASH_PROTOCOL_CHANGES.clone());
    let (mut difficulty, mut time, mut coinbase, mut number) = (U256::ZERO, U256::ZERO, Address::ZERO, U256::ZERO);
    let mut gas = v["gas"].as_u64().unwrap();
    if !genesis.is_null() {
        chain_config = Arc::new(serde_json::from_value::<ChainConfig>(genesis["config"].clone()).expect("chain config"));
        difficulty = parse_u256(genesis["difficulty"].as_str().unwrap());
        time = parse_u256(genesis["timestamp"].as_str().unwrap());
        number = parse_u256(genesis["number"].as_str().unwrap());
        coinbase = parse_addr(genesis["coinbase"].as_str().unwrap());
        let gl = parse_u256(genesis["gasLimit"].as_str().unwrap());
        if !gl.is_zero() {
            gas = gl.to::<u64>();
        }
        // core.Genesis.ToBlock: apply the allocation, then commit.
        for (k, acc) in genesis["alloc"].as_object().unwrap() {
            let a = parse_addr(k);
            if let Some(c) = acc.get("code") {
                state.set_code(&a, hex::decode(c.as_str().unwrap().trim_start_matches("0x")).unwrap());
            }
            if let Some(st) = acc.get("storage") {
                for (sk, sv) in st.as_object().unwrap() {
                    state.set_state(&a, &parse_hash(sk), &parse_hash(sv.as_str().unwrap()));
                }
            }
            state.add_balance(&a, &parse_u256(acc.get("balance").and_then(|b| b.as_str()).unwrap_or("0x0")));
            state.set_nonce(&a, acc.get("nonce").map(|n| parse_u256(n.as_str().unwrap()).to::<u64>()).unwrap_or(0));
        }
        state.commit();
        sender = parse_addr(&format!("0x{}", hex::encode(sender.0)));
        receiver = parse_addr(&format!("0x{}", hex::encode(receiver.0)));
    }
    state.create_account(&sender);

    let code = hex::decode(v["code"].as_str().unwrap()).unwrap();
    let mut input = hex::decode(v["input"].as_str().unwrap().trim()).unwrap();
    let create = v["create"].as_bool().unwrap();
    if !create && !code.is_empty() {
        state.set_code(&receiver, code.clone());
    }

    let buf = SharedBuf(Arc::new(Mutex::new(Vec::new())));
    let logger = JsonLogger::new(Some(&LogConfig::default()), buf.clone());
    let cfg = &mut Config {
        origin: sender,
        state: Some(state.clone()),
        gas_limit: gas,
        gas_price: Some(parse_u256_dec(v["price"].as_str().unwrap())),
        value: Some(parse_u256_dec(v["value"].as_str().unwrap())),
        difficulty: Some(difficulty),
        time: Some(time),
        coinbase,
        block_number: Some(number),
        chain_config: Some(chain_config),
        evm_config: VmConfig { debug: true, tracer: Some(Arc::new(Mutex::new(logger))), ..Default::default() },
        ..Default::default()
    };
    if create {
        let mut full = code;
        full.append(&mut input);
        let _ = runtime::create(full, Some(cfg.clone()));
    } else {
        let _ = runtime::call(receiver, &input, cfg);
    }
    let out = buf.0.lock().unwrap().clone();
    String::from_utf8(out).unwrap()
}

/// Strips the wall-clock `"time":N` of the final line.
fn normalise(s: &str) -> Vec<String> {
    s.lines()
        .map(|l| {
            if l.starts_with("{\"output\"") {
                if let Some(i) = l.find(",\"time\":") {
                    let rest = &l[i + 8..];
                    let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                    return format!("{}{}", &l[..i], &rest[end..]);
                }
            }
            l.to_string()
        })
        .collect()
}

fn load_vectors() -> Vec<Value> {
    let path = format!("{}/tests/data/diff/vectors.jsonl.gz", env!("CARGO_MANIFEST_DIR"));
    let f = std::fs::File::open(&path).unwrap_or_else(|e| panic!("{}: {}", path, e));
    let mut s = String::new();
    flate2::read::GzDecoder::new(f).read_to_string(&mut s).unwrap();
    s.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn differential_against_go_evm() {
    let vectors = load_vectors();
    assert!(vectors.len() >= 300, "only {} vectors", vectors.len());
    let mut failures = Vec::new();
    let mut steps = 0usize;
    for v in &vectors {
        let name = v["name"].as_str().unwrap().to_string();
        let want = normalise(v["stdout"].as_str().unwrap());
        steps += want.len();
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_vector(v)));
        let got = match r {
            Ok(g) => normalise(&g),
            Err(_) => {
                failures.push(format!("{}: PANIC", name));
                continue;
            }
        };
        if want != got {
            let i = want.iter().zip(got.iter()).position(|(a, b)| a != b).unwrap_or(want.len().min(got.len()));
            failures.push(format!(
                "{}: line {} differs ({} vs {} lines)\n  want: {}\n  got:  {}",
                name,
                i,
                want.len(),
                got.len(),
                want.get(i).map(|s| s.as_str()).unwrap_or("<none>"),
                got.get(i).map(|s| s.as_str()).unwrap_or("<none>")
            ));
        }
    }
    eprintln!("compared {} vectors, {} trace lines, {} failures", vectors.len(), steps, failures.len());
    if !failures.is_empty() {
        for f in failures.iter().take(15) {
            eprintln!("{}", f);
        }
        panic!("{} of {} vectors differ from the Go oracle", failures.len(), vectors.len());
    }
}
