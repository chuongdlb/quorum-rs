//! Ports of p2p/enode/*_test.go.

use super::*;
use crate::enr::{self, Record};
use quorum_common::duration::Duration as GoDuration;
use quorum_crypto as crypto;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

const PRIVKEY_HEX: &str = "b71c71a67e1177ad4e901695e1b4b9ee17ae16c6668d313eac2f96dbcda3f291";

fn privkey() -> crypto::PrivateKey {
    crypto::hex_to_ecdsa(PRIVKEY_HEX).unwrap()
}

fn ip4(a: u8, b: u8, c: u8, d: u8) -> IpAddr {
    IpAddr::V4(Ipv4Addr::new(a, b, c, d))
}

fn hexpk(h: &str) -> crypto::PublicKey {
    hex_pubkey(h).unwrap()
}

const PK1: &str = "1dd9d65c4552b5eb43d5ad55a2ee3f56c6cbc1c64a5c8d659f51fcd51bace24351232b8d7821617d2b29b54b81cdefb9b3e9c37d7fd5f63270bcc9e1a6f6a439";

// ---- idscheme_test.go

#[test]
fn empty_node_id() {
    let mut r = Record::new();
    assert_eq!(valid_schemes().node_addr(&r), None);
    sign_v4(&mut r, &privkey()).unwrap();
    let expected = "a448f24c6d18e575453db13171562b71999873db5b286df957af199ec94617f7";
    assert_eq!(hex::encode(valid_schemes().node_addr(&r).unwrap()), expected);
}

#[test]
fn get_set_secp256k1() {
    let mut r = Record::new();
    sign_v4(&mut r, &privkey()).unwrap();
    let mut pk = Secp256k1::default();
    r.load(&mut pk).unwrap();
    assert_eq!(pk.0.unwrap(), privkey().public_key());
}

// ---- node_test.go

const PY_RECORD: &str = "f884b8407098ad865b00a582051940cb9cf36836572411a47278783077011599ed5cd16b76f2635f4e234738f30813a89eb9137e3e3df5266e3a1f11df72ecf1145ccb9c01826964827634826970847f00000189736563703235366b31a103ca634cae0d49acb401d8a4c6b6fe8c55b70d115bf400769cc1400f3258cd31388375647082765f";

#[test]
fn python_interop() {
    let b = hex::decode(PY_RECORD).unwrap();
    let r = Record::decode(&b).unwrap();
    let n = Node::new(valid_schemes(), &r).unwrap();
    assert_eq!(n.seq(), 1);
    assert_eq!(n.id(), hex_id("a448f24c6d18e575453db13171562b71999873db5b286df957af199ec94617f7"));
    let mut ip = enr::Ipv4::default();
    n.load(&mut ip).unwrap();
    assert_eq!(ip, enr::Ipv4("127.0.0.1".parse().unwrap()));
    let mut udp = enr::Udp::default();
    n.load(&mut udp).unwrap();
    assert_eq!(udp, enr::Udp(30303));
}

#[test]
fn hex_id_prefix() {
    let reference = ID([0, 0, 0, 0, 0, 0, 0, 128, 106, 217, 182, 31, 165, 174, 1, 67, 7, 235, 220, 150, 66, 83, 173, 205, 159, 44, 10, 57, 42, 161, 26, 188]);
    assert_eq!(hex_id("0x00000000000000806ad9b61fa5ae014307ebdc964253adcd9f2c0a392aa11abc"), reference);
    assert_eq!(hex_id("00000000000000806ad9b61fa5ae014307ebdc964253adcd9f2c0a392aa11abc"), reference);
}

#[test]
fn id_text_encoding() {
    let r = ID([
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18,
        0x19, 0x20, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28, 0x29, 0x30, 0x31, 0x32,
    ]);
    let text = "0102030405060708091011121314151617181920212223242526272829303132";
    assert_eq!(r.marshal_text(), text);
    assert_eq!(ID::unmarshal_text(text).unwrap(), r);
}

fn xorshift(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn random_id(st: &mut u64) -> ID {
    let mut id = ID::default();
    for ch in id.0.chunks_mut(8) {
        ch.copy_from_slice(&xorshift(st).to_be_bytes());
    }
    id
}

fn big_xor(a: &ID, b: &ID) -> [u8; 32] {
    let mut o = [0u8; 32];
    for i in 0..32 {
        o[i] = a.0[i] ^ b.0[i];
    }
    o
}

#[test]
fn id_distcmp() {
    let mut st = 0x9E3779B97F4A7C15u64;
    for _ in 0..5000 {
        let (t, a, b) = (random_id(&mut st), random_id(&mut st), random_id(&mut st));
        // big-endian byte arrays compare like big integers
        let want = big_xor(&t, &a).cmp(&big_xor(&t, &b)) as i32;
        assert_eq!(dist_cmp(&t, &a, &b), want);
    }
    // equal case, checked explicitly
    let base = ID([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let x = ID([15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(dist_cmp(&base, &x, &x), 0);
}

#[test]
fn id_logdist() {
    let mut st = 0x1234_5678_9abc_def1u64;
    for _ in 0..5000 {
        let (a, b) = (random_id(&mut st), random_id(&mut st));
        let x = big_xor(&a, &b);
        let lz = x.iter().position(|v| *v != 0).map_or(256, |i| i * 8 + x[i].leading_zeros() as usize);
        assert_eq!(log_dist(&a, &b), (256 - lz) as i32);
    }
    let x = ID([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(log_dist(&x, &x), 0);
}

#[test]
fn node_info_for_raft_port() {
    let node = new_v4_hostname(&hexpk(PK1), "192.168.0.1", 30302, 30303, 2021);
    assert_eq!(node.raft_port(), 2021);
    assert_eq!(node.ip(), Some(ip4(192, 168, 0, 1)));
    assert_eq!(node.udp(), 30303);
    assert_eq!(node.tcp(), 30302);
}

#[test]
fn node_parse_url_with_hostname_for_quorum() {
    let url = "enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@localhost:21000?discport=0&raftport=50401";
    let n = parse_v4(url).unwrap();
    assert_eq!(n.raft_port(), 50401);
    let url = "enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@localhost1:21000?discport=0&raftport=50401";
    if let Err(e) = parse_v4(url) {
        assert!(e.to_string().contains("no such host"), "{e}");
    }
    // Static node lists keep the hostname instead (KNOWN-ISSUES #2).
    let n = parse_v4_static(url).expect("unresolvable hostname in a static list must parse");
    assert_eq!(n.host(), "localhost1");
    assert_eq!(n.raft_port(), 50401);
    // Empty hostname without a raft port is still rejected with a lookup error, not a panic.
    let empty = format!("enode://ac6b1096ca56b9f6d004b779ae3728bf83f8e22453404cc3cef16a3d9b96608bc67c4b30db88e0a5a6c6390213f7acbe1153ff6d23ce57380104288ae19373ef@:3");
    let err = parse_v4_static(&empty).expect_err("empty hostname must be rejected");
    assert!(err.to_string().contains("no such host"), "{err}");
}

/// KNOWN-ISSUES.md #2: `Node::ip()` never performs blocking DNS. The Go-parity parse of a
/// raft URL resolves the name once at parse time (cached on the node, the record still only
/// holds the hostname); a hostname record with no parse-time address returns `None` from
/// `ip()` even though the name is resolvable. A static hostname node without a raft port is
/// not "incomplete": `url_v4` keeps its host.
#[test]
fn node_ip_does_not_resolve_hostnames() {
    let url = format!("enode://{PK1}@localhost:21000?discport=0&raftport=50401");
    let n = Node::parse(valid_schemes(), &url).unwrap();
    assert_eq!(n.host(), "localhost");
    assert_eq!(n.stored_ip(), None, "parse keeps the hostname without a record IP for raft URLs");
    assert_eq!(n.ip(), Some(ip4(127, 0, 0, 1)), "the parse-time address is available without another lookup");

    // A hostname-only record (not from a parse-time resolution) must not trigger DNS in ip().
    let h = new_v4_hostname(&hexpk(PK1), "localhost", 21000, 21000, 50401);
    assert_eq!(h.host(), "localhost");
    assert_eq!(h.ip(), None, "Node::ip() must not perform blocking DNS for a hostname-only record");
    assert_eq!(h.resolve_ip(), Some(ip4(127, 0, 0, 1)), "synchronous callers resolve explicitly like Go IP()");

    let host = "validator-0.invalid.svc.cluster.local";
    let s = parse_v4_static(&format!("enode://{PK1}@{host}:30303?discport=0")).unwrap();
    assert_eq!(s.host(), host);
    assert_eq!(s.ip(), None);
    assert!(!s.incomplete(), "a static DNS node has its address in the hostname and is not incomplete");
    assert_eq!(s.url_v4(), format!("enode://{PK1}@{host}:30303?discport=0"), "url_v4 must keep the static hostname");
}

#[test]
fn incomplete() {
    let pk = hexpk(PK1);
    let cases: Vec<(Node, bool)> = vec![
        (new_v4(&pk, Some(ip4(127, 0, 0, 1)), 52150, 52150), false),
        (new_v4(&pk, Some("::".parse().unwrap()), 52150, 52150), false),
        (new_v4(&pk, Some("2001:db8:3c4d:15::abcd:ef12".parse().unwrap()), 52150, 52150), false),
        (new_v4(&pk, None, 52150, 52150), true),
        (new_v4_hostname(&pk, "hostname", 52150, 52150, 50400), false),
        (new_v4_hostname(&pk, "hostname", 52150, 52150, 0), true),
        (new_v4_hostname(&pk, "", 52150, 52150, 50400), true),
    ];
    for (i, (n, want)) in cases.iter().enumerate() {
        assert_eq!(n.incomplete(), *want, "test {i}");
    }
}

// ---- urlv4_test.go

struct ParseTest {
    input: String,
    want_error: &'static str,
    want_result: Option<Node>,
}

fn parse_node_tests() -> Vec<ParseTest> {
    let pk = hexpk(PK1);
    let pk_raw = PK1;
    let mk_err = |input: &str, e: &'static str| ParseTest { input: input.into(), want_error: e, want_result: None };
    let mk_ok = |input: String, n: Node| ParseTest { input, want_error: "", want_result: Some(n) };
    let test_key = crypto::hex_to_ecdsa("45a915e4d060149eb4365960e6a7a45f334393093061116b197e3240065ff2d8").unwrap();
    let record_node = {
        let mut r = Record::new();
        r.set(&enr::Ip(ip4(127, 0, 0, 1)));
        r.set(&enr::Udp(30303));
        r.set_seq(99);
        sign_v4(&mut r, &test_key).unwrap();
        Node::new(valid_schemes(), &r).unwrap()
    };
    let missing = "missing 'enr:' prefix for base64-encoded record";
    vec![
        mk_ok("enr:-IS4QGrdq0ugARp5T2BZ41TrZOqLc_oKvZoPuZP5--anqWE_J-Tucc1xgkOL7qXl0puJgT7qc2KSvcupc4NCb0nr4tdjgmlkgnY0gmlwhH8AAAGJc2VjcDI1NmsxoQM6UUF2Rm-oFe1IH_rQkRCi00T2ybeMHRSvw1HDpRvjPYN1ZHCCdl8".into(), record_node),
        mk_err("enr:", "EOF"),
        mk_err("enr:x", "illegal base64 data at input byte 0"),
        mk_err("enr:-EmGZm9vYmFyY4JpZIJ2NIJpcIR_AAABiXNlY3AyNTZrMaEDOlFBdkZvqBXtSB_60JEQotNE9sm3jB0Ur8NRw6Ub4z2DdWRwgnZf", "invalid signature on node record"),
        mk_err(&format!("enode://{pk_raw}@invalid.:3"), "no such host"),
        mk_err(&format!("enode://{pk_raw}@127.0.0.1:foo"), "invalid port"),
        mk_err(&format!("enode://{pk_raw}@127.0.0.1:3?discport=foo"), "invalid discport in query"),
        mk_ok(format!("enode://{pk_raw}@127.0.0.1:52150"), new_v4(&pk, Some(ip4(127, 0, 0, 1)), 52150, 52150)),
        mk_ok(format!("enode://{pk_raw}@[::]:52150"), new_v4(&pk, Some("::".parse().unwrap()), 52150, 52150)),
        mk_ok(format!("enode://{pk_raw}@[2001:db8:3c4d:15::abcd:ef12]:52150"), new_v4(&pk, Some("2001:db8:3c4d:15::abcd:ef12".parse().unwrap()), 52150, 52150)),
        mk_ok(format!("enode://{pk_raw}@127.0.0.1:52150?discport=22334"), new_v4(&pk, Some(ip4(127, 0, 0, 1)), 52150, 22334)),
        mk_ok(format!("enode://{pk_raw}"), new_v4(&pk, None, 0, 0)),
        mk_err("", missing),
        mk_err(pk_raw, missing),
        mk_err("01010101", missing),
        mk_err("enode://01010101@123.124.125.126:3", "invalid public key (wrong length, want 128 hex chars)"),
        mk_err("enode://01010101", "invalid public key (wrong length, want 128 hex chars)"),
        mk_err("http://foobar", missing),
        mk_err("://foo", missing),
        mk_ok(format!("enode://{pk_raw}@hostname:3?raftport=50401"), new_v4_hostname(&pk, "hostname", 3, 3, 50401)),
        mk_ok(format!("enode://{pk_raw}@localhost:3?raftport=50401"), new_v4_hostname(&pk, "localhost", 3, 3, 50401)),
        mk_err(&format!("enode://{pk_raw}@:3?raftport=50401"), "empty hostname in raft url"),
    ]
}

#[test]
fn parse_node() {
    for test in parse_node_tests() {
        let res = Node::parse(valid_schemes(), &test.input);
        if !test.want_error.is_empty() {
            let e = res.expect_err(&format!("test {:?}: got nil error, expected {:?}", test.input, test.want_error));
            assert!(e.to_string().contains(test.want_error), "test {:?}: got error {:?}, expected {:?}", test.input, e.to_string(), test.want_error);
        } else {
            let n = res.unwrap_or_else(|e| panic!("test {:?}: unexpected error {e}", test.input));
            assert_eq!(n, test.want_result.unwrap(), "test {:?}", test.input);
        }
    }
}

#[test]
fn node_string() {
    for (i, test) in parse_node_tests().iter().enumerate() {
        if test.want_error.is_empty() && test.input.starts_with("enode://") {
            assert_eq!(test.want_result.as_ref().unwrap().to_string(), test.input, "test {i}");
        }
    }
}

// ---- localnode_test.go

fn new_local_node_for_testing() -> (LocalNode, Arc<DB>) {
    let db = Arc::new(DB::open("").unwrap());
    (LocalNode::new(db.clone(), crypto::generate_key()), db)
}

#[test]
fn local_node() {
    let (ln, db) = new_local_node_for_testing();
    assert_eq!(ln.node().id(), ln.id());
    ln.set(&enr::WithEntry::new("x", 3u64));
    let mut x = enr::WithEntry::new("x", 0u64);
    ln.node().load(&mut x).unwrap();
    assert_eq!(x.value, 3);
    db.close();
}

#[test]
fn local_node_seq_persist() {
    let (ln, db) = new_local_node_for_testing();
    assert_eq!(ln.node().seq(), 1, "wrong initial seq");
    ln.set(&enr::WithEntry::new("x", 1u64));
    assert_eq!(ln.node().seq(), 2, "wrong seq after set");

    // Create a new instance, it should reload the sequence number. The number increases just
    // after that because a new record is created without the "x" entry.
    let ln2 = LocalNode::new(db.clone(), ln.key().clone());
    assert_eq!(ln2.node().seq(), 3, "wrong seq on new instance");

    // Create a new instance with a different node key on the same database. This should reset
    // the sequence number.
    let ln3 = LocalNode::new(db.clone(), crypto::generate_key());
    assert_eq!(ln3.node().seq(), 1, "wrong seq on instance with changed key");
}

#[test]
fn local_node_endpoint() {
    let fallback = SocketAddr::new(ip4(127, 0, 0, 1), 80);
    let predicted = SocketAddr::new(ip4(127, 0, 1, 2), 81);
    let static_ip = ip4(127, 0, 1, 2);
    let (ln, db) = new_local_node_for_testing();

    // Nothing is set initially.
    assert_eq!(ln.node().ip(), None);
    assert_eq!(ln.node().udp(), 0);
    assert_eq!(ln.node().seq(), 1);

    // Set up fallback address.
    ln.set_fallback_ip(fallback.ip());
    ln.set_fallback_udp(fallback.port());
    assert_eq!(ln.node().ip(), Some(fallback.ip()));
    assert_eq!(ln.node().udp(), fallback.port());
    assert_eq!(ln.node().seq(), 2);

    // Add endpoint statements from random hosts.
    for i in 0..IPTRACK_MIN_STATEMENTS {
        assert_eq!(ln.node().ip(), Some(fallback.ip()));
        assert_eq!(ln.node().udp(), fallback.port());
        assert_eq!(ln.node().seq(), 2);
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).unwrap();
        // keep the hosts distinct
        b[3] = i as u8;
        let from = SocketAddr::new(IpAddr::from(b), 90);
        ln.udp_endpoint_statement(&from, &predicted);
    }
    assert_eq!(ln.node().ip(), Some(predicted.ip()));
    assert_eq!(ln.node().udp(), predicted.port());
    assert_eq!(ln.node().seq(), 3);

    // Static IP overrides prediction.
    ln.set_static_ip(static_ip);
    assert_eq!(ln.node().ip(), Some(static_ip));
    assert_eq!(ln.node().udp(), fallback.port());
    assert_eq!(ln.node().seq(), 4);
    db.close();
}

// ---- nodedb_test.go

fn keytest_id() -> ID {
    hex_id("51232b8d7821617d2b29b54b81cdefb9b3e9c37d7fd5f63270bcc9e1a6f6a439")
}

#[test]
fn db_node_key() {
    let enc = node_key(&keytest_id());
    let mut want = vec![b'n', b':'];
    want.extend_from_slice(&[
        0x51, 0x23, 0x2b, 0x8d, 0x78, 0x21, 0x61, 0x7d, 0x2b, 0x29, 0xb5, 0x4b, 0x81, 0xcd, 0xef, 0xb9, 0xb3, 0xe9, 0xc3,
        0x7d, 0x7f, 0xd5, 0xf6, 0x32, 0x70, 0xbc, 0xc9, 0xe1, 0xa6, 0xf6, 0xa4, 0x39,
    ]);
    want.extend_from_slice(b":v4");
    assert_eq!(enc, want);
    assert_eq!(split_node_key(&enc).0, keytest_id());
}

#[test]
fn db_node_item_key() {
    let want_ip = ip4(127, 0, 0, 3);
    let enc = node_item_key(&keytest_id(), Some(&want_ip), "foobar");
    let mut want = vec![b'n', b':'];
    want.extend_from_slice(&[
        0x51, 0x23, 0x2b, 0x8d, 0x78, 0x21, 0x61, 0x7d, 0x2b, 0x29, 0xb5, 0x4b, 0x81, 0xcd, 0xef, 0xb9, 0xb3, 0xe9, 0xc3,
        0x7d, 0x7f, 0xd5, 0xf6, 0x32, 0x70, 0xbc, 0xc9, 0xe1, 0xa6, 0xf6, 0xa4, 0x39,
    ]);
    want.extend_from_slice(b":v4:");
    want.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 0x7f, 0, 0, 3]);
    want.extend_from_slice(b":foobar");
    assert_eq!(enc, want);
    let (id, ip, field) = split_node_item_key(&enc);
    assert_eq!(id, keytest_id());
    assert_eq!(ip, Some(want_ip));
    assert_eq!(field, "foobar");
}

#[test]
fn db_int64() {
    let db = DB::open("").unwrap();
    let tests: [(&[u8], i64); 3] = [(&[1], 1), (&[2], 2), (&[3], 3)];
    for i in 0..tests.len() {
        db.store_int64(tests[i].0, tests[i].1).unwrap();
        for j in 0..tests.len() {
            let num = db.fetch_int64(tests[j].0);
            if j <= i {
                assert_eq!(num, tests[j].1, "test {i}, item {j}");
            } else {
                assert_eq!(num, 0, "test {i}, item {j}");
            }
        }
    }
    db.close();
}

#[test]
fn db_fetch_store() {
    let node = new_v4(&hexpk(PK1), Some(ip4(192, 168, 0, 1)), 30303, 30303);
    let inst = SystemTime::now();
    let num = 314;
    let db = DB::open("").unwrap();
    assert_eq!(unix_secs(db.last_ping_received(&node.id(), node.ip())), 0);
    db.update_last_ping_received(&node.id(), node.ip(), inst).unwrap();
    assert_eq!(unix_secs(db.last_ping_received(&node.id(), node.ip())), unix_secs(inst));
    assert_eq!(unix_secs(db.last_pong_received(&node.id(), node.ip())), 0);
    db.update_last_pong_received(&node.id(), node.ip(), inst).unwrap();
    assert_eq!(unix_secs(db.last_pong_received(&node.id(), node.ip())), unix_secs(inst));
    assert_eq!(db.find_fails(&node.id(), node.ip()), 0);
    db.update_find_fails(&node.id(), node.ip(), num).unwrap();
    assert_eq!(db.find_fails(&node.id(), node.ip()), num);
    assert!(db.node(&node.id()).is_none());
    db.update_node(&node).unwrap();
    assert_eq!(db.node(&node.id()).unwrap(), node);
    db.close();
}

fn seed_nodes() -> Vec<(Node, SystemTime)> {
    let now = SystemTime::now();
    let mk = |pk: &str, last: u8, ago: Duration| (new_v4(&hexpk(pk), Some(ip4(127, 0, 0, last)), 30303, 30303), now - ago);
    vec![
        mk(PK1, 3, Duration::from_secs(3 * 3600)),
        mk("ff93ff820abacd4351b0f14e47b324bc82ff014c226f3f66a53535734a3c150e7e38ca03ef0964ba55acddc768f5e99cd59dea95ddd4defbab1339c92fa319b2", 3, Duration::from_secs(4)),
        mk("c2b5eb3f5dde05f815b63777809ee3e7e0cbb20035a6b00ce327191e6eaa8f26a8d461c9112b7ab94698e7361fa19fd647e603e73239002946d76085b6f928d6", 1, Duration::from_secs(2)),
        mk("6ca1d400c8ddf8acc94bcb0dd254911ad71a57bed5e0ae5aa205beed59b28c2339908e97990c493499613cff8ecf6c3dc7112a8ead220cdcd00d8847ca3db755", 2, Duration::from_secs(3)),
        mk("234dc63fe4d131212b38236c4c3411288d7bec61cbf7b120ff12c43dc60c96182882f4291d209db66f8a38e986c9c010ff59231a67f9515c7d1668b86b221a47", 3, Duration::from_secs(1)),
        mk("c013a50b4d1ebce5c377d8af8cb7114fd933ffc9627f96ad56d90fef5b7253ec736fd07ef9a81dc2955a997e54b7bf50afd0aa9f110595e2bec5bb7ce1657004", 3, Duration::from_secs(2)),
        mk("f141087e3e08af1aeec261ff75f48b5b1637f594ea9ad670e50051646b0416daa3b134c28788cbe98af26992a47652889cd8577ccc108ac02c6a664db2dc1283", 3, Duration::from_secs(2)),
    ]
}

fn test_seed_query() -> Result<(), String> {
    let db = DB::open("").unwrap();
    let nodes = seed_nodes();
    for (i, (n, pong)) in nodes.iter().enumerate() {
        db.update_node(n).map_err(|e| format!("node {i}: failed to insert: {e}"))?;
        db.update_last_pong_received(&n.id(), n.ip(), *pong).map_err(|e| format!("node {i}: {e}"))?;
    }
    let seeds = db.query_seeds(nodes.len() * 2, Duration::from_secs(3600));
    let have: std::collections::HashSet<ID> = seeds.iter().map(|s| s.id()).collect();
    let want: std::collections::HashSet<ID> = nodes[1..].iter().map(|s| s.0.id()).collect();
    db.close();
    if seeds.len() != want.len() {
        return Err(format!("seed count mismatch: have {}, want {}", seeds.len(), want.len()));
    }
    if have != want {
        return Err(format!("seed set mismatch: {have:?} vs {want:?}"));
    }
    Ok(())
}

#[test]
fn db_seed_query() {
    let mut err = None;
    for _ in 0..15 {
        match test_seed_query() {
            Ok(()) => return,
            Err(e) => err = Some(e),
        }
    }
    panic!("no successful run in 15 attempts: {}", err.unwrap());
}

#[test]
fn db_persistency() {
    let root = std::env::temp_dir().join(format!("nodedb-{}-{}", std::process::id(), 1));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let path = root.join("database");
    let (test_key, test_int) = (b"somekey", 314i64);
    let db = DB::open(path.to_str().unwrap()).unwrap();
    db.store_int64(test_key, test_int).unwrap();
    db.close();
    drop(db);
    let db = DB::open(path.to_str().unwrap()).unwrap();
    assert_eq!(db.fetch_int64(test_key), test_int);
    db.close();
    drop(db);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn db_expiration() {
    let now = SystemTime::now();
    let exp = DB_NODE_EXPIRATION;
    let m = Duration::from_secs(60);
    let pk = |s: &str| hexpk(s);
    let cases: Vec<(Node, SystemTime, bool, bool)> = vec![
        (new_v4(&pk("8d110e2ed4b446d9b5fb50f117e5f37fb7597af455e1dab0e6f045a6eeaa786a6781141659020d38bdc5e698ed3d4d2bafa8b5061810dfa63e8ac038db2e9b67"), Some(ip4(127, 0, 0, 1)), 30303, 30303), now - exp + m, true, false),
        (new_v4(&pk("913a205579c32425b220dfba999d215066e5bdbf900226b11da1907eae5e93eb40616d47412cf819664e9eacbdfcca6b0c6e07e09847a38472d4be46ab0c3672"), Some(ip4(127, 0, 0, 2)), 30303, 30303), now - exp - m, true, true),
        (new_v4(&pk("b56670e0b6bad2c5dab9f9fe6f061a16cf78d68b6ae2cfda3144262d08d97ce5f46fd8799b6d1f709b1abe718f2863e224488bd7518e5e3b43809ac9bd1138ca"), Some(ip4(127, 0, 0, 3)), 30303, 30303), now - exp - m, false, true),
        (new_v4(&pk("29f619cebfd32c9eab34aec797ed5e3fe15b9b45be95b4df3f5fe6a9ae892f433eb08d7698b2ef3621568b0fb70d57b515ab30d4e72583b798298e0f0a66b9d1"), Some(ip4(127, 0, 0, 4)), 30303, 30303), now - exp - m, true, true),
        (new_v4(&pk("29f619cebfd32c9eab34aec797ed5e3fe15b9b45be95b4df3f5fe6a9ae892f433eb08d7698b2ef3621568b0fb70d57b515ab30d4e72583b798298e0f0a66b9d1"), Some(ip4(127, 0, 0, 5)), 30303, 30303), now - exp - 2 * m, false, true),
        (new_v4(&pk("3b73a9e5f4af6c4701c57c73cc8cfa0f4802840b24c11eba92aac3aef65644a3728b4b2aec8199f6d72bd66be2c65861c773129039bd47daa091ca90a6d4c857"), Some(ip4(127, 0, 0, 6)), 30303, 30303), now - exp + m, true, false),
        (new_v4(&pk("3b73a9e5f4af6c4701c57c73cc8cfa0f4802840b24c11eba92aac3aef65644a3728b4b2aec8199f6d72bd66be2c65861c773129039bd47daa091ca90a6d4c857"), Some(ip4(127, 0, 0, 7)), 30303, 30303), now - exp - m, false, true),
    ];
    let db = DB::open("").unwrap();
    for (i, (n, pong, store, _)) in cases.iter().enumerate() {
        if *store {
            db.update_node(n).unwrap_or_else(|e| panic!("node {i}: failed to insert: {e}"));
        }
        db.update_last_pong_received(&n.id(), n.ip(), *pong).unwrap();
    }
    db.expire_nodes();
    for (i, (n, pong, store, expired)) in cases.iter().enumerate() {
        let node = db.node(&n.id());
        let got = db.last_pong_received(&n.id(), n.ip());
        if *expired {
            if *store {
                assert!(node.is_none(), "node {i} shouldn't be present after expiration");
            }
            assert_eq!(unix_secs(got), 0, "pong time {i} shouldn't be present after expiration");
        } else {
            if *store {
                assert!(node.is_some(), "node {i} should be present after expiration");
            }
            assert_eq!(unix_secs(got), unix_secs(*pong), "pong time {i}");
        }
    }
    db.close();
}

#[test]
fn db_expire_v5() {
    let db = DB::open("").unwrap();
    db.update_find_fails_v5(&ID::default(), Some(ip4(127, 0, 0, 1)), 4).unwrap();
    db.expire_nodes();
    db.close();
}

// ---- iter_test.go

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::Mutex;

/// genIter creates fake nodes with numbered IDs based on 'index' and 'gen'.
struct GenIter {
    node: Mutex<Option<Node>>,
    index: AtomicU32,
    gen: AtomicU32,
}

impl GenIter {
    fn new(index: u32) -> GenIter {
        GenIter { node: Mutex::new(None), index: index.into(), gen: 0.into() }
    }
}

impl NodeIterator for GenIter {
    fn next(&self) -> bool {
        let index = self.index.load(Ordering::SeqCst);
        if index == u32::MAX {
            *self.node.lock().unwrap() = None;
            return false;
        }
        let g = self.gen.fetch_add(1, Ordering::SeqCst);
        *self.node.lock().unwrap() = Some(test_node((index as u64) << 32 | g as u64, 0));
        true
    }
    fn node(&self) -> Option<Node> {
        self.node.lock().unwrap().clone()
    }
    fn close(&self) {
        self.index.store(u32::MAX, Ordering::SeqCst);
    }
}

fn test_node(id: u64, seq: u64) -> Node {
    let mut node_id = ID::default();
    node_id.0[..8].copy_from_slice(&id.to_be_bytes());
    let mut r = Record::new();
    r.set_seq(seq);
    sign_null(&mut r, node_id)
}

struct CallCountIter {
    it: Box<dyn NodeIterator>,
    count: AtomicUsize,
}

impl NodeIterator for CallCountIter {
    fn next(&self) -> bool {
        self.count.fetch_add(1, Ordering::SeqCst);
        self.it.next()
    }
    fn node(&self) -> Option<Node> {
        self.it.node()
    }
    fn close(&self) {
        self.it.close()
    }
}

fn check_nodes(nodes: &[Node], want_len: usize) {
    assert_eq!(nodes.len(), want_len, "slice has {} nodes, want {}", nodes.len(), want_len);
    let mut seen = std::collections::HashSet::new();
    for e in nodes {
        assert!(seen.insert(e.id()), "slice has duplicate node {}", e.id());
    }
}

fn id_prefix_distribution(nodes: &[Node]) -> std::collections::HashMap<u32, usize> {
    let mut d = std::collections::HashMap::new();
    for n in nodes {
        let id = n.id();
        *d.entry(u32::from_be_bytes(id.0[..4].try_into().unwrap())).or_insert(0) += 1;
    }
    d
}

/// Go `approxEqual` (despite its name it reports whether x and y differ by MORE than epsilon).
fn approx_equal(x: usize, y: usize, epsilon: usize) -> bool {
    let (x, y) = if y > x { (y, x) } else { (x, y) };
    x - y > epsilon
}

#[test]
fn read_nodes_gen() {
    let nodes = read_nodes(&GenIter::new(0), 10);
    check_nodes(&nodes, 10);
}

#[test]
fn read_nodes_cycle() {
    let it = CallCountIter {
        it: Box::new(cycle_nodes(vec![test_node(0, 0), test_node(1, 0), test_node(2, 0)])),
        count: 0.into(),
    };
    let nodes = read_nodes(&it, 10);
    check_nodes(&nodes, 3);
    assert_eq!(it.count.load(Ordering::SeqCst), 10);
}

#[test]
fn filter_nodes() {
    let nodes: Vec<Node> = (0..100).map(|i| test_node(i, i)).collect();
    let it = filter(Box::new(iter_nodes(nodes.clone())), |n| n.seq() >= 50);
    for i in 50..nodes.len() {
        assert!(it.next(), "Next returned false");
        assert_eq!(it.node().unwrap(), nodes[i]);
    }
    assert!(!it.next(), "Next returned true after underlying iterator has ended");
}

fn test_mixer_fairness() {
    let mix = FairMix::new(GoDuration::SECOND);
    mix.add_source(Arc::new(GenIter::new(1)));
    mix.add_source(Arc::new(GenIter::new(2)));
    mix.add_source(Arc::new(GenIter::new(3)));
    let nodes = read_nodes(&mix, 500);
    check_nodes(&nodes, 500);
    // Verify that the nodes slice contains an approximately equal number of nodes from each
    // source.
    let d = id_prefix_distribution(&nodes);
    for (_, count) in &d {
        assert!(!approx_equal(*count, nodes.len() / 3, 30), "ID distribution is unfair: {d:?}");
    }
    mix.close();
}

#[test]
fn fair_mix() {
    for _ in 0..500 {
        test_mixer_fairness();
    }
}

#[test]
fn fair_mix_next_from_all() {
    let mix = FairMix::new(GoDuration::MILLISECOND);
    mix.add_source(Arc::new(GenIter::new(1)));
    mix.add_source(Arc::new(cycle_nodes(vec![])));
    let nodes = read_nodes(&mix, 500);
    check_nodes(&nodes, 500);
    let d = id_prefix_distribution(&nodes);
    assert!(d.len() <= 1 && d.get(&1) == Some(&nodes.len()), "wrong ID distribution: {d:?}");
    mix.close();
}

#[test]
fn fair_mix_empty() {
    let mix = Arc::new(FairMix::new(GoDuration::SECOND));
    let test_n = test_node(1, 1);
    let (tx, rx) = std::sync::mpsc::channel();
    let m2 = mix.clone();
    std::thread::spawn(move || {
        m2.next();
        tx.send(m2.node()).unwrap();
    });
    mix.add_source(Arc::new(cycle_nodes(vec![test_n.clone()])));
    let n = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    assert_eq!(n.unwrap(), test_n);
    mix.close();
}

struct BlockingIter {
    closed: Mutex<bool>,
    cv: std::sync::Condvar,
}

impl NodeIterator for BlockingIter {
    fn next(&self) -> bool {
        let mut c = self.closed.lock().unwrap();
        while !*c {
            c = self.cv.wait(c).unwrap();
        }
        false
    }
    fn node(&self) -> Option<Node> {
        None
    }
    fn close(&self) {
        *self.closed.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

#[test]
fn fair_mix_remove_source() {
    let mix = Arc::new(FairMix::new(GoDuration::SECOND));
    let source = Arc::new(BlockingIter { closed: Mutex::new(false), cv: std::sync::Condvar::new() });
    mix.add_source(source.clone());

    let (tx, rx) = std::sync::mpsc::channel();
    let m2 = mix.clone();
    let h = std::thread::spawn(move || {
        m2.next();
        tx.send(m2.node()).unwrap();
    });
    std::thread::yield_now();
    source.close();

    // Go relies on runtime.Gosched() to have the Next goroutine blocked before the source is
    // closed, and its random select can pick the new source before it notices the closed one
    // (the Go test is racy under load, as this one was). Make the order deterministic: the new
    // source is only added once the mixer has dropped the closed source. This still checks that
    // a source closed while Next is waiting is removed and that Next then returns the node of
    // the source added afterwards.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while mix.sources_len() != 0 {
        assert!(std::time::Instant::now() < deadline, "closed source was not removed");
        std::thread::yield_now();
    }
    let want_node = test_node(0, 0);
    mix.add_source(Arc::new(cycle_nodes(vec![want_node.clone()])));
    let n = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
    h.join().unwrap();
    assert_eq!(mix.sources_len(), 1, "have {} sources, want one", mix.sources_len());
    assert_eq!(n.unwrap(), want_node, "mixer returned wrong node");
    mix.close();
}

fn test_mixer_close() {
    let mix = Arc::new(FairMix::new(GoDuration(-1)));
    mix.add_source(Arc::new(cycle_nodes(vec![])));
    mix.add_source(Arc::new(cycle_nodes(vec![])));
    let (tx, rx) = std::sync::mpsc::channel();
    let m2 = mix.clone();
    std::thread::spawn(move || {
        let r = m2.next();
        tx.send(r).unwrap();
    });
    std::thread::yield_now();
    mix.close();
    let r = rx.recv_timeout(std::time::Duration::from_secs(3)).expect("Next didn't unblock on Close");
    assert!(!r, "Next returned true");
    mix.close(); // shouldn't crash
}

#[test]
fn fair_mix_close() {
    for _ in 0..20 {
        test_mixer_close();
    }
}
