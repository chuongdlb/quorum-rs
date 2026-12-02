//! Differential tests against the Go `p2p/dnsdisc` package (oracle `oracle/dnsgo`, a thin CLI
//! over the unmodified Go code): base32 decoding, tree construction/signing/TXT output, and
//! syncing in both directions, including the exact error texts for corrupted trees.

use super::base32;
use super::client::{Client, Config};
use super::client_tests::MapResolver;
use super::error::Error;
use super::tree::{make_tree, sort_by_id, Tree};
use super::tree_tests::{test_keys, test_nodes};
use crate::enode::Node;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

const DNSGO: &str = "/Users/henry/source/quorum-rs-toolchain/gobin/dnsgo";
const SIGNING_KEY: &str = "dc599867fc513f8f5e2c2c9c489cde5e71362d1d9ec6e693e0de063236ed1240";

fn dnsgo() -> String {
    std::env::var("QUORUM_DNSGO").unwrap_or_else(|_| DNSGO.to_string())
}

fn tmp(name: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!("qrs-dnsdisc-{}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::SeqCst), name))
}

fn run_go(args: &[&str], stdin: Option<&str>) -> String {
    use std::io::Write;
    let mut cmd = std::process::Command::new(dnsgo());
    cmd.args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().unwrap_or_else(|e| panic!("cannot run the Go oracle {}: {e}", dnsgo()));
    if let Some(s) = stdin {
        child.stdin.take().unwrap().write_all(s.as_bytes()).unwrap();
    } else {
        drop(child.stdin.take());
    }
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "dnsgo {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn go_make_tree(seq: u64, domain: &str, links: &[String], nodes: &[Node]) -> Value {
    let f = tmp("nodes");
    std::fs::write(&f, nodes.iter().map(|n| n.to_string() + "\n").collect::<String>()).unwrap();
    let links = if links.is_empty() { "-".to_string() } else { links.join(",") };
    let out = run_go(&["maketree", &seq.to_string(), SIGNING_KEY, domain, &links, f.to_str().unwrap()], None);
    let _ = std::fs::remove_file(&f);
    serde_json::from_str(&out).unwrap()
}

/// Syncs `txt` with the Go client. Ok((sorted node strings, sorted links, seq)) or Err(text).
fn go_sync(url: &str, txt: &HashMap<String, String>) -> Result<(Vec<String>, Vec<String>, u64), String> {
    let f = tmp("txt.json");
    std::fs::write(&f, serde_json::to_string(txt).unwrap()).unwrap();
    let out = run_go(&["sync", url, f.to_str().unwrap()], None);
    let _ = std::fs::remove_file(&f);
    let v: Value = serde_json::from_str(&out).unwrap();
    if let Some(e) = v.get("err") {
        return Err(e.as_str().unwrap().to_string());
    }
    let strs = |k: &str| v[k].as_array().map(|a| a.as_slice()).unwrap_or(&[]).iter().map(|s| s.as_str().unwrap().to_string()).collect::<Vec<_>>();
    Ok((strs("nodes"), strs("links"), v["seq"].as_u64().unwrap()))
}

fn rust_sync(url: &str, txt: &HashMap<String, String>) -> Result<(Vec<String>, Vec<String>, u64), String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let c = Client::new(Config { resolver: Some(Arc::new(MapResolver::from_map(txt.clone()))), rate_limit: 5000.0, ..Default::default() });
    let t = rt.block_on(c.sync_tree(url)).map_err(|e: Error| e.to_string())?;
    let mut ns: Vec<String> = t.nodes().iter().map(|n| n.to_string()).collect();
    ns.sort();
    let mut links = t.links();
    links.sort();
    Ok((ns, links, t.seq()))
}

fn signing_key() -> quorum_crypto::PrivateKey {
    quorum_crypto::hex_to_ecdsa(SIGNING_KEY).unwrap()
}

fn rust_tree(seq: u64, domain: &str, links: &[String], nodes: &[Node]) -> (Tree, String) {
    let mut t = make_tree(seq, nodes, links).unwrap();
    let url = t.sign(&signing_key(), domain).unwrap();
    (t, url)
}

fn link_urls() -> Vec<String> {
    // Two valid links (public keys of the Go test vectors).
    vec![
        "enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@morenodes.example.org".to_string(),
        "enrtree://AKPYQIUQIL7PSIACI32J7FGZW56E5FKHEFCCOFHILBIMW3M6LWXS2@nodes.example.org".to_string(),
    ]
}

#[test]
fn base32_decode_matches_go() {
    if crate::test_util::skip_without_go_oracle("base32_decode_matches_go") {
        return;
    }
    // Corpus: every length 0..=40 over valid symbols, plus invalid characters, lower case,
    // padding, newlines and non-zero trailing bits.
    let mut corpus: Vec<String> = vec![];
    let alpha = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    for len in 0..=40usize {
        let s: String = (0..len).map(|i| alpha.as_bytes()[(i * 7 + len) % 32] as char).collect();
        corpus.push(s);
        corpus.push("7".repeat(len));
        corpus.push("A".repeat(len));
    }
    for s in ["abcdefgh", "AAAAAAA=", "AAAAAAAA======", "AA\nAA", "AAAA\r\nAAAA", "AAAAAAA1", "A", "AAA", "AAAAAA", "AB", "7777777", "ÄÄ", "AAAA AAAA", "\n", "\r"] {
        corpus.push(s.to_string());
    }
    // Lines with embedded newlines cannot be passed line-based to the oracle: keep them out
    // and cover them in the Rust-only assertions below.
    let line_corpus: Vec<&String> = corpus.iter().filter(|s| !s.contains(['\n', '\r'])).collect();
    let input: String = line_corpus.iter().map(|s| format!("{s}\n")).collect();
    let go = run_go(&["b32"], Some(&input));
    let go_lines: Vec<&str> = go.lines().collect();
    assert_eq!(go_lines.len(), line_corpus.len());
    for (s, g) in line_corpus.iter().zip(go_lines) {
        let rust = match base32::decode(s) {
            Ok(b) => format!("ok {}", hex::encode(b)),
            Err(_) => "err".to_string(),
        };
        assert_eq!(rust, g, "input {s:?}");
    }
    // Go skips \r and \n.
    assert_eq!(base32::decode("AA\nAA\r\nAAAA").unwrap(), base32::decode("AAAAAAAA").unwrap());
}

#[test]
fn base32_encode_matches_go_decode() {
    if crate::test_util::skip_without_go_oracle("base32_encode_matches_go_decode") {
        return;
    }
    // Rust-encoded bytes must decode to the same bytes in Go.
    let mut input = String::new();
    let mut want = vec![];
    for len in 0..=40usize {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 37 + len * 11) as u8).collect();
        input.push_str(&base32::encode(&bytes));
        input.push('\n');
        want.push(format!("ok {}", hex::encode(&bytes)));
    }
    let go = run_go(&["b32"], Some(&input));
    let got: Vec<&str> = go.lines().collect();
    assert_eq!(got, want.iter().map(|s| s.as_str()).collect::<Vec<_>>());
}

#[test]
fn trees_identical_to_go_and_synced_both_ways() {
    if crate::test_util::skip_without_go_oracle("trees_identical_to_go_and_synced_both_ways") {
        return;
    }
    // 13 and 14 straddle maxChildren, 200 builds a three-level tree.
    for n in [0usize, 1, 2, 13, 14, 50, 200] {
        for with_links in [false, true] {
            let keys = test_keys(n);
            let nodes = test_nodes(&keys);
            let links = if with_links { link_urls() } else { vec![] };
            let (rt, rurl) = rust_tree(7, "nodes.example.org", &links, &nodes);
            let g = go_make_tree(7, "nodes.example.org", &links, &nodes);
            assert_eq!(g["url"].as_str().unwrap(), rurl, "n={n} links={with_links}: URL");
            assert_eq!(g["sig"].as_str().unwrap(), rt.signature(), "n={n} links={with_links}: signature");
            assert_eq!(g["seq"].as_u64().unwrap(), rt.seq());
            let gtxt: HashMap<String, String> = serde_json::from_value(g["txt"].clone()).unwrap();
            let rtxt = rt.to_txt("nodes.example.org");
            assert_eq!(rtxt, gtxt, "n={n} links={with_links}: TXT records differ");

            let mut want_nodes: Vec<String> = nodes.iter().map(|x| x.to_string()).collect();
            want_nodes.sort();
            let mut want_links = links.clone();
            want_links.sort();
            // Go syncs the tree Rust made, Rust syncs the tree Go made.
            let a = go_sync(&rurl, &rtxt).unwrap_or_else(|e| panic!("n={n}: Go failed to sync the Rust tree: {e}"));
            assert_eq!(a, (want_nodes.clone(), want_links.clone(), 7), "n={n}: Go sync of Rust tree");
            let b = rust_sync(g["url"].as_str().unwrap(), &gtxt).unwrap_or_else(|e| panic!("n={n}: Rust failed to sync the Go tree: {e}"));
            assert_eq!(b, (want_nodes, want_links, 7), "n={n}: Rust sync of Go tree");
        }
    }
}

#[test]
fn set_signature_matches_go_sign() {
    if crate::test_util::skip_without_go_oracle("set_signature_matches_go_sign") {
        return;
    }
    let keys = test_keys(5);
    let nodes = test_nodes(&keys);
    let g = go_make_tree(3, "d.example.org", &[], &nodes);
    let (mut t, _) = rust_tree(1, "d.example.org", &[], &nodes);
    // Same content but different seq: the Go signature must not verify.
    assert!(t.set_signature(&signing_key().public_key(), g["sig"].as_str().unwrap()).is_err());
    let mut t3 = make_tree(3, &nodes, &[]).unwrap();
    t3.set_signature(&signing_key().public_key(), g["sig"].as_str().unwrap()).expect("the Go signature verifies on the equal Rust tree");
    assert_eq!(t3.signature(), g["sig"].as_str().unwrap());
    // Bad base64 / wrong length.
    assert_eq!(t3.set_signature(&signing_key().public_key(), "!!!"), Err(Error::InvalidSig));
    assert_eq!(t3.set_signature(&signing_key().public_key(), "AAAA"), Err(Error::InvalidSig));
}

/// Both implementations must report the same error text for every corrupted tree.
#[test]
fn sync_error_texts_match_go() {
    if crate::test_util::skip_without_go_oracle("sync_error_texts_match_go") {
        return;
    }
    let keys = test_keys(20);
    let nodes = test_nodes(&keys);
    let domain = "n";
    let (t, url) = rust_tree(1, domain, &link_urls(), &nodes);
    let good = t.to_txt(domain);
    let root = good[domain].clone();

    let mut cases: Vec<(String, HashMap<String, String>)> = vec![];
    let with_root = |r: &str| {
        let mut m = good.clone();
        m.insert(domain.to_string(), r.to_string());
        m
    };
    // Root record variants (syntax errors precede signature verification).
    cases.push(("good".into(), good.clone()));
    cases.push(("tab separated".into(), with_root(&root.replace(" l=", "\tl="))));
    cases.push(("double space".into(), with_root(&root.replace(" l=", "  l="))));
    cases.push(("no space before e".into(), with_root(&root.replacen(" e=", "e=", 1))));
    cases.push(("leading space".into(), with_root(&format!(" {root}"))));
    cases.push(("trailing garbage".into(), with_root(&format!("{root} extra"))));
    cases.push(("trailing newline".into(), with_root(&format!("{root}\n"))));
    cases.push(("newline between fields".into(), with_root(&root.replace(" l=", "\nl="))));
    cases.push(("seq leading zeros".into(), with_root(&root.replace("seq=1", "seq=0001"))));
    cases.push(("seq plus sign".into(), with_root(&root.replace("seq=1", "seq=+1"))));
    cases.push(("seq negative".into(), with_root(&root.replace("seq=1", "seq=-1"))));
    cases.push(("seq overflow".into(), with_root(&root.replace("seq=1", "seq=18446744073709551616"))));
    cases.push(("seq max".into(), with_root(&root.replace("seq=1", "seq=18446744073709551615"))));
    cases.push(("seq empty".into(), with_root(&root.replace("seq=1", "seq="))));
    cases.push(("seq hex".into(), with_root(&root.replace("seq=1", "seq=0x1"))));
    cases.push(("seq changed (bad signature)".into(), with_root(&root.replace("seq=1", "seq=2"))));
    cases.push(("missing l".into(), with_root(&root.replacen(" l=", " x=", 1))));
    cases.push(("short sig".into(), with_root(&root[..root.len() - 4]))); // truncated signature
    cases.push(("no root prefix".into(), with_root(&root.replace("enrtree-root:v1", "enrtree-root:v2"))));
    cases.push(("wrong prefix case".into(), with_root(&root.replace("enrtree-root", "ENRTREE-ROOT"))));
    cases.push(("invalid child hash".into(), with_root(&root.replacen("e=", "e=!", 1))));
    cases.push(("non-ascii".into(), with_root(&root.replace(" l=", " l=é"))));
    // Missing / corrupted entries.
    let some_hash = good.keys().find(|k| k.ends_with(".n")).unwrap().clone();
    let mut m = good.clone();
    m.remove(&some_hash);
    cases.push(("missing entry".into(), m));
    let mut m = good.clone();
    m.insert(some_hash.clone(), "enrtree-branch:".into());
    cases.push(("hash mismatch".into(), m));
    let mut m = good.clone();
    m.insert(some_hash.clone(), "garbage".into());
    cases.push(("unknown entry".into(), m));
    // Every entry replaced by another type, one at a time, keeping the hash of the original.
    for k in good.keys().filter(|k| k.ends_with(".n")).take(6) {
        let mut m = good.clone();
        m.insert(k.clone(), "enr:-----".into());
        cases.push((format!("bad enr at {k}"), m));
    }
    // A signed root whose link tree points at the ENR tree and vice versa.
    let mut swapped = t.clone();
    let r = swapped.root.as_mut().unwrap();
    std::mem::swap(&mut r.eroot, &mut r.lroot);
    let surl = swapped.sign(&signing_key(), domain).unwrap();
    assert_eq!(surl, url);
    cases.push(("eroot/lroot swapped".into(), swapped.to_txt(domain)));

    for (name, txt) in &cases {
        let g = go_sync(&url, txt);
        let r = rust_sync(&url, txt);
        match (&g, &r) {
            (Ok(a), Ok(b)) => assert_eq!(a, b, "case {name}"),
            (Err(a), Err(b)) => assert_eq!(a, b, "case {name}: error texts differ"),
            _ => panic!("case {name}: Go {g:?} vs Rust {r:?}"),
        }
    }
    // The corpus is not vacuous: most cases fail and the good ones succeed.
    let failing = cases.iter().filter(|(_, t)| go_sync(&url, t).is_err()).count();
    assert!(failing >= 25, "only {failing} of {} cases fail in Go", cases.len());
    assert!(go_sync(&url, &good).is_ok());
}

#[test]
fn parse_url_matches_go() {
    if crate::test_util::skip_without_go_oracle("parse_url_matches_go") {
        return;
    }
    let urls = [
        "enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@morenodes.example.org",
        "enrtree://nodes.example.org",
        "enrtree://AP62DT7WOTEQZGQZOU474PP3KMEGVTTE7A7NPRXKX3DUD57@nodes.example.org",
        "enrtree://AP62DT7WONEQZGQZOU474PP3KMEGVTTE7A7NPRXKX3DUD57TQHGIA@nodes.example.org",
        "http://x@y",
        "",
        "enrtree://@",
        "enrtree://AM5FCQLWIZX2QFPNJAP7VUERCCRNGRHWZG3YYHIUV7BVDQ5FDPRT2@",
    ];
    for u in urls {
        let g: Value = serde_json::from_str(&run_go(&["link", u], None)).unwrap();
        match super::parse_url(u) {
            Ok((d, k)) => {
                assert_eq!(g["domain"].as_str().unwrap(), d, "{u}");
                assert_eq!(g["pubkey"].as_str().unwrap(), hex::encode(quorum_crypto::compress_pubkey(&k)), "{u}");
            }
            Err(e) => assert_eq!(g["err"].as_str().unwrap(), e.to_string(), "{u}"),
        }
    }
    let _ = sort_by_id; // keep the import used when the Go list is empty
}

/// A Go DNS server (`oracle/dnsserve`) killed by PID on drop.
struct GoDns {
    child: std::process::Child,
    addr: std::net::SocketAddr,
    file: PathBuf,
}

impl GoDns {
    fn start(txt: &HashMap<String, String>) -> GoDns {
        use std::io::BufRead;
        let f = tmp("dnsserve.json");
        std::fs::write(&f, serde_json::to_string(txt).unwrap()).unwrap();
        let bin = std::env::var("QUORUM_DNSSERVE").unwrap_or_else(|_| "/Users/henry/source/quorum-rs-toolchain/gobin/dnsserve".to_string());
        let mut child = std::process::Command::new(bin).arg(&f).stdout(std::process::Stdio::piped()).spawn().expect("cannot start dnsserve");
        let mut line = String::new();
        std::io::BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        let addr = line.trim().strip_prefix("listening ").unwrap_or_else(|| panic!("bad dnsserve line {line:?}")).parse().unwrap();
        GoDns { child, addr, file: f }
    }
}

impl Drop for GoDns {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.file);
    }
}

/// The real DNS resolver against a Go DNS server: UDP answers, multi-string TXT records,
/// UDP truncation with TCP retry, NXDOMAIN, and a full tree sync over DNS.
#[test]
fn system_resolver_against_go_dns_server() {
    if crate::test_util::skip_without_go_oracle("system_resolver_against_go_dns_server") {
        return;
    }
    use super::client::Resolver;
    let keys = test_keys(40);
    let nodes = test_nodes(&keys);
    let (t, url) = rust_tree(3, "nodes.example.org", &link_urls(), &nodes);
    let mut txt = t.to_txt("nodes.example.org");
    let long: String = (0..700).map(|i| (b'a' + (i % 26) as u8) as char).collect();
    txt.insert("long.example.org".into(), long.clone());
    txt.insert("short.example.org".into(), "hello".into());
    let srv = GoDns::start(&txt);
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let r = super::SystemResolver::with_servers(vec![srv.addr]);

    assert_eq!(rt.block_on(r.lookup_txt("short.example.org")).unwrap(), vec!["hello".to_string()]);
    // 700 bytes: three TXT character-strings, and too big for a 512 byte UDP answer, so the
    // resolver must retry over TCP and join the strings.
    assert_eq!(rt.block_on(r.lookup_txt("long.example.org")).unwrap(), vec![long]);
    let err = rt.block_on(r.lookup_txt("nope.example.org")).unwrap_err();
    assert!(err.contains("no such host"), "{err}");

    // Full sync of the tree over real DNS, then compare with what Go syncs from the same map.
    let c = Client::new(Config { resolver: Some(Arc::new(super::SystemResolver::with_servers(vec![srv.addr]))), rate_limit: 5000.0, ..Default::default() });
    let st = rt.block_on(c.sync_tree(&url)).expect("sync over DNS");
    let mut got: Vec<String> = st.nodes().iter().map(|n| n.to_string()).collect();
    got.sort();
    let mut want: Vec<String> = nodes.iter().map(|n| n.to_string()).collect();
    want.sort();
    assert_eq!(got, want);
    assert_eq!(st.seq(), 3);
}
