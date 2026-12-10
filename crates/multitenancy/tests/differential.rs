//! Rule 10: random URLs and access tokens are run through Go's `net/url` + `multitenancy`
//! (the `ptmoracle mt` command) and through this crate; every field must agree.

use quorum_common::Address;
use quorum_multitenancy::*;
use quorum_rpc::security::{GrantedAuthority, PreAuthenticatedToken};
use quorum_types::PrivateStateIdentifier;
use serde_json::{json, Value};
use std::process::Command;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[(self.next() % v.len() as u64) as usize]
    }
}

/// PORTING.md rule 11: the only allowed opt-out of the Go oracle tests.
fn no_go_oracle() -> bool {
    if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
        eprintln!("SKIPPED (QUORUM_NO_GO_ORACLE=1): needs the Go oracle");
        return true;
    }
    false
}

fn oracle() -> String {
    let p = std::env::var("QUORUM_PTM_ORACLE").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/scratch/chain/ptmoracle/ptmoracle".into());
    assert!(std::path::Path::new(&p).exists(), "Go oracle {p} is missing");
    p
}

#[test]
fn go_and_rust_agree_on_url_parsing_and_authorization() {
    if no_go_oracle() {
        return;
    }
    let mut r = Rng(0x9E3779B97F4A7C15);
    let schemes = ["psi", "PSI", "rpc", "http", "", "1x", "a+b", "-x", "ps i", "é"];
    let seps = ["://", ":", "//", ":/", "", "://:"];
    let hosts = ["arbitrary.psi1", "Host", "h:80", "h:x", "[::1]", "[::1]:8", "a b", "a%41", "a%zz", "%25", "", "ho%00st", "a@b", "user:pw@h", "h:", "[::1", "::1", "h%2fx", "a_b", "h~", "[fe80::1%25en0]"];
    let paths = ["", "/", "/p", "/%41", "/%zz", "/a b", "/a/b/c", "/%2F", "/é"];
    let queries = ["", "?", "?node.eoa=0xaaa", "?node.eoa=0x0&self.eoa=0xbbb&self.eoa=0xccc", "?a=%zz", "?a=b;c", "?x=1&x=2&&y", "?k=v+w", "?%41=%42", "?=x", "?a=b=c", "?a%20b=c%2Bd"];
    let frags = ["", "", "#f", "#%zz", "#a b", "#"];
    let mut urls = vec![];
    for _ in 0..4000 {
        let s = format!("{}{}{}{}{}{}", r.pick(&schemes), r.pick(&seps), r.pick(&hosts), r.pick(&paths), r.pick(&queries), r.pick(&frags));
        urls.push(s);
    }
    // well-formed ones the authorization code really sees
    for h in ["p1", "P1", "arbitrary.psi1"] {
        for q in ["", "?node.eoa=0x0", "?self.eoa=0x0&node.eoa=0x1", "?node.eoa=0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            urls.push(format!("psi://{h}{q}"));
        }
    }

    let eoas = ["0x0000000000000000000000000000000000000000", "0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "0x000000000000000000000000000000000000000c", "0xDF08AAD9D60F2227FDAED44DFFD22753FAF3D676"];
    let psis = ["p1", "P1", "p2", "", "arbitrary.psi1"];
    let grants = ["psi://p1?node.eoa=0x0", "psi://P1?self.eoa=0x0", "psi://p1", "psi://p2?node.eoa=0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "psi://p1?node.eoa=0x0&self.eoa=0x000000000000000000000000000000000000000c", "rpc://eth_call", "psi://p1?node.eoa=0xdf08aad9d60f2227fdaed44dffd22753faf3d676", "%zz", "psi://p1?self.eoa=0x000000000000000000000000000000000000000c&self.eoa=0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "psi://", "PSI://p2?self.eoa=0x0"];
    let kinds = ["none", "node", "self"];
    let mut cases = vec![];
    for _ in 0..4000 {
        let n = (r.next() % 4) as usize;
        let granted: Vec<&str> = (0..n).map(|_| *r.pick(&grants)).collect();
        cases.push(json!({"granted": granted, "psi": r.pick(&psis), "kind": r.pick(&kinds), "eoa": r.pick(&eoas)}));
    }
    let input = json!({"urls": urls, "cases": cases});
    let path = std::env::temp_dir().join(format!("mt-input-{}.json", std::process::id()));
    std::fs::write(&path, serde_json::to_vec(&input).unwrap()).unwrap();
    let out = Command::new(oracle()).args(["mt", path.to_str().unwrap()]).output().unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let go: Value = serde_json::from_slice(&out.stdout).unwrap();

    // URLs
    let (mut ok, mut bad) = (0, 0);
    for (u, g) in urls.iter().zip(go["urls"].as_array().unwrap()) {
        match gourl::parse(u) {
            Err(e) => {
                assert_eq!(g["err"].as_str(), Some(e.as_str()), "parse error of {u:?}");
                bad += 1;
            }
            Ok(p) => {
                assert!(g.get("err").is_none(), "Go rejects {u:?}: {g}");
                assert_eq!(g["scheme"], p.scheme, "scheme of {u:?}");
                assert_eq!(g["host"], p.host, "host of {u:?}");
                assert_eq!(g["path"], p.path, "path of {u:?}");
                assert_eq!(g["raw_query"], p.raw_query, "raw query of {u:?}");
                assert_eq!(g["opaque"], p.opaque, "opaque of {u:?}");
                assert_eq!(g["fragment"], p.fragment, "fragment of {u:?}");
                let q = gourl::query(&p.raw_query);
                let go_q: Vec<(String, Vec<String>)> = g["query"].as_array().unwrap().iter().map(|kv| (kv[0].as_str().unwrap().to_string(), kv[1].as_array().unwrap().iter().map(|s| s.as_str().unwrap().to_string()).collect())).collect();
                assert_eq!(q.into_iter().collect::<Vec<_>>(), go_q, "query of {u:?}");
                let mut vals = gourl::query(&p.raw_query);
                assert_eq!(g["encode"].as_str().unwrap(), gourl::encode(&vals), "Values.Encode of {u:?}");
                vals.clear();
                ok += 1;
            }
        }
    }
    assert!(ok > 500 && bad > 500, "the corpus exercises both outcomes (ok {ok}, rejected {bad})");

    // authorization
    let (mut authorized, mut denied, mut extracted) = (0, 0, 0);
    for (c, g) in cases.iter().zip(go["cases"].as_array().unwrap()) {
        let token = PreAuthenticatedToken { authorities: c["granted"].as_array().unwrap().iter().map(|s| GrantedAuthority { raw: s.as_str().unwrap().into(), ..Default::default() }).collect(), ..Default::default() };
        let psi = PrivateStateIdentifier::from(c["psi"].as_str().unwrap());
        let eoa = Address::from_hex(c["eoa"].as_str().unwrap());
        let attr = PrivateStateSecurityAttribute::new().with_psi(psi.clone());
        let attr = match c["kind"].as_str().unwrap() {
            "node" => attr.with_node_eoa(eoa),
            "self" => attr.with_self_eoa(eoa),
            _ => attr,
        };
        let a = is_authorized(&token, &[&attr]);
        assert_eq!(g["authorized"], a.clone().unwrap_or(false), "IsAuthorized {c}");
        assert_eq!(g.get("authorized_err").map(|e| e.as_str().unwrap().to_string()), a.clone().err(), "IsAuthorized error {c}");
        assert_eq!(g["attr"].as_str().unwrap(), attr.to_string(), "attribute String {c}");
        assert_eq!(g["psi_authorized"], is_psi_authorized(&token, &psi).unwrap(), "IsPSIAuthorized {c}");
        let e = extract_psi(&token);
        assert_eq!(g["extracted"].as_str().unwrap(), e.clone().map(|p| p.to_string()).unwrap_or_default(), "ExtractPSI {c}");
        assert_eq!(g.get("extract_err").map(|e| e.as_str().unwrap().to_string()), e.clone().err(), "ExtractPSI error {c}");
        if a.unwrap() {
            authorized += 1
        } else {
            denied += 1
        }
        if e.is_ok() {
            extracted += 1
        }
    }
    assert!(authorized > 100 && denied > 100 && extracted > 100, "authorized {authorized}, denied {denied}, extracted {extracted}");
}
