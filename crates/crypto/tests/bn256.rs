//! bn256 precompile behaviour: fixtures from `core/vm/testdata/precompiles/bn256*.json` and
//! differential vectors produced by Go's real `crypto/bn256` (tests/data/bn256_diff.json).

use quorum_crypto::bn256::*;
use serde::Deserialize;

#[derive(Deserialize)]
struct Fixture {
    #[serde(rename = "Input")]
    input: String,
    #[serde(rename = "Expected")]
    expected: String,
    #[serde(rename = "Name")]
    name: String,
}

fn run_fixtures(json: &str, f: impl Fn(&[u8]) -> Result<Vec<u8>, Error>) -> usize {
    let v: Vec<Fixture> = serde_json::from_str(json).unwrap();
    for t in &v {
        let out = f(&hex::decode(&t.input).unwrap()).unwrap_or_else(|e| panic!("{}: {e}", t.name));
        assert_eq!(hex::encode(out), t.expected, "{}", t.name);
    }
    v.len()
}

#[test]
fn fixtures_add() {
    let n = run_fixtures(include_str!("data/precompiles/bn256Add.json"), |i| run_add(i).map(|o| o.to_vec()));
    assert_eq!(n, 16);
}

#[test]
fn fixtures_scalar_mul() {
    let n = run_fixtures(include_str!("data/precompiles/bn256ScalarMul.json"), |i| {
        run_scalar_mul(i).map(|o| o.to_vec())
    });
    assert_eq!(n, 18);
}

#[test]
fn fixtures_pairing() {
    let n = run_fixtures(include_str!("data/precompiles/bn256Pairing.json"), |i| {
        run_pairing(i).map(|o| o.to_vec())
    });
    assert_eq!(n, 14);
}

#[derive(Deserialize)]
struct Diff {
    op: String,
    #[serde(rename = "in")]
    input: String,
    out: String,
    err: String,
}

#[test]
fn differential_vs_go() {
    let v: Vec<Diff> = serde_json::from_str(include_str!("data/bn256_diff.json")).unwrap();
    let (mut ok, mut bad) = (0, 0);
    for d in &v {
        let input = hex::decode(&d.input).unwrap();
        let got: Result<Vec<u8>, Error> = match d.op.as_str() {
            "add" => run_add(&input).map(|o| o.to_vec()),
            "mul" => run_scalar_mul(&input).map(|o| o.to_vec()),
            "pair" => run_pairing(&input).map(|o| o.to_vec()),
            op => panic!("unknown op {op}"),
        };
        match got {
            Ok(o) => {
                assert!(d.err.is_empty(), "go: {} rust: ok, op {} in {}", d.err, d.op, d.input);
                assert_eq!(hex::encode(o), d.out, "op {} in {}", d.op, d.input);
                ok += 1;
            }
            Err(e) => {
                assert!(!d.err.is_empty(), "go ok, rust: {e}, op {} in {}", d.op, d.input);
                assert_eq!(e.to_string(), d.err, "op {} in {}", d.op, d.input);
                bad += 1;
            }
        }
    }
    assert_eq!(ok + bad, v.len());
    assert!(ok > 800 && bad > 90);
}
