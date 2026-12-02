//! EIP-2537 precompile tests for `quorum_crypto::bls12381`:
//! - every vector of Go's `core/vm/testdata/precompiles/bls*.json` and `fail-bls*.json`;
//! - differential vectors produced by the real Go precompiles (`vm.PrecompiledContractsBLS`)
//!   over adversarial inputs (tests/data/bls12381_diff.json);
//! - internal consistency checks.

use quorum_crypto::bls12381::{self, testing, Error};
use serde::Deserialize;
use std::path::PathBuf;

type Run = fn(&[u8]) -> Result<Vec<u8>, Error>;

fn data_path(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(rel)
}

fn h(s: &str) -> Vec<u8> {
    hex::decode(s.trim_start_matches("0x")).unwrap()
}

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct Vector {
    Input: String,
    #[serde(default)]
    Expected: Option<String>,
    #[serde(default)]
    ExpectedError: Option<String>,
    Name: String,
}

fn load(rel: &str) -> Vec<Vector> {
    let raw = std::fs::read_to_string(data_path(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"));
    serde_json::from_str(&raw).unwrap()
}

fn run_vectors(rel: &str, f: Run) -> usize {
    let vectors = load(rel);
    assert!(!vectors.is_empty(), "{rel} is empty");
    let mut failures = Vec::new();
    for v in &vectors {
        let got = f(&h(&v.Input));
        match (&v.Expected, &v.ExpectedError) {
            (Some(exp), None) => match got {
                Ok(out) if hex::encode(&out) == exp.to_lowercase() => {}
                Ok(out) => failures.push(format!("{}: got {}, want {}", v.Name, hex::encode(out), exp)),
                Err(e) => failures.push(format!("{}: got error {e}, want {}", v.Name, exp)),
            },
            (None, Some(err)) => match got {
                Err(e) if e.to_string() == *err => {}
                Err(e) => failures.push(format!("{}: got error {e:?} ({e}), want {err}", v.Name)),
                Ok(out) => failures.push(format!("{}: got {}, want error {err}", v.Name, hex::encode(out))),
            },
            _ => panic!("{rel}/{}: malformed vector", v.Name),
        }
    }
    assert!(failures.is_empty(), "{rel}: {} of {} failed:\n{}", failures.len(), vectors.len(), failures.join("\n"));
    vectors.len()
}

macro_rules! fixture_test {
    ($name:ident, $file:literal, $f:path) => {
        #[test]
        fn $name() {
            let n = run_vectors(concat!("precompiles/", $file), $f);
            eprintln!("{}: {n} vectors", $file);
        }
    };
}

fixture_test!(fixture_g1_add, "blsG1Add.json", bls12381::g1_add);
fixture_test!(fixture_g1_mul, "blsG1Mul.json", bls12381::g1_mul);
fixture_test!(fixture_g1_multiexp, "blsG1MultiExp.json", bls12381::g1_multiexp);
fixture_test!(fixture_g2_add, "blsG2Add.json", bls12381::g2_add);
fixture_test!(fixture_g2_mul, "blsG2Mul.json", bls12381::g2_mul);
fixture_test!(fixture_g2_multiexp, "blsG2MultiExp.json", bls12381::g2_multiexp);
fixture_test!(fixture_pairing, "blsPairing.json", bls12381::pairing);
fixture_test!(fixture_map_g1, "blsMapG1.json", bls12381::map_fp_to_g1);
fixture_test!(fixture_map_g2, "blsMapG2.json", bls12381::map_fp2_to_g2);
fixture_test!(fixture_fail_g1_add, "fail-blsG1Add.json", bls12381::g1_add);
fixture_test!(fixture_fail_g1_mul, "fail-blsG1Mul.json", bls12381::g1_mul);
fixture_test!(fixture_fail_g1_multiexp, "fail-blsG1MultiExp.json", bls12381::g1_multiexp);
fixture_test!(fixture_fail_g2_add, "fail-blsG2Add.json", bls12381::g2_add);
fixture_test!(fixture_fail_g2_mul, "fail-blsG2Mul.json", bls12381::g2_mul);
fixture_test!(fixture_fail_g2_multiexp, "fail-blsG2MultiExp.json", bls12381::g2_multiexp);
fixture_test!(fixture_fail_pairing, "fail-blsPairing.json", bls12381::pairing);
fixture_test!(fixture_fail_map_g1, "fail-blsMapG1.json", bls12381::map_fp_to_g1);
fixture_test!(fixture_fail_map_g2, "fail-blsMapG2.json", bls12381::map_fp2_to_g2);

// ---------------------------------------------------------------------------------------------
// Differential vectors from the real Go precompiles (vm.PrecompiledContractsBLS[..].Run)
// ---------------------------------------------------------------------------------------------

#[derive(Deserialize)]
#[allow(non_snake_case)]
struct DiffVector {
    Precompile: String,
    Name: String,
    Input: String,
    #[serde(default)]
    Expected: Option<String>,
    #[serde(default)]
    ExpectedError: Option<String>,
}

fn precompile_fn(name: &str) -> Run {
    match name {
        "g1_add" => bls12381::g1_add,
        "g1_mul" => bls12381::g1_mul,
        "g1_multiexp" => bls12381::g1_multiexp,
        "g2_add" => bls12381::g2_add,
        "g2_mul" => bls12381::g2_mul,
        "g2_multiexp" => bls12381::g2_multiexp,
        "pairing" => bls12381::pairing,
        "map_g1" => bls12381::map_fp_to_g1,
        "map_g2" => bls12381::map_fp2_to_g2,
        other => panic!("unknown precompile {other}"),
    }
}

/// Runs tests/data/bls12381_diff.json (or the file named by `BLS12381_DIFF_FILE`, used for
/// larger ad-hoc oracle runs) and compares outputs and error strings exactly.
#[test]
fn go_differential() {
    let path = std::env::var("BLS12381_DIFF_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| data_path("bls12381_diff.json"));
    let raw = std::fs::read_to_string(&path).unwrap();
    let vectors: Vec<DiffVector> = serde_json::from_str(&raw).unwrap();
    assert!(vectors.len() > 1000, "too few differential vectors: {}", vectors.len());
    let mut failures = Vec::new();
    let (mut ok_count, mut err_count) = (0usize, 0usize);
    for (i, v) in vectors.iter().enumerate() {
        let got = precompile_fn(&v.Precompile)(&h(&v.Input));
        let got = match got {
            Ok(out) => format!("ok:{}", hex::encode(out)),
            Err(e) => format!("err:{e}"),
        };
        let want = match (&v.Expected, &v.ExpectedError) {
            (Some(e), None) => {
                ok_count += 1;
                format!("ok:{}", e.to_lowercase())
            }
            (None, Some(e)) => {
                err_count += 1;
                format!("err:{e}")
            }
            // Go returned an empty output (never expected here).
            (None, None) => "ok:".to_string(),
            _ => panic!("malformed vector {i}"),
        };
        if got != want {
            failures.push(format!("#{i} {} {}: got {got}, want {want}", v.Precompile, v.Name));
        }
    }
    eprintln!("{}: {} vectors ({ok_count} ok, {err_count} errors)", path.display(), vectors.len());
    assert!(failures.is_empty(), "{} of {} differential vectors failed:\n{}", failures.len(), vectors.len(), failures.join("\n"));
}

// ---------------------------------------------------------------------------------------------
// Internal consistency
// ---------------------------------------------------------------------------------------------

/// G1 generator, EIP-2537 encoding.
const G1_GEN: &str = "0000000000000000000000000000000017f1d3a73197d7942695638c4fa9ac0fc3688c4f9774b905a14e3a3f171bac586c55e83ff97a1aeffb3af00adb22c6bb0000000000000000000000000000000008b3f481e3aaa0f1a09e30ed741d8ae4fcf5e095d5d00af600db18cb2c04b3edd03cc744a2888ae40caa232946c5e7e1";
/// G2 generator, EIP-2537 encoding (x.c0, x.c1, y.c0, y.c1).
const G2_GEN: &str = "00000000000000000000000000000000024aa2b2f08f0a91260805272dc51051c6e47ad4fa403b02b4510b647ae3d1770bac0326a805bbefd48056c8c121bdb80000000000000000000000000000000013e02b6052719f607dacd3a088274f65596bd0d09920b61ab5da61bbdc7f5049334cf11213945d57e5ac7d055d042b7e000000000000000000000000000000000ce5d527727d6e118cc9cdc6da2e351aadfd9baa8cbdd3a76d429a695160d12c923ac9cc3baca289e193548608b82801000000000000000000000000000000000606c4a02ea734cc32acd2b02bc28b99cb3e287e85a763af267492ab572e99ab3f370d275cec1da1aaa9075ff05f79be";
/// Order of the prime subgroup r, big-endian.
const R: &str = "73eda753299d7d483339d80809a1d80553bda402fffe5bfeffffffff00000001";

fn scalar(hexstr: &str) -> [u8; 32] {
    let b = h(hexstr);
    let mut out = [0u8; 32];
    out[32 - b.len()..].copy_from_slice(&b);
    out
}

fn be_add(a: &[u8; 32], small: i64) -> [u8; 32] {
    let mut v = num_from(a);
    if small >= 0 {
        v += small as u128;
    } else {
        v -= (-small) as u128;
    }
    to_bytes(v)
}

// Minimal 256-bit arithmetic for tests: two u128 limbs (hi, lo).
#[derive(Clone, Copy)]
struct U256x(u128, u128);
impl std::ops::AddAssign<u128> for U256x {
    fn add_assign(&mut self, rhs: u128) {
        let (lo, c) = self.1.overflowing_add(rhs);
        self.1 = lo;
        self.0 = self.0.wrapping_add(c as u128);
    }
}
impl std::ops::SubAssign<u128> for U256x {
    fn sub_assign(&mut self, rhs: u128) {
        let (lo, b) = self.1.overflowing_sub(rhs);
        self.1 = lo;
        self.0 = self.0.wrapping_sub(b as u128);
    }
}
fn num_from(a: &[u8; 32]) -> U256x {
    U256x(u128::from_be_bytes(a[..16].try_into().unwrap()), u128::from_be_bytes(a[16..].try_into().unwrap()))
}
fn to_bytes(v: U256x) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[..16].copy_from_slice(&v.0.to_be_bytes());
    out[16..].copy_from_slice(&v.1.to_be_bytes());
    out
}

fn interesting_scalars() -> Vec<[u8; 32]> {
    let r = scalar(R);
    let two_r = {
        let mut v = num_from(&r);
        let (lo, c) = v.1.overflowing_add(v.1);
        v.0 = v.0 * 2 + c as u128;
        v.1 = lo;
        to_bytes(v)
    };
    let mut out = vec![
        [0u8; 32],
        scalar("01"),
        scalar("02"),
        scalar("03"),
        scalar("d201000000010001"),
        [0xff; 32],
        scalar("8000000000000000000000000000000000000000000000000000000000000000"),
        scalar("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"),
    ];
    for d in -3..=3 {
        out.push(be_add(&r, d));
        out.push(be_add(&two_r, d));
    }
    // Deterministic pseudo-random full-width scalars (xorshift64*).
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for _ in 0..12 {
        let mut s = [0u8; 32];
        for chunk in s.chunks_mut(8) {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            chunk.copy_from_slice(&state.wrapping_mul(0x2545_f491_4f6c_dd1d).to_be_bytes());
        }
        out.push(s);
    }
    // Scalar on which blst's windowed multiplication was observed to be wrong for (0, 2).
    out.push(scalar("8c1258acd66282b7ccc627f7f65e27faac425bfd0001a40100000000fffffffe"));
    out
}

fn g1_mul_input(point: &[u8], s: &[u8; 32]) -> Vec<u8> {
    [point, &s[..]].concat()
}

/// Order-3 G1 point (0, 2): on the curve y^2 = x^3 + 4, outside the prime-order subgroup.
fn g1_order3() -> Vec<u8> {
    let mut p = vec![0u8; 128];
    p[127] = 2;
    p
}

/// A G1 point on the curve but not in the subgroup: x = 1 is not on the curve, so search
/// small x via the fixture-independent route of mapping through `g1_add` acceptance.
fn g1_non_subgroup_points() -> Vec<Vec<u8>> {
    // (0, 2) has order 3; 2*(0,2) = (0, p-2); generator + (0,2) is outside the subgroup.
    let o3 = g1_order3();
    let g = h(G1_GEN);
    let sum = bls12381::g1_add(&[&g[..], &o3[..]].concat()).unwrap();
    let dbl = bls12381::g1_add(&[&o3[..], &o3[..]].concat()).unwrap();
    vec![o3, sum, dbl]
}

#[test]
fn g1_mul_matches_reference_double_and_add() {
    let mut points = vec![h(G1_GEN)];
    points.extend(g1_non_subgroup_points());
    for p in &points {
        for s in interesting_scalars() {
            let got = bls12381::g1_mul(&g1_mul_input(p, &s)).unwrap();
            let want = testing::g1_mul_reference(p, &s).unwrap();
            assert_eq!(hex::encode(got), hex::encode(want), "point {} scalar {}", hex::encode(p), hex::encode(s));
        }
    }
}

#[test]
fn g1_order3_point_behaviour() {
    let o3 = g1_order3();
    assert!(!testing::g1_in_subgroup(&o3).unwrap());
    // 3 * P = infinity, 2 * P = -P = (0, p - 2), P + P = 2P.
    let three = bls12381::g1_mul(&g1_mul_input(&o3, &scalar("03"))).unwrap();
    assert_eq!(three, vec![0u8; 128]);
    let two = bls12381::g1_mul(&g1_mul_input(&o3, &scalar("02"))).unwrap();
    let mut neg = vec![0u8; 128];
    neg[80..].copy_from_slice(&h("1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaa9"));
    assert_eq!(hex::encode(&two), hex::encode(&neg));
    assert_eq!(bls12381::g1_add(&[&o3[..], &o3[..]].concat()).unwrap(), two);
    // P + (-P) = infinity
    assert_eq!(bls12381::g1_add(&[&o3[..], &neg[..]].concat()).unwrap(), vec![0u8; 128]);
    // r * P for P of order 3 is not infinity (r mod 3 != 0), so the full scalar matters.
    let r_mul = bls12381::g1_mul(&g1_mul_input(&o3, &scalar(R))).unwrap();
    assert_ne!(r_mul, vec![0u8; 128]);
}

#[test]
fn g1_mul_by_two_equals_double_and_r_is_infinity() {
    let g = h(G1_GEN);
    let two = bls12381::g1_mul(&g1_mul_input(&g, &scalar("02"))).unwrap();
    let add = bls12381::g1_add(&[&g[..], &g[..]].concat()).unwrap();
    assert_eq!(two, add);
    assert_eq!(bls12381::g1_mul(&g1_mul_input(&g, &scalar(R))).unwrap(), vec![0u8; 128]);
    // (r + 1) * G = G for a subgroup point.
    assert_eq!(bls12381::g1_mul(&g1_mul_input(&g, &be_add(&scalar(R), 1))).unwrap(), g);
}

#[test]
fn g2_mul_matches_reference_double_and_add() {
    let g = h(G2_GEN);
    // Non-subgroup G2 point from Go's fail-blsPairing.json (on curve, wrong subgroup).
    let bad = non_subgroup_g2_from_fixture();
    assert!(!testing::g2_in_subgroup(&bad).unwrap());
    let shifted = bls12381::g2_add(&[&g[..], &bad[..]].concat()).unwrap();
    for p in [&g, &bad, &shifted] {
        for s in interesting_scalars() {
            let got = bls12381::g2_mul(&[&p[..], &s[..]].concat()).unwrap();
            let want = testing::g2_mul_reference(p, &s).unwrap();
            assert_eq!(hex::encode(got), hex::encode(want), "scalar {}", hex::encode(s));
        }
    }
}

fn non_subgroup_g2_from_fixture() -> Vec<u8> {
    let v = load("precompiles/fail-blsPairing.json");
    let case = v.iter().find(|v| v.ExpectedError.as_deref() == Some("g2 point is not on correct subgroup")).unwrap();
    // The non-subgroup G2 point is in the second pair.
    h(&case.Input)[384 + 128..768].to_vec()
}

#[test]
fn g2_mul_by_two_equals_double() {
    let g = h(G2_GEN);
    let two = bls12381::g2_mul(&[&g[..], &scalar("02")[..]].concat()).unwrap();
    let add = bls12381::g2_add(&[&g[..], &g[..]].concat()).unwrap();
    assert_eq!(two, add);
    assert_eq!(bls12381::g2_mul(&[&g[..], &scalar(R)[..]].concat()).unwrap(), vec![0u8; 256]);
}

#[test]
fn multiexp_bucket_method_matches_sum_of_products() {
    // Use enough pairs to exercise every window size branch, including non-subgroup points
    // and duplicates.
    let mut g1_points = vec![h(G1_GEN)];
    g1_points.extend(g1_non_subgroup_points());
    let scalars = interesting_scalars();
    for n in [1usize, 2, 5, 8, 16, 20, 48, 130] {
        let mut input = Vec::new();
        for i in 0..n {
            input.extend_from_slice(&g1_points[i % g1_points.len()]);
            input.extend_from_slice(&scalars[(i * 7 + n) % scalars.len()]);
        }
        assert_eq!(
            hex::encode(bls12381::g1_multiexp(&input).unwrap()),
            hex::encode(testing::g1_multiexp_reference(&input).unwrap()),
            "g1 n={n}"
        );
    }
    let g2 = h(G2_GEN);
    let bad = non_subgroup_g2_from_fixture();
    let g2_points = [g2.clone(), bad.clone(), bls12381::g2_add(&[&g2[..], &bad[..]].concat()).unwrap()];
    for n in [1usize, 5, 16, 50] {
        let mut input = Vec::new();
        for i in 0..n {
            input.extend_from_slice(&g2_points[i % g2_points.len()]);
            input.extend_from_slice(&scalars[(i * 5 + n) % scalars.len()]);
        }
        assert_eq!(
            hex::encode(bls12381::g2_multiexp(&input).unwrap()),
            hex::encode(testing::g2_multiexp_reference(&input).unwrap()),
            "g2 n={n}"
        );
    }
}

#[test]
fn pairing_bilinearity() {
    // e(a*G1, b*G2) * e(-(a*b)*G1, G2) == 1
    let g1 = h(G1_GEN);
    let g2 = h(G2_GEN);
    let a = scalar("05");
    let b = scalar("07");
    let r = scalar(R);
    let ab_neg = be_add(&r, -35);
    let a_g1 = bls12381::g1_mul(&g1_mul_input(&g1, &a)).unwrap();
    let b_g2 = bls12381::g2_mul(&[&g2[..], &b[..]].concat()).unwrap();
    let nab_g1 = bls12381::g1_mul(&g1_mul_input(&g1, &ab_neg)).unwrap();
    let input = [&a_g1[..], &b_g2[..], &nab_g1[..], &g2[..]].concat();
    let mut one = vec![0u8; 32];
    one[31] = 1;
    assert_eq!(bls12381::pairing(&input).unwrap(), one);
    let input = [&a_g1[..], &b_g2[..], &a_g1[..], &g2[..]].concat();
    assert_eq!(bls12381::pairing(&input).unwrap(), vec![0u8; 32]);
    // Only infinity pairs: empty product -> 1.
    let inf_pair = [&vec![0u8; 128][..], &g2[..]].concat();
    assert_eq!(bls12381::pairing(&inf_pair).unwrap(), one);
}

#[test]
fn pairing_error_precedence() {
    let g1 = h(G1_GEN);
    let g2 = h(G2_GEN);
    let bad2 = non_subgroup_g2_from_fixture();
    let o3 = g1_order3();
    let inf1 = vec![0u8; 128];
    // infinity G1 with non-subgroup G2 still fails on the G2 check.
    let e = bls12381::pairing(&[&inf1[..], &bad2[..]].concat()).unwrap_err();
    assert_eq!(e.to_string(), "g2 point is not on correct subgroup");
    // non-subgroup G1 with non-subgroup G2: G1 error first.
    let e = bls12381::pairing(&[&o3[..], &bad2[..]].concat()).unwrap_err();
    assert_eq!(e.to_string(), "g1 point is not on correct subgroup");
    // Subgroup failure in pair 0 beats a decode failure in pair 1.
    let mut bad_top = g1.clone();
    bad_top[0] = 1;
    let e = bls12381::pairing(&[&g1[..], &bad2[..], &bad_top[..], &g2[..]].concat()).unwrap_err();
    assert_eq!(e.to_string(), "g2 point is not on correct subgroup");
    // Decode of G2 in pair 0 beats the G1 subgroup check in pair 0.
    let mut bad_g2 = g2.clone();
    bad_g2[255] ^= 1;
    let e = bls12381::pairing(&[&o3[..], &bad_g2[..]].concat()).unwrap_err();
    assert_eq!(e.to_string(), "point is not on curve");
}

#[test]
fn decode_error_precedence() {
    let g = h(G1_GEN);
    // x = p (modulus error) with a bad top byte in y: top bytes error wins.
    let mut p = g.clone();
    p[16..64].copy_from_slice(&h("1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaab"));
    p[64] = 1;
    let input = g1_mul_input(&p, &scalar("01"));
    assert_eq!(bls12381::g1_mul(&input).unwrap_err(), Error::InvalidFieldElementTopBytes);
    p[64] = 0;
    let input = g1_mul_input(&p, &scalar("01"));
    assert_eq!(bls12381::g1_mul(&input).unwrap_err(), Error::MustBeLessThanModulus);
    // y = p with x valid: modulus error before on-curve check.
    let mut p = g.clone();
    p[80..128].copy_from_slice(&h("1a0111ea397fe69a4b1ba7b6434bacd764774b84f38512bf6730d2a0f6b0f6241eabfffeb153ffffb9feffffffffaaab"));
    assert_eq!(bls12381::g1_add(&[&p[..], &g[..]].concat()).unwrap_err(), Error::MustBeLessThanModulus);
    // G2: modulus in x.c0 but top byte in y.c1 -> top bytes.
    let mut q = h(G2_GEN);
    q[16..64].copy_from_slice(&[0xff; 48]);
    q[192] = 1;
    assert_eq!(bls12381::g2_add(&[&q[..], &h(G2_GEN)[..]].concat()).unwrap_err(), Error::InvalidFieldElementTopBytes);
    q[192] = 0;
    assert_eq!(bls12381::g2_add(&[&q[..], &h(G2_GEN)[..]].concat()).unwrap_err(), Error::MustBeLessThanModulus);
}

#[test]
fn error_strings() {
    assert_eq!(Error::InvalidInputLength.to_string(), "invalid input length");
    assert_eq!(Error::InvalidFieldElementTopBytes.to_string(), "invalid field element top bytes");
    assert_eq!(Error::MustBeLessThanModulus.to_string(), "must be less than modulus");
    assert_eq!(Error::PointNotOnCurve.to_string(), "point is not on curve");
    assert_eq!(Error::G1PointSubgroup.to_string(), "g1 point is not on correct subgroup");
    assert_eq!(Error::G2PointSubgroup.to_string(), "g2 point is not on correct subgroup");
}
