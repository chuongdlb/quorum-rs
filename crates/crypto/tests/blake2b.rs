//! Go `crypto/blake2b/blake2b_f_test.go` and the EIP-152 fixtures of `core/vm/testdata/precompiles`.

use quorum_crypto::blake2b::*;
use serde::Deserialize;

#[test]
fn rfc7693_appendix_a() {
    let mut h: [u64; 8] = [
        0x6a09e667f2bdc948, 0xbb67ae8584caa73b, 0x3c6ef372fe94f82b, 0xa54ff53a5f1d36f1,
        0x510e527fade682d1, 0x9b05688c2b3e6c1f, 0x1f83d9abfb41bd6b, 0x5be0cd19137e2179,
    ];
    let mut m = [0u64; 16];
    m[0] = 0x0000000000636261;
    f(&mut h, &m, [3, 0], true, 12);
    assert_eq!(
        h,
        [
            0x0D4D1C983FA580BA, 0xE9F6129FB697276A, 0xB7C45A68142F214C, 0xD1A2FFDB6FBB124B,
            0x2D79AB2A39C5877D, 0x95CC3345DED552C2, 0x5A92F1DBA88AD318, 0x239900D4ED8623B9,
        ]
    );
}

#[derive(Deserialize)]
struct Vector {
    #[serde(rename = "Input")]
    input: String,
    #[serde(rename = "Expected", default)]
    expected: String,
    #[serde(rename = "ExpectedError", default)]
    expected_error: String,
    #[serde(rename = "Name")]
    name: String,
}

fn load(s: &str) -> Vec<Vector> {
    serde_json::from_str(s).unwrap()
}

#[test]
fn precompile_fixtures() {
    let ok = load(include_str!("data/precompiles/blake2F.json"));
    assert_eq!(ok.len(), 5);
    for v in &ok {
        let input = hex::decode(&v.input).unwrap();
        let out = run_f_precompile(&input).unwrap_or_else(|e| panic!("{}: {e}", v.name));
        assert_eq!(hex::encode(out), v.expected, "{}", v.name);
    }
    let fail = load(include_str!("data/precompiles/fail-blake2f.json"));
    assert_eq!(fail.len(), 4);
    for v in &fail {
        let input = hex::decode(&v.input).unwrap();
        let e = run_f_precompile(&input).unwrap_err();
        assert_eq!(e.to_string(), v.expected_error, "{}", v.name);
    }
}

#[derive(Deserialize)]
struct Diff {
    #[serde(rename = "in")]
    input: String,
    out: String,
}

#[test]
fn differential_random_f() {
    let v: Vec<Diff> = serde_json::from_str(include_str!("data/blake2b_f.json")).unwrap();
    assert_eq!(v.len(), 300);
    for d in &v {
        let out = run_f_precompile(&hex::decode(&d.input).unwrap()).unwrap();
        assert_eq!(hex::encode(out), d.out, "input {}", d.input);
    }
}
