//! Port of `core/vm/contracts_test.go` (JSON vectors of `core/vm/testdata/precompiles`) plus
//! differential tests against the Go implementation (`data/precompiles_diff.json.gz`, produced by
//! a Go program that calls `vm.PrecompiledContracts*` `RequiredGas`/`Run` on generated inputs).

use quorum_vm::contracts::{run_precompiled_contract, PrecompiledContract};
use quorum_vm::precompiles::*;
use serde::Deserialize;
use std::sync::OnceLock;

const BN256_ADD_ISTANBUL: Bn256AddIstanbul = Bn256AddIstanbul;
const BN256_MUL_ISTANBUL: Bn256ScalarMulIstanbul = Bn256ScalarMulIstanbul;
const BN256_PAIR_ISTANBUL: Bn256PairingIstanbul = Bn256PairingIstanbul;

/// `allPrecompiles` of contracts_test.go, addressed by the same hex byte (`f5` is eip2565 modexp).
fn all_precompiles(addr: &str) -> Box<dyn PrecompiledContract> {
    match addr {
        "01" => Box::new(Ecrecover),
        "02" => Box::new(Sha256Hash),
        "03" => Box::new(Ripemd160Hash),
        "04" => Box::new(DataCopy),
        "05" => Box::new(BigModExp { eip2565: false }),
        "f5" => Box::new(BigModExp { eip2565: true }),
        "06" => Box::new(BN256_ADD_ISTANBUL),
        "07" => Box::new(BN256_MUL_ISTANBUL),
        "08" => Box::new(BN256_PAIR_ISTANBUL),
        "09" => Box::new(Blake2F),
        "0a" => Box::new(Bls12381G1Add),
        "0b" => Box::new(Bls12381G1Mul),
        "0c" => Box::new(Bls12381G1MultiExp),
        "0d" => Box::new(Bls12381G2Add),
        "0e" => Box::new(Bls12381G2Mul),
        "0f" => Box::new(Bls12381G2MultiExp),
        "10" => Box::new(Bls12381Pairing),
        "11" => Box::new(Bls12381MapG1),
        "12" => Box::new(Bls12381MapG2),
        _ => panic!("unknown precompile {addr}"),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PrecompiledTest {
    input: String,
    expected: String,
    gas: u64,
    name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PrecompiledFailureTest {
    input: String,
    expected_error: String,
    name: String,
}

fn data_path(rel: &str) -> String {
    format!("{}/tests/data/{}", env!("CARGO_MANIFEST_DIR"), rel)
}

fn load_json(name: &str) -> Vec<PrecompiledTest> {
    let data = std::fs::read(data_path(&format!("precompiles/{name}.json"))).unwrap();
    serde_json::from_slice(&data).unwrap()
}

fn load_json_fail(name: &str) -> Vec<PrecompiledFailureTest> {
    let data = std::fs::read(data_path(&format!("precompiles/fail-{name}.json"))).unwrap();
    serde_json::from_slice(&data).unwrap()
}

fn hex2bytes(s: &str) -> Vec<u8> {
    hex::decode(s).unwrap_or_else(|e| panic!("bad hex {s:?}: {e}"))
}

fn test_precompiled(addr: &str, test: &PrecompiledTest) {
    let p = all_precompiles(addr);
    let input = hex2bytes(&test.input);
    let gas = p.required_gas(&input);
    let (res, _, err) = run_precompiled_contract(&*p, &input, gas);
    if let Some(e) = err {
        panic!("{}: unexpected error {e}", test.name);
    }
    assert_eq!(hex::encode(&res), test.expected, "{}: output", test.name);
    assert_eq!(test.gas, gas, "{}: gas wrong, expected {}, got {}", test.name, test.gas, gas);
}

fn test_precompiled_oog(addr: &str, test: &PrecompiledTest) {
    let p = all_precompiles(addr);
    let input = hex2bytes(&test.input);
    let gas = p.required_gas(&input) - 1;
    let (_, _, err) = run_precompiled_contract(&*p, &input, gas);
    assert_eq!(err.expect("expected out of gas").to_string(), "out of gas", "{}", test.name);
}

fn test_precompiled_failure(addr: &str, test: &PrecompiledFailureTest) {
    let p = all_precompiles(addr);
    let input = hex2bytes(&test.input);
    let gas = p.required_gas(&input);
    let (_, _, err) = run_precompiled_contract(&*p, &input, gas);
    let err = err.unwrap_or_else(|| panic!("{}: expected error [{}], got none", test.name, test.expected_error));
    assert_eq!(err.to_string(), test.expected_error, "{}", test.name);
}

fn test_json(name: &str, addr: &str) {
    let tests = load_json(name);
    assert!(!tests.is_empty());
    for t in &tests {
        test_precompiled(addr, t);
    }
}

fn test_json_fail(name: &str, addr: &str) {
    let tests = load_json_fail(name);
    assert!(!tests.is_empty());
    for t in &tests {
        test_precompiled_failure(addr, t);
    }
}

// ---------------------------------------------------------------------------------------------
// the Go Test* functions

#[test]
fn precompiled_modexp() {
    test_json("modexp", "05");
}
#[test]
fn precompiled_modexp_eip2565() {
    test_json("modexp_eip2565", "f5");
}
#[test]
fn precompiled_bn256_add() {
    test_json("bn256Add", "06");
}
#[test]
fn precompiled_modexp_oog() {
    for t in &load_json("modexp") {
        test_precompiled_oog("05", t);
    }
}
#[test]
fn precompiled_bn256_scalar_mul() {
    test_json("bn256ScalarMul", "07");
}
#[test]
fn precompiled_bn256_pairing() {
    test_json("bn256Pairing", "08");
}
#[test]
fn precompiled_blake2f() {
    test_json("blake2F", "09");
}
#[test]
fn precompile_blake2f_malformed_input() {
    // blake2FMalformedInputTests (EIP-152 test vectors)
    let tests: [(&str, &str, &str); 4] = [
        ("", "invalid input length", "vector 0: empty input"),
        (
            "00000c48c9bdf267e6096a3ba7ca8485ae67bb2bf894fe72f36e3cf1361d5f3af54fa5d182e6ad7f520e511f6c3e2b8c68059b6bbd41fbabd9831f79217e1319cde05b61626300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000300000000000000000000000000000001",
            "invalid input length",
            "vector 1: less than 213 bytes input",
        ),
        (
            "000000000c48c9bdf267e6096a3ba7ca8485ae67bb2bf894fe72f36e3cf1361d5f3af54fa5d182e6ad7f520e511f6c3e2b8c68059b6bbd41fbabd9831f79217e1319cde05b61626300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000300000000000000000000000000000001",
            "invalid input length",
            "vector 2: more than 213 bytes input",
        ),
        (
            "0000000c48c9bdf267e6096a3ba7ca8485ae67bb2bf894fe72f36e3cf1361d5f3af54fa5d182e6ad7f520e511f6c3e2b8c68059b6bbd41fbabd9831f79217e1319cde05b61626300000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000000300000000000000000000000000000002",
            "invalid final flag",
            "vector 3: malformed final block indicator flag",
        ),
    ];
    for (input, expected_error, name) in tests {
        test_precompiled_failure(
            "09",
            &PrecompiledFailureTest { input: input.to_string(), expected_error: expected_error.to_string(), name: name.to_string() },
        );
    }
}
#[test]
fn precompiled_ecrecover() {
    test_json("ecRecover", "01");
}

#[test]
fn precompiled_bls12381_g1_add() {
    test_json("blsG1Add", "0a");
}
#[test]
fn precompiled_bls12381_g1_mul() {
    test_json("blsG1Mul", "0b");
}
#[test]
fn precompiled_bls12381_g1_multi_exp() {
    test_json("blsG1MultiExp", "0c");
}
#[test]
fn precompiled_bls12381_g2_add() {
    test_json("blsG2Add", "0d");
}
#[test]
fn precompiled_bls12381_g2_mul() {
    test_json("blsG2Mul", "0e");
}
#[test]
fn precompiled_bls12381_g2_multi_exp() {
    test_json("blsG2MultiExp", "0f");
}
#[test]
fn precompiled_bls12381_pairing() {
    test_json("blsPairing", "10");
}
#[test]
fn precompiled_bls12381_map_g1() {
    test_json("blsMapG1", "11");
}
#[test]
fn precompiled_bls12381_map_g2() {
    test_json("blsMapG2", "12");
}

#[test]
fn precompiled_bls12381_g1_add_fail() {
    test_json_fail("blsG1Add", "0a");
}
#[test]
fn precompiled_bls12381_g1_mul_fail() {
    test_json_fail("blsG1Mul", "0b");
}
#[test]
fn precompiled_bls12381_g1_multi_exp_fail() {
    test_json_fail("blsG1MultiExp", "0c");
}
#[test]
fn precompiled_bls12381_g2_add_fail() {
    test_json_fail("blsG2Add", "0d");
}
#[test]
fn precompiled_bls12381_g2_mul_fail() {
    test_json_fail("blsG2Mul", "0e");
}
#[test]
fn precompiled_bls12381_g2_multi_exp_fail() {
    test_json_fail("blsG2MultiExp", "0f");
}
#[test]
fn precompiled_bls12381_pairing_fail() {
    test_json_fail("blsPairing", "10");
}
#[test]
fn precompiled_bls12381_map_g1_fail() {
    test_json_fail("blsMapG1", "11");
}
#[test]
fn precompiled_bls12381_map_g2_fail() {
    test_json_fail("blsMapG2", "12");
}

/// `fail-blake2f.json` (not used by contracts_test.go but shipped with the vectors).
#[test]
fn precompiled_blake2f_fail_vectors() {
    test_json_fail("blake2f", "09");
}

/// The sample inputs of `BenchmarkPrecompiledEcrecover/Sha256/RipeMD/Identity`, checked for output.
#[test]
fn benchmark_sample_inputs() {
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase")]
    struct S {
        input: String,
        expected: String,
        #[serde(rename = "addr")]
        addr: String,
    }
    let samples: Vec<S> =
        serde_json::from_slice(&std::fs::read(data_path("precompiles/bench_samples.json")).unwrap()).unwrap();
    assert_eq!(samples.len(), 4);
    for s in &samples {
        let p = all_precompiles(&s.addr);
        let input = hex2bytes(&s.input);
        let gas = p.required_gas(&input);
        let (res, _, err) = run_precompiled_contract(&*p, &input, gas);
        assert!(err.is_none());
        assert_eq!(hex::encode(res), s.expected, "addr {}", s.addr);
    }
}

// ---------------------------------------------------------------------------------------------
// run_precompiled_contract semantics

#[test]
fn run_precompiled_contract_gas_accounting() {
    let p = DataCopy;
    let input = [1u8, 2, 3];
    let need = p.required_gas(&input);
    assert_eq!(need, 15 + 3);
    let (out, left, err) = run_precompiled_contract(&p, &input, need + 7);
    assert!(err.is_none());
    assert_eq!(out, input);
    assert_eq!(left, 7);
    let (out, left, err) = run_precompiled_contract(&p, &input, need - 1);
    assert_eq!((out.len(), left), (0, 0));
    assert_eq!(err.unwrap().to_string(), "out of gas");
}

// ---------------------------------------------------------------------------------------------
// differential tests against the Go implementation

#[derive(Deserialize)]
struct Entry {
    c: String,
    #[serde(rename = "in")]
    input: String,
    gas: u64,
    ran: bool,
    out: Option<String>,
    err: Option<String>,
}

fn entries() -> &'static Vec<Entry> {
    static E: OnceLock<Vec<Entry>> = OnceLock::new();
    E.get_or_init(|| {
        let f = std::fs::File::open(data_path("precompiles_diff.json.gz")).unwrap();
        serde_json::from_reader(flate2::read::GzDecoder::new(f)).unwrap()
    })
}

fn diff_contract(name: &str) -> Box<dyn PrecompiledContract> {
    match name {
        "ecrecover" => Box::new(Ecrecover),
        "sha256" => Box::new(Sha256Hash),
        "ripemd160" => Box::new(Ripemd160Hash),
        "identity" => Box::new(DataCopy),
        "modexp198" => Box::new(BigModExp { eip2565: false }),
        "modexp2565" => Box::new(BigModExp { eip2565: true }),
        "bn256AddByz" => Box::new(Bn256AddByzantium),
        "bn256MulByz" => Box::new(Bn256ScalarMulByzantium),
        "bn256PairByz" => Box::new(Bn256PairingByzantium),
        "bn256AddIst" => Box::new(Bn256AddIstanbul),
        "bn256MulIst" => Box::new(Bn256ScalarMulIstanbul),
        "bn256PairIst" => Box::new(Bn256PairingIstanbul),
        "blake2f" => Box::new(Blake2F),
        "blsG1Add" => Box::new(Bls12381G1Add),
        "blsG1Mul" => Box::new(Bls12381G1Mul),
        "blsG1MultiExp" => Box::new(Bls12381G1MultiExp),
        "blsG2Add" => Box::new(Bls12381G2Add),
        "blsG2Mul" => Box::new(Bls12381G2Mul),
        "blsG2MultiExp" => Box::new(Bls12381G2MultiExp),
        "blsPairing" => Box::new(Bls12381Pairing),
        "blsMapG1" => Box::new(Bls12381MapG1),
        "blsMapG2" => Box::new(Bls12381MapG2),
        _ => panic!("unknown contract {name}"),
    }
}

/// Compares `RequiredGas` and (when Go ran it) `Run` against the Go recording for `name`.
fn diff(name: &str) {
    let p = diff_contract(name);
    let mut n = 0;
    let mut ran = 0;
    let mut failures = Vec::new();
    for (i, e) in entries().iter().enumerate().filter(|(_, e)| e.c == name) {
        n += 1;
        let input = hex2bytes(&e.input);
        let gas = p.required_gas(&input);
        if gas != e.gas {
            failures.push(format!("#{i} gas: go {} rust {gas} input {}", e.gas, e.input));
            continue;
        }
        if !e.ran {
            continue;
        }
        ran += 1;
        match (p.run(&input), &e.out, &e.err) {
            (Ok(out), Some(go_out), None) => {
                if &hex::encode(&out) != go_out {
                    failures.push(format!("#{i} output: go {go_out} rust {} input {}", hex::encode(&out), e.input));
                }
            }
            (Err(err), None, Some(go_err)) => {
                if &err.to_string() != go_err {
                    failures.push(format!("#{i} error: go {go_err:?} rust {:?} input {}", err.to_string(), e.input));
                }
            }
            (Ok(out), None, Some(go_err)) => {
                failures.push(format!("#{i}: go error {go_err:?}, rust ok {} input {}", hex::encode(out), e.input))
            }
            (Err(err), Some(go_out), None) => {
                failures.push(format!("#{i}: go ok {go_out}, rust error {err} input {}", e.input))
            }
            _ => unreachable!("malformed recording"),
        }
    }
    assert!(n > 0, "no recorded entries for {name}");
    if !failures.is_empty() {
        let shown: Vec<_> = failures.iter().take(5).map(|s| s.chars().take(600).collect::<String>()).collect();
        panic!("{name}: {} of {n} entries differ from Go ({ran} ran):\n{}", failures.len(), shown.join("\n"));
    }
    eprintln!("{name}: {n} entries ({ran} run) match Go");
}

#[test]
fn diff_ecrecover() {
    diff("ecrecover");
}
#[test]
fn diff_sha256() {
    diff("sha256");
}
#[test]
fn diff_ripemd160() {
    diff("ripemd160");
}
#[test]
fn diff_identity() {
    diff("identity");
}
#[test]
fn diff_modexp198() {
    diff("modexp198");
}
#[test]
fn diff_modexp2565() {
    diff("modexp2565");
}
#[test]
fn diff_bn256_add_byzantium() {
    diff("bn256AddByz");
}
#[test]
fn diff_bn256_mul_byzantium() {
    diff("bn256MulByz");
}
#[test]
fn diff_bn256_pairing_byzantium() {
    diff("bn256PairByz");
}
#[test]
fn diff_bn256_add_istanbul() {
    diff("bn256AddIst");
}
#[test]
fn diff_bn256_mul_istanbul() {
    diff("bn256MulIst");
}
#[test]
fn diff_bn256_pairing_istanbul() {
    diff("bn256PairIst");
}
#[test]
fn diff_blake2f() {
    diff("blake2f");
}
#[test]
fn diff_bls12381_g1_add() {
    diff("blsG1Add");
}
#[test]
fn diff_bls12381_g1_mul() {
    diff("blsG1Mul");
}
#[test]
fn diff_bls12381_g1_multi_exp() {
    diff("blsG1MultiExp");
}
#[test]
fn diff_bls12381_g2_add() {
    diff("blsG2Add");
}
#[test]
fn diff_bls12381_g2_mul() {
    diff("blsG2Mul");
}
#[test]
fn diff_bls12381_g2_multi_exp() {
    diff("blsG2MultiExp");
}
#[test]
fn diff_bls12381_pairing() {
    diff("blsPairing");
}
#[test]
fn diff_bls12381_map_g1() {
    diff("blsMapG1");
}
#[test]
fn diff_bls12381_map_g2() {
    diff("blsMapG2");
}
