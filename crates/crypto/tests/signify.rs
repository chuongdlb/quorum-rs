//! Ports of Go `crypto/signify/signify_test.go` plus differential output vectors from Go.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use quorum_crypto::signify::*;
use serde::Deserialize;

const TEST_SEC_KEY: &str = "RWRCSwAAAABVN5lr2JViGBN8DhX3/Qb/0g0wBdsNAR/APRW2qy9Fjsfr12sK2cd3URUFis1jgzQzaoayK8x4syT4G3Gvlt9RwGIwUYIQW/0mTeI+ECHu1lv5U4Wa2YHEPIesVPyRm5M=";
const TEST_PUB_KEY: &str = "RWTAPRW2qy9FjsBiMFGCEFv9Jk3iPhAh7tZb+VOFmtmBxDyHrFT8kZuT";

fn tmpdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("qrs-signify-{}-{}", std::process::id(), name));
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn signify_verifies_with_ed25519() {
    let dir = tmpdir("verify");
    let input = dir.join("data");
    let data: Vec<u8> = (0..1024u32).map(|i| (i * 31 % 251) as u8).collect();
    std::fs::write(&input, &data).unwrap();
    let sigfile = dir.join("data.sig");
    sign_file(input.to_str().unwrap(), sigfile.to_str().unwrap(), TEST_SEC_KEY, "clé", "croissants").unwrap();

    let text = std::fs::read_to_string(&sigfile).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[0], "untrusted comment: clé");
    assert_eq!(lines[2], "trusted comment: croissants");
    let pk = base64_decode(TEST_PUB_KEY.as_bytes()).unwrap();
    let vk = VerifyingKey::from_bytes(pk[10..42].try_into().unwrap()).unwrap();
    let data_sig = base64_decode(lines[1].as_bytes()).unwrap();
    assert_eq!(&data_sig[..2], b"Ed");
    assert_eq!(&data_sig[2..10], &pk[2..10]);
    let raw = Signature::from_slice(&data_sig[10..]).unwrap();
    vk.verify(&data, &raw).expect("data signature");
    let comment_sig = Signature::from_slice(&base64_decode(lines[3].as_bytes()).unwrap()).unwrap();
    let mut ci = raw.to_bytes().to_vec();
    ci.extend_from_slice(b"croissants");
    vk.verify(&ci, &comment_sig).expect("comment signature");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn trusted_comment_too_many_lines() {
    let dir = tmpdir("lines");
    let input = dir.join("data");
    std::fs::write(&input, [1u8; 16]).unwrap();
    let out = dir.join("out");
    let e = sign_file(input.to_str().unwrap(), out.to_str().unwrap(), TEST_SEC_KEY, "", "crois\nsants").unwrap_err();
    assert_eq!(e.to_string(), "trusted comment must not contain newline");
    // a lone CR is accepted
    sign_file(input.to_str().unwrap(), out.to_str().unwrap(), TEST_SEC_KEY, "crois\rsants", "").unwrap();
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn default_comments() {
    let dir = tmpdir("defaults");
    let input = dir.join("data");
    std::fs::write(&input, [1u8; 16]).unwrap();
    let out = dir.join("out");
    sign_file(input.to_str().unwrap(), out.to_str().unwrap(), TEST_SEC_KEY, "", "").unwrap();
    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.split('\n').collect();
    assert_eq!(lines[0], format!("untrusted comment: verify with {}.pub", input.display()));
    assert!(lines[2].starts_with("trusted comment: timestamp:"));
    assert!(lines[2]["trusted comment: timestamp:".len()..].parse::<u64>().is_ok());
    assert_eq!(lines[4], "");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_input_error_text() {
    let e = sign_file("/nonexistent/file", "/tmp/x.sig", TEST_SEC_KEY, "a", "b").unwrap_err();
    assert_eq!(e.to_string(), "open /nonexistent/file: no such file or directory");
}

#[derive(Deserialize)]
struct V {
    data: String,
    key: String,
    untrusted: String,
    trusted: String,
    out: String,
    err: String,
}

#[test]
fn differential_vs_go() {
    let v: Vec<V> = serde_json::from_str(include_str!("data/signify.json")).unwrap();
    let dir = tmpdir("diff");
    let input = dir.join("in.bin");
    let sig = dir.join("in.bin.sig");
    let (mut ok, mut bad) = (0, 0);
    for t in &v {
        std::fs::write(&input, hex::decode(&t.data).unwrap()).unwrap();
        std::fs::remove_file(&sig).ok();
        let r = sign_file(input.to_str().unwrap(), sig.to_str().unwrap(), &t.key, &t.untrusted, &t.trusted);
        match r {
            Ok(()) => {
                assert!(t.err.is_empty(), "go error {:?} but rust succeeded (key {})", t.err, t.key);
                assert_eq!(std::fs::read_to_string(&sig).unwrap(), t.out);
                ok += 1;
            }
            Err(e) => {
                assert_eq!(e.to_string(), t.err, "key {}", t.key);
                bad += 1;
            }
        }
    }
    assert_eq!((ok, bad), (42, 14));
    std::fs::remove_dir_all(&dir).ok();
}
