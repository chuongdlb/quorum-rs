//! ethereum/tests RLPTests, interpreted as Go tests/rlp_test_util.go does:
//! - `"in": "VALID"/"INVALID"`: `DecodeBytes(out, new(interface{}))` must succeed/fail;
//! - otherwise `in` is translated (number -> uint64, "#123" -> big int, string -> bytes,
//!   array -> list), must encode to `out`, and `out` is decoded with a Stream driven by `in`.

use num_bigint::BigUint;
use quorum_rlp::*;
use serde_json::Value as Json;
use std::path::{Path, PathBuf};

const DIR: &str = "/Users/henry/source/quorum-rs-toolchain/ethereum-tests/RLPTests";

enum In {
    Uint(u64),
    Big(BigUint),
    Bytes(Vec<u8>),
    List(Vec<In>),
}

fn translate(v: &Json) -> In {
    match v {
        // Go: float64 -> uint64(v)
        Json::Number(n) => In::Uint(n.as_f64().unwrap() as u64),
        Json::String(s) if s.starts_with('#') => In::Big(BigUint::parse_bytes(s[1..].as_bytes(), 10).expect("bad big int")),
        Json::String(s) => In::Bytes(s.as_bytes().to_vec()),
        Json::Array(a) => In::List(a.iter().map(translate).collect()),
        other => panic!("can't handle {other:?}"),
    }
}

fn encode_in(v: &In, out: &mut Vec<u8>) {
    match v {
        In::Uint(u) => u.rlp_append(out),
        In::Big(b) => b.rlp_append(out),
        In::Bytes(b) => append_bytes(out, b),
        In::List(l) => encode_list(out, |o| l.iter().for_each(|e| encode_in(e, o))),
    }
}

fn check_stream(s: &mut Stream<&[u8]>, exp: &In) -> std::result::Result<(), String> {
    match exp {
        In::Uint(u) => {
            let got = s.uint().map_err(|e| format!("Uint: {e}"))?;
            if got != *u {
                return Err(format!("Uint result mismatch: got {got}, want {u}"));
            }
        }
        In::Big(b) => {
            let got = s.decode::<BigUint>().map_err(|e| format!("Big: {e}"))?;
            if got != *b {
                return Err(format!("Big result mismatch: got {got}"));
            }
        }
        In::Bytes(b) => {
            let got = s.bytes().map_err(|e| format!("Bytes: {e}"))?;
            if got != *b {
                return Err(format!("Bytes result mismatch: got {}", hex::encode(got)));
            }
        }
        In::List(l) => {
            s.list().map_err(|e| format!("List: {e}"))?;
            for (i, v) in l.iter().enumerate() {
                check_stream(s, v).map_err(|e| format!("[{i}] {e}"))?;
            }
            s.list_end().map_err(|e| format!("ListEnd: {e}"))?;
        }
    }
    Ok(())
}

fn from_hex(s: &str) -> Vec<u8> {
    let s = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).unwrap_or(s);
    let s = if s.len() % 2 == 1 { format!("0{s}") } else { s.to_string() };
    hex::decode(s).expect("invalid hex in Out")
}

fn run_file(path: &Path, counts: &mut [usize; 3]) {
    let j: Json = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for (name, t) in j.as_object().unwrap() {
        let out = from_hex(t["out"].as_str().unwrap());
        let input = &t["in"];
        if input == "VALID" || input == "INVALID" {
            let valid = input == "VALID";
            let r = decode::<quorum_rlp::Value>(&out);
            assert_eq!(r.is_ok(), valid, "{}/{name}: decode result {r:?}", path.display());
            counts[if valid { 0 } else { 1 }] += 1;
            continue;
        }
        let v = translate(input);
        let mut b = Vec::new();
        encode_in(&v, &mut b);
        assert_eq!(hex::encode(&b), hex::encode(&out), "{}/{name}: encode", path.display());
        let mut s = Stream::from_bytes(&out, 0);
        if let Err(e) = check_stream(&mut s, &v) {
            panic!("{}/{name}: {e}", path.display());
        }
        counts[2] += 1;
    }
}

fn walk(dir: &Path, files: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            walk(&p, files);
        } else if p.extension().is_some_and(|x| x == "json") {
            files.push(p);
        }
    }
}

#[test]
fn rlp_tests() {
    let mut files = Vec::new();
    walk(Path::new(DIR), &mut files);
    files.sort();
    assert!(files.len() >= 3, "fixtures missing under {DIR}");
    let mut counts = [0usize; 3];
    for f in &files {
        run_file(f, &mut counts);
    }
    eprintln!("RLPTests: {} files, valid={} invalid={} encode+stream={}", files.len(), counts[0], counts[1], counts[2]);
    assert!(counts[1] >= 20 && counts[2] >= 20, "too few fixture cases: {counts:?}");
}
