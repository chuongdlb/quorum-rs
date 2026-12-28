//! The qlight wire payloads against the Go oracle `tests/oracle/qlightvec` (built from the Go tree's
//! `eth/protocols/qlight` and `qlight`): the status handshake, the token update and the private
//! block data, byte for byte, and the decoders on valid and malformed input.
//!
//! The Go side runs the real `qlight.Peer` (handshake and token update over a `p2p.MsgPipe`); its
//! output is also checked in (`tests/oracle/vectors/qlight.txt`), so the comparison with the fixed
//! file runs without Go (`fixed_*` tests). `QUORUM_REGEN_VECTORS=1` rewrites the file,
//! `QUORUM_NO_GO_ORACLE=1` is the only opt-out of the live oracle (printed).

use quorum_common::{EncryptedPayloadHash, EncryptedPayloadHashes, Hash};
use quorum_eth::protocols::eth::{self as ethp, Peer as EthPeer, TxPool};
use quorum_eth::protocols::qlight::{BlockPrivateDataPacket, Peer, QLightStatusData, QLightTokenUpdateData, QLIGHT65, QLIGHT_STATUS_MSG, QLIGHT_TOKEN_UPDATE_MSG};
use quorum_p2p::message::{msg_pipe, Msg, MsgReadWriter, MsgReader, MsgWriter};
use quorum_private::engine::ExtraMetadata;
use quorum_qlight::{BlockPrivateData, PrivateTransactionData};
use quorum_types::{PrivacyFlagType, PrivateStateIdentifier};
use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

const ORACLE_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/oracle");
const GO_ROOT: &str = "/Users/henry/source/quorum-rs-toolchain/go1.20/go";
const GO_TOOLCHAIN: &str = "/Users/henry/source/quorum-rs-toolchain";

fn gocache_dir() -> std::path::PathBuf {
    // The toolchain is read-only: never point Go's build cache into it.
    let d = std::env::var_os("QUORUM_GOCACHE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("quorum-rs-gocache"));
    let _ = std::fs::create_dir_all(&d);
    d
}

fn source_hash() -> String {
    let mut all = Vec::new();
    for f in ["qlightvec/main.go", "go.mod", "go.sum"] {
        let b = std::fs::read(Path::new(ORACLE_DIR).join(f)).unwrap_or_else(|e| panic!("oracle source {f}: {e}"));
        all.extend_from_slice(&(b.len() as u64).to_be_bytes());
        all.extend_from_slice(&b);
    }
    hex::encode(&quorum_common::keccak256(&all).0[..8])
}

fn oracle_version(bin: &Path) -> String {
    let out = Command::new(bin).arg("version").output().unwrap_or_else(|e| panic!("cannot run {}: {e}", bin.display()));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn oracle() -> Option<String> {
    // Build the shared oracle once per process and install it with an atomic rename, so no
    // thread can exec a binary that is still being written (ETXTBSY).
    static BIN: OnceLock<Option<String>> = OnceLock::new();
    BIN.get_or_init(|| {
        if std::env::var("QUORUM_NO_GO_ORACLE").as_deref() == Ok("1") {
            eprintln!("QUORUM_NO_GO_ORACLE=1: SKIPPING the live Go qlightvec comparison (only the fixed vector file was checked)");
            return None;
        }
        let want = source_hash();
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("qlightvec-{want}"));
        let bin = dir.join("qlightvec");
        if !bin.is_file() {
            std::fs::create_dir_all(&dir).unwrap();
            let tmp = dir.join(format!("qlightvec.tmp.{}", std::process::id()));
            let go = std::env::var("QUORUM_GO").unwrap_or_else(|_| format!("{GO_ROOT}/bin/go"));
            let st = Command::new(&go)
                .current_dir(ORACLE_DIR)
                .env("GOROOT", GO_ROOT)
                .env("GOPATH", format!("{GO_TOOLCHAIN}/gopath"))
                .env("GOCACHE", gocache_dir())
                .env("GOFLAGS", "-mod=mod")
                .env("GOPROXY", "off")
                .args(["build", "-ldflags", &format!("-X main.srcHash={want}"), "-o"])
                .arg(&tmp)
                .arg("./qlightvec")
                .output()
                .unwrap_or_else(|e| panic!("cannot run the Go toolchain {go}: {e} (set QUORUM_GO, or QUORUM_NO_GO_ORACLE=1 to opt out)"));
            assert!(st.status.success(), "building the qlightvec oracle failed:\n{}", String::from_utf8_lossy(&st.stderr));
            std::fs::rename(&tmp, &bin).expect("installing the qlightvec oracle binary");
        }
        assert_eq!(oracle_version(&bin), want, "built oracle reports another source version");
        Some(bin.to_string_lossy().into_owned())
    })
    .clone()
}

fn vector_file() -> PathBuf {
    Path::new(ORACLE_DIR).join("vectors").join("qlight.txt")
}

fn check_or_regen(got: &str) {
    let path = vector_file();
    if std::env::var("QUORUM_REGEN_VECTORS").as_deref() == Ok("1") {
        std::fs::write(&path, got).unwrap();
        return;
    }
    let want = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    assert_eq!(got, want, "the oracle's output differs from the checked-in {} (QUORUM_REGEN_VECTORS=1 if the oracle source changed on purpose)", path.display());
}

fn run_go(oracle: &str, args: &[&str], stdin: &str) -> String {
    let mut c = Command::new(oracle).args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().expect("run qlightvec");
    c.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "qlightvec {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8(out.stdout).unwrap()
}

fn parse(s: &str) -> BTreeMap<String, String> {
    s.lines().filter_map(|l| l.split_once(' ')).map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

fn hash(n: u64) -> Hash {
    let mut h = Hash::default();
    h.0[24..].copy_from_slice(&n.to_be_bytes());
    h
}

fn eph(n: u8) -> EncryptedPayloadHash {
    let mut h = EncryptedPayloadHash::default();
    for (i, b) in h.0.iter_mut().enumerate() {
        *b = n.wrapping_add(i as u8);
    }
    h
}

fn extra(n: u8, hashes: u8) -> ExtraMetadata {
    let mut ac = EncryptedPayloadHashes::new();
    for i in 0..hashes {
        ac.0.insert(eph(n + i));
    }
    ExtraMetadata {
        ac_hashes: ac,
        ac_merkle_root: hash(n as u64 + 50),
        privacy_flag: PrivacyFlagType(1),
        managed_parties: vec!["BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=".into(), "QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=".into()],
        sender: "BULeR8JyUWhiuuCMU/HLA0Q5pzkYT+cHII3ZKBey3Bo=".into(),
        mandatory_recipients: vec!["QfeDAys9MPDs2XHExtc84jKGHxZg/aj52DTh0vtA3Xc=".into()],
    }
}

fn bpds() -> (BlockPrivateData, BlockPrivateData, BlockPrivateData) {
    let one = BlockPrivateData {
        block_hash: hash(1),
        psi: PrivateStateIdentifier("private".into()),
        private_state_root: hash(2),
        private_transactions: vec![PrivateTransactionData { hash: Some(eph(1)), payload: vec![1, 2, 3, 4], extra: Some(extra(1, 1)), is_sender: true }],
    };
    let two = BlockPrivateData {
        block_hash: hash(3),
        psi: PrivateStateIdentifier("psi-2".into()),
        private_state_root: Hash::default(),
        private_transactions: vec![
            PrivateTransactionData { hash: Some(eph(1)), payload: vec![], extra: Some(extra(2, 0)), is_sender: false },
            PrivateTransactionData { hash: Some(eph(9)), payload: vec![0xab; 200], extra: Some(extra(3, 1)), is_sender: false },
        ],
    };
    let empty = BlockPrivateData { block_hash: hash(4), psi: PrivateStateIdentifier("private".into()), ..Default::default() };
    (one, two, empty)
}

/// The Rust encodings of the fixtures, named as the oracle's.
fn fixtures() -> Vec<(String, Vec<u8>)> {
    let (one, two, empty) = bpds();
    let st = |server, psi: &str, token: &str| quorum_rlp::encode(&QLightStatusData { protocol_version: QLIGHT65, server, psi: psi.into(), token: token.into() });
    vec![
        ("status-server".into(), st(true, "", "")),
        ("status-client".into(), st(false, "psi1", "token-value")),
        ("status-client-long".into(), st(false, &"p".repeat(60), &"t".repeat(300))),
        ("token".into(), quorum_rlp::encode(&QLightTokenUpdateData { token: "a new token".into() })),
        ("token-empty".into(), quorum_rlp::encode(&QLightTokenUpdateData { token: String::new() })),
        ("bpd-one".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![one.clone()]))),
        ("bpd-two-blocks".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![one, two]))),
        ("bpd-no-txs".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![empty]))),
        ("bpd-list-empty".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![]))),
    ]
}

/// Inputs that are not valid (or only barely) for the decoders; Go decides, Rust must agree.
fn malformed() -> Vec<(String, Vec<u8>)> {
    let h = |s: &str| hex::decode(s).unwrap();
    let one = quorum_rlp::encode(&BlockPrivateDataPacket(vec![bpds().0]));
    let mut trailing = one.clone();
    trailing.push(0x00);
    let mut truncated = one.clone();
    truncated.truncate(one.len() - 3);
    vec![
        ("status-empty-list".into(), h("c0")),
        ("status-two-fields".into(), h("c20141")),
        ("status-bad-bool".into(), h("c441028080")),
        ("status-client-no-psi".into(), quorum_rlp::encode(&QLightStatusData { protocol_version: QLIGHT65, server: false, psi: String::new(), token: "t".into() })),
        ("status-extra-field".into(), h("c54101808080 80".replace(' ', "").as_str())),
        ("status-not-a-list".into(), h("83010203")),
        ("token-two-fields".into(), h("c20101")),
        ("token-not-a-list".into(), h("80")),
        ("bpd-not-a-list".into(), h("80")),
        ("bpd-empty-element".into(), h("c1c0")),
        ("bpd-trailing-byte".into(), trailing),
        ("bpd-truncated".into(), truncated),
        // a private transaction with an empty hash (Go: `*EncryptedPayloadHash` decodes the
        // zero-length string as an error) and with an empty extra metadata list
        ("bpd-empty-hash".into(), h(&format!("c3c2{}c0", "80"))),
        ("bpd-nil-hash-tx".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![BlockPrivateData { private_transactions: vec![PrivateTransactionData { hash: None, payload: vec![1], extra: Some(extra(1, 0)), is_sender: false }], ..bpds().0 }]))),
        ("bpd-nil-extra-tx".into(), quorum_rlp::encode(&BlockPrivateDataPacket(vec![BlockPrivateData { private_transactions: vec![PrivateTransactionData { hash: Some(eph(1)), payload: vec![1], extra: None, is_sender: false }], ..bpds().0 }]))),
    ]
}

struct NoPool;
impl TxPool for NoPool {
    fn get(&self, _: &Hash) -> Option<Arc<quorum_types::Transaction>> {
        None
    }
}

fn new_peer(net: Arc<dyn MsgReadWriter>) -> Arc<Peer> {
    let p = quorum_p2p::peer::new_peer(quorum_p2p::enode::ID::default(), "peer", vec![]);
    let (eth, _q) = EthPeer::new_no_broadcast(65, p.clone(), net.clone(), Arc::new(NoPool));
    Peer::new(QLIGHT65, p, net, eth).0
}

/// What the Rust `qlight_handshake(false, "me", "")` makes of a status payload (the oracle's
/// `decode` for "status*" lines): `OK server=.. psi=.. token=..` or `ERR`.
async fn rust_status_outcome(payload: &[u8]) -> String {
    let (app, net) = msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = new_peer(net.clone());
    // the remote reads our status and answers with the payload
    let a = app.clone();
    let payload = payload.to_vec();
    tokio::spawn(async move {
        let _ = a.read_msg().await;
        let _ = a.write_msg(Msg::new(QLIGHT_STATUS_MSG, payload)).await;
    });
    let r = peer.qlight_handshake(false, "me", "").await;
    match r {
        Ok(()) => format!("OK server={} psi={} token={}", peer.qlight_server(), peer.qlight_psi(), peer.qlight_token()),
        Err(_) => "ERR".to_string(),
    }
}

fn rust_roundtrip(name: &str, bytes: &[u8]) -> Result<Vec<u8>, String> {
    if name.starts_with("token") {
        return quorum_rlp::decode::<QLightTokenUpdateData>(bytes).map(|t| format!("OK token={}", t.token).into_bytes()).map_err(|e| e.to_string());
    }
    quorum_rlp::decode::<BlockPrivateDataPacket>(bytes).map(|v| quorum_rlp::encode(&v)).map_err(|e| e.to_string())
}

fn lines(v: &[(String, Vec<u8>)]) -> String {
    v.iter().map(|(n, b)| format!("{n} {}\n", hex::encode(b))).collect()
}

/// The Rust encodings equal the checked-in Go ones.
#[test]
fn fixed_encodings_equal_go() {
    let want = std::fs::read_to_string(vector_file()).unwrap_or_else(|e| panic!("{}: {e}", vector_file().display()));
    let want = parse(&want);
    let got = fixtures();
    assert_eq!(got.len(), want.len(), "fixture count");
    for (n, b) in &got {
        assert_eq!(want.get(n).map(String::as_str), Some(hex::encode(b).as_str()), "{n}");
    }
}

/// The checked-in file is what the oracle prints now, and the Rust encodings equal it.
#[test]
fn live_oracle_encodings_equal_go() {
    let Some(go) = oracle() else { return };
    let out = run_go(&go, &[], "");
    check_or_regen(&out);
    let want = parse(&out);
    for (n, b) in fixtures() {
        assert_eq!(want.get(&n).map(String::as_str), Some(hex::encode(&b).as_str()), "{n}");
    }
}

/// Decoding (and re-encoding) agrees with Go on the fixtures and on malformed input.
#[tokio::test]
async fn decoders_agree_with_go() {
    let Some(go) = oracle() else { return };
    let mut inputs = fixtures();
    inputs.extend(malformed());
    let stdin = lines(&inputs);
    let got = run_go(&go, &["decode"], &stdin);
    let want: BTreeMap<String, String> = got.lines().filter_map(|l| l.split_once(' ')).map(|(a, b)| (a.to_string(), b.to_string())).collect();
    let mut checked = 0;
    for (name, bytes) in &inputs {
        let go_out = want.get(name).unwrap_or_else(|| panic!("no Go answer for {name}"));
        let go_err = go_out.starts_with("ERR");
        if name.starts_with("status") {
            let r = rust_status_outcome(bytes).await;
            if go_err {
                assert_eq!(r, "ERR", "{name}: Go says {go_out}");
            } else {
                assert_eq!(&r, go_out.strip_prefix("OK ").map(|_| go_out).unwrap(), "{name}");
            }
        } else if name.starts_with("token") {
            match rust_roundtrip(name, bytes) {
                Ok(o) => assert!(!go_err && String::from_utf8(o).unwrap() == *go_out, "{name}: Rust ok, Go {go_out}"),
                Err(e) => assert!(go_err, "{name}: Rust fails ({e}), Go {go_out}"),
            }
        } else {
            match rust_roundtrip(name, bytes) {
                Ok(o) => assert!(!go_err && hex::encode(o) == *go_out, "{name}: Rust ok, Go {go_out}"),
                Err(e) => assert!(go_err, "{name}: Rust fails ({e}), Go {go_out}"),
            }
        }
        checked += 1;
    }
    println!("{checked} inputs agree with Go");
}

/// The real Rust handshake and token update put exactly the Go payloads on the pipe.
#[tokio::test]
async fn peer_sends_go_payloads() {
    let fixed = parse(&std::fs::read_to_string(vector_file()).unwrap());
    for (server, psi, token, name) in [(true, "", "", "status-server"), (false, "psi1", "token-value", "status-client")] {
        let (app, net) = msg_pipe();
        let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
        let peer = new_peer(net);
        let a = app.clone();
        let remote = tokio::spawn(async move {
            let m = a.read_msg().await.unwrap();
            assert_eq!(m.code, QLIGHT_STATUS_MSG);
            let reply = quorum_rlp::encode(&QLightStatusData { protocol_version: QLIGHT65, server: !server, psi: "x".into(), token: String::new() });
            a.write_msg(Msg::new(QLIGHT_STATUS_MSG, reply)).await.unwrap();
            m.payload
        });
        peer.qlight_handshake(server, psi, token).await.unwrap();
        assert_eq!(hex::encode(remote.await.unwrap()), fixed[name], "{name}");
        assert_eq!(peer.qlight_server(), !server);
        assert_eq!(peer.qlight_psi(), "x");
    }
    let (app, net) = msg_pipe();
    let (app, net) = (Arc::new(app), Arc::new(net) as Arc<dyn MsgReadWriter>);
    let peer = new_peer(net);
    let a = app.clone();
    let remote = tokio::spawn(async move { a.read_msg().await.unwrap() });
    peer.send_new_auth_token("a new token").await.unwrap();
    let m = remote.await.unwrap();
    assert_eq!(m.code, QLIGHT_TOKEN_UPDATE_MSG);
    assert_eq!(hex::encode(m.payload), fixed["token"]);
    let _ = ethp::MAX_MESSAGE_SIZE;
}
