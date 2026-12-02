//! Rule 10: the Rust client and the Go client (the real `private` package, built into the
//! `ptmoracle` binary) run the same script of operations against the mock Tessera of
//! `acceptance/compat/mock_ptm.py`. The results and the request streams the mock logged
//! (method, path, Content-type/Accept, body bytes) must be identical.
//!
//! `QUORUM_PTM_ORACLE` overrides the oracle path; `QUORUM_PTM_MOCK` the mock path. The tests
//! fail when either is missing.

use quorum_common::{base64, bytes_to_encrypted_payload_hash, EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use quorum_private::engine::*;
use quorum_private::PrivateTransactionManager;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// PORTING.md rule 11: the only allowed opt-out of the Go oracle tests.
fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): needs the Go oracle");
        return true;
    }
    false
}

fn oracle() -> PathBuf {
    let p = PathBuf::from(std::env::var("QUORUM_PTM_ORACLE").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/chain/ptmoracle/ptmoracle".into()));
    assert!(p.exists(), "Go oracle {} is missing (build it: scratch/chain/ptmoracle, `go build`)", p.display());
    p
}

fn mock_script() -> PathBuf {
    let p = PathBuf::from(std::env::var("QUORUM_PTM_MOCK").unwrap_or_else(|_| format!("{}/../../acceptance/compat/mock_ptm.py", env!("CARGO_MANIFEST_DIR"))));
    assert!(p.exists(), "mock PTM {} is missing", p.display());
    p
}

fn script_path() -> String {
    format!("{}/tests/testdata/ptm_script.json", env!("CARGO_MANIFEST_DIR"))
}

struct Mock {
    child: Child,
    port: u16,
    log: PathBuf,
    store: PathBuf,
}

impl Drop for Mock {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.log);
        let _ = std::fs::remove_file(&self.store);
    }
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn start_mock(tag: &str) -> Mock {
    let port = free_port();
    let dir = std::env::temp_dir();
    let id = format!("qptm-{}-{}-{}", tag, std::process::id(), port);
    let (log, store) = (dir.join(format!("{id}.log")), dir.join(format!("{id}.json")));
    let child = Command::new("python3")
        .arg(mock_script())
        .args(["--port", &port.to_string(), "--store"])
        .arg(&store)
        .arg("--log")
        .arg(&log)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("python3 is required to run the mock PTM");
    let m = Mock { child, port, log, store };
    // wait until it answers /upcheck
    for _ in 0..100 {
        if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.write_all(b"GET /upcheck HTTP/1.0\r\n\r\n");
            let mut buf = String::new();
            let _ = s.read_to_string(&mut buf);
            if buf.contains("200") {
                return m;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!("mock PTM did not start");
}

fn extra_json(e: &Option<ExtraMetadata>) -> Value {
    match e {
        None => Value::Null,
        Some(e) => {
            let mut ac = e.ac_hashes.to_base64s();
            ac.sort();
            json!({"ac": ac, "root": hex::encode(e.ac_merkle_root.0), "flag": e.privacy_flag.0, "managed": e.managed_parties, "sender": e.sender, "mandatory": e.mandatory_recipients})
        }
    }
}

fn opt_hex(b: &Option<Vec<u8>>) -> Value {
    match b {
        None => Value::Null,
        Some(b) => Value::String(hex::encode(b)),
    }
}

fn str_list(v: &Value) -> Vec<String> {
    v.as_array().map(|a| a.iter().map(|s| s.as_str().unwrap().to_string()).collect()).unwrap_or_default()
}

fn hash_of(hashes: &HashMap<String, EncryptedPayloadHash>, s: &str) -> EncryptedPayloadHash {
    if s.is_empty() || s == "empty" {
        EncryptedPayloadHash::default()
    } else if let Some(b) = s.strip_prefix("b64:") {
        EncryptedPayloadHash::from_base64(b).unwrap()
    } else {
        hashes[s]
    }
}

/// Runs the script with the Rust client; returns one JSON object per operation like the oracle.
fn run_rust(base_url: &str) -> Vec<Value> {
    let ops: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(script_path()).unwrap()).unwrap();
    let mut cfg = quorum_common::http::default_config();
    cfg.connection_type = quorum_common::http::HTTP_CONNECTION.into();
    cfg.http_url = base_url.into();
    cfg.tls_mode = quorum_common::http::TLS_OFF.into();
    let ptm = quorum_private::new_private_tx_manager(&cfg).unwrap();
    let mut hashes: HashMap<String, EncryptedPayloadHash> = HashMap::new();
    let mut out = Vec::new();
    for (i, o) in ops.iter().enumerate() {
        let name = o["op"].as_str().unwrap();
        let hex_field = |k: &str| hex::decode(o.get(k).and_then(|v| v.as_str()).unwrap_or("")).unwrap();
        let payload = hex_field("payload_hex");
        let from = o.get("from").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let to = str_list(&o["to"]);
        let extra = {
            let mut ac = EncryptedPayloadHashes::new();
            for n in str_list(&o["ac"]) {
                ac.add(hash_of(&hashes, &n));
            }
            let root = o.get("root_hex").and_then(|v| v.as_str()).unwrap_or("");
            ExtraMetadata {
                ac_hashes: ac,
                ac_merkle_root: if root.is_empty() { Hash::default() } else { Hash::from_slice(&hex::decode(root).unwrap()) },
                privacy_flag: PrivacyFlagType(o.get("flag").and_then(|v| v.as_u64()).unwrap_or(0)),
                mandatory_recipients: str_list(&o["mandatory"]),
                ..Default::default()
            }
        };
        let hash_arg = hash_of(&hashes, o.get("hash").and_then(|v| v.as_str()).unwrap_or(""));
        let mut res = json!({"i": i, "op": name});
        let r: Result<Option<Value>, PtmError> = (|| -> Result<Option<Value>, PtmError> {
            Ok(match name {
                "groups" => {
                    let g = ptm.groups()?;
                    Some(Value::String(format!("[{}]", g.iter().map(|g| g.to_json()).collect::<Vec<_>>().join(","))))
                }
                "features" => {
                    res["name"] = json!(ptm.name());
                    Some(json!([ptm.has_feature(PRIVACY_ENHANCEMENTS), ptm.has_feature(MULTI_TENANCY), ptm.has_feature(MULTIPLE_PRIVATE_STATES), ptm.has_feature(MANDATORY_RECIPIENTS)]))
                }
                "store_raw" => {
                    let h = ptm.store_raw(&payload, &from)?;
                    hashes.insert(o["id"].as_str().unwrap().into(), h);
                    Some(json!(h.to_base64()))
                }
                "send" => {
                    let (sender, parties, h) = ptm.send(&payload, &from, &to, &extra)?;
                    hashes.insert(o["id"].as_str().unwrap().into(), h);
                    Some(json!({"sender": sender, "parties": parties, "hash": h.to_base64()}))
                }
                "send_signed_tx" => {
                    let (sender, parties, b) = ptm.send_signed_tx(&hash_arg, &to, &extra)?;
                    Some(json!({"sender": sender, "parties": parties, "hash": hex::encode(b)}))
                }
                "receive" => {
                    let (sender, parties, data, e) = ptm.receive(&hash_arg)?;
                    Some(json!({"sender": sender, "parties": parties, "data": opt_hex(&data), "extra": extra_json(&e)}))
                }
                "receive_raw" => {
                    let (data, sender, e) = ptm.receive_raw(&hash_arg)?;
                    Some(json!({"sender": sender, "data": opt_hex(&data), "extra": extra_json(&e)}))
                }
                "is_sender" => Some(json!(ptm.is_sender(&hash_arg)?)),
                "participants" => Some(json!(ptm.get_participants(&hash_arg)?)),
                "mandatory" => Some(json!(ptm.get_mandatory(&hash_arg)?)),
                "encrypt" => Some(json!(String::from_utf8(ptm.encrypt_payload(&payload, &from, &to, &extra)?).unwrap())),
                "decrypt" => {
                    let req = quorum_common::DecryptRequest {
                        sender_key: hex_field("sender_key_hex"),
                        cipher_text: hex_field("cipher_text_hex"),
                        cipher_text_nonce: hex_field("nonce_hex"),
                        recipient_boxes: str_list(&o["boxes"]),
                        recipient_nonce: hex_field("recipient_nonce_hex"),
                        recipient_keys: str_list(&o["recipient_keys"]),
                    };
                    let (b, e) = ptm.decrypt_payload(&req)?;
                    Some(json!({"data": opt_hex(&Some(b)), "extra": extra_json(&Some(e))}))
                }
                other => panic!("unknown op {other}"),
            })
        })();
        match r {
            Ok(Some(v)) => res["out"] = v,
            Ok(None) => {}
            Err(e) => res["err"] = json!(e.0),
        }
        out.push(res);
    }
    let _ = (base64::encode_std(b""), bytes_to_encrypted_payload_hash(b""));
    out
}

fn run_go(base_url: &str) -> Vec<Value> {
    let out = Command::new(oracle()).args(["client", base_url, &script_path()]).output().unwrap();
    assert!(out.status.success(), "oracle failed: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Date headers and pointer addresses are the only run-dependent parts of Go's `%+v` dump.
fn normalize(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("Date:[") {
            let end = r.find(']').unwrap();
            out.push_str("Date:[X]");
            rest = &r[end + 1..];
        } else if rest.starts_with("0xc") {
            let n = rest[3..].chars().take_while(|c| c.is_ascii_hexdigit()).count();
            out.push_str("0xPTR");
            rest = &rest[3 + n..];
        } else {
            let c = rest.chars().next().unwrap();
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
    }
    out
}

fn normalize_value(v: &mut Value) {
    if let Some(e) = v.get_mut("err") {
        *e = Value::String(normalize(e.as_str().unwrap()));
    }
}

fn read_log(m: &Mock) -> Vec<Value> {
    std::fs::read_to_string(&m.log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn go_and_rust_clients_agree_against_the_mock_ptm() {
    if no_go_oracle() {
        return;
    }
    let (go_mock, rust_mock) = (start_mock("go"), start_mock("rust"));
    let go = run_go(&format!("http://127.0.0.1:{}", go_mock.port));
    let rust = run_rust(&format!("http://127.0.0.1:{}", rust_mock.port));
    assert_eq!(go.len(), rust.len());
    assert!(go.len() >= 36);
    let mut errors = 0;
    for (g, r) in go.iter().zip(rust.iter()) {
        let (mut g, mut r) = (g.clone(), r.clone());
        normalize_value(&mut g);
        normalize_value(&mut r);
        assert_eq!(g, r, "operation {} ({}) differs between Go and Rust", g["i"], g["op"]);
        if g.get("err").is_some() {
            errors += 1;
        }
    }
    assert!(errors >= 4, "the script is expected to exercise error paths (got {errors})");
    // the request streams the mock saw
    let (gl, rl) = (read_log(&go_mock), read_log(&rust_mock));
    assert!(gl.len() >= 25, "{} requests", gl.len());
    assert_eq!(gl.len(), rl.len(), "number of requests");
    for (i, (a, b)) in gl.iter().zip(rl.iter()).enumerate() {
        assert_eq!(a, b, "request {i} differs: go={a} rust={b}");
    }
}
